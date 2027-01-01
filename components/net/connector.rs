/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;
use std::collections::HashSet;
use std::collections::hash_map::{Entry, HashMap};
use std::convert::TryFrom;
use std::error::Error;
use std::net::{IpAddr, SocketAddr};
use std::ops::Deref;
use std::sync::{Arc, LazyLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use std::{fmt, io};

use futures::future::{BoxFuture, FutureExt, Shared};
use futures::task::{Context, Poll};
use futures::{Future, TryFutureExt};
use http::uri::{Authority, Scheme, Uri as Destination};
use http::{Method, Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty};
use hyper::body::{Body, Bytes, Incoming};
use hyper::rt::Executor;
use hyper_rustls::{HttpsConnector as HyperRustlsHttpsConnector, MaybeHttpsStream};
use hyper_util::client::legacy::{Client, ConnectionOrigin, Error as ClientError, UseOtherConnection};
use hyper_util::client::legacy::connect::dns::Name;
use hyper_util::client::legacy::connect::proxy::Tunnel;
use hyper_util::client::legacy::connect::{
    Connected, Connection, HttpConnector as HyperHttpConnector,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use log::warn;
use net_traits::ConnectionTimingInfo;
use parking_lot::Mutex;
use rustls::client::danger::ServerCertVerifier;
use rustls::client::{ClientConnection, EchStatus, verify_server_name};
use rustls::crypto::CryptoProvider;
use rustls::server::ParsedCertificate;
use rustls::{CipherSuite, ClientConfig, NamedGroup, ProtocolVersion};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_config::pref;
use servo_url::ServoUrl;
use tokio::net::TcpStream;
use tokio::sync::{oneshot, watch};
use tower::Service;

use crate::async_runtime::spawn_task;
use crate::hosts::replace_host;

pub const BUF_SIZE: usize = 32768;

/// ALPN identifier for HTTP/2 (RFC 7540 §3.1).
pub const ALPN_H2: &str = "h2";

const HTTP2_MAX_HEADER_LIST_SIZE: u32 = 64 * 1024;

/// How long the addresses of a host and the verification of a certificate are used again. This is
/// only meant for the connections that a page opens at about the same time.
const CONNECTION_SETUP_LIFETIME: Duration = Duration::from_secs(10);

type AddressLookup = Shared<BoxFuture<'static, Result<Arc<[SocketAddr]>, Arc<io::Error>>>>;

/// Looks up every host only once for all connections that are opened at about the same time. The
/// system can take much longer for several identical lookups than for a single one.
#[derive(Clone, Default)]
struct Resolver {
    lookups: Arc<Mutex<HashMap<String, (Instant, AddressLookup)>>>,
}

static RESOLVER: LazyLock<Resolver> = LazyLock::new(Default::default);

impl Resolver {
    async fn lookup(self, host: String) -> io::Result<Arc<[SocketAddr]>> {
        let (start, lookup) = {
            let mut lookups = self.lookups.lock();
            lookups.retain(|_, (start, _)| start.elapsed() < CONNECTION_SETUP_LIFETIME);
            lookups
                .entry(host.clone())
                .or_insert_with(|| {
                    let host = host.clone();
                    let lookup = async move {
                        tokio::net::lookup_host((&*host, 0))
                            .await
                            .map(Iterator::collect)
                            .map_err(Arc::new)
                    };
                    (Instant::now(), lookup.boxed().shared())
                })
                .clone()
        };
        lookup.await.map_err(|error| {
            // Try again with the next connection.
            let mut lookups = self.lookups.lock();
            if lookups.get(&host).is_some_and(|(other, _)| *other == start) {
                lookups.remove(&host);
            }
            io::Error::new(error.kind(), error)
        })
    }
}

impl Service<Name> for Resolver {
    type Response = std::vec::IntoIter<SocketAddr>;
    type Error = io::Error;
    type Future = BoxFuture<'static, io::Result<Self::Response>>;

    fn call(&mut self, name: Name) -> Self::Future {
        self.clone()
            .lookup(name.as_str().to_owned())
            .map_ok(|addresses| addresses.to_vec().into_iter())
            .boxed()
    }

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[derive(Clone)]
pub struct ServoHttpConnector {
    inner: HyperHttpConnector<Resolver>,
}

impl ServoHttpConnector {
    fn new() -> ServoHttpConnector {
        let mut inner = HyperHttpConnector::new_with_resolver(RESOLVER.clone());
        inner.enforce_http(false);
        inner.set_happy_eyeballs_timeout(None);
        // Requests are small. Without this the system holds them back until the server has
        // acknowledged earlier ones, such as the end of the TLS handshake.
        inner.set_nodelay(true);
        inner.set_connect_timeout(Some(Duration::from_secs(pref!(network_connection_timeout))));
        ServoHttpConnector { inner }
    }
}

impl Service<Destination> for ServoHttpConnector {
    type Response = TokioIo<TcpStream>;
    type Error = ConnectionError;
    type Future =
        std::pin::Pin<Box<dyn Future<Output = Result<TokioIo<TcpStream>, ConnectionError>> + Send>>;

    fn call(&mut self, dest: Destination) -> Self::Future {
        // Perform host replacement when making the actual TCP connection.
        let mut new_dest = dest.clone();
        let mut parts = dest.into_parts();

        if let Some(auth) = parts.authority {
            let host = auth.host();
            let host = replace_host(host);

            let authority = if let Some(port) = auth.port() {
                format!("{}:{}", host, port.as_str())
            } else {
                (*host).to_string()
            };

            if let Ok(authority) = Authority::from_maybe_shared(authority) {
                parts.authority = Some(authority);
                if let Ok(dest) = Destination::from_parts(parts) {
                    new_dest = dest
                }
            }
        }

        Box::pin(
            self.inner
                .call(new_dest)
                .map_err(|error| ConnectionError::HttpError(BoxError::from(error))),
        )
    }

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Ok(()).into()
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// How long a connection that was opened ahead of time waits for its first request.
const PRECONNECTION_LIFETIME: Duration = Duration::from_secs(10);

/// For how long to assume that there still is a connection to a server. This is less than the
/// time after which the client closes idle connections.
const RECENT_CONNECTION: Duration = Duration::from_secs(60);

/// The maximum number of connections that are opened ahead of time at once.
const MAXIMUM_PRECONNECTIONS: usize = 16;

/// The number of HTTP/2 servers to remember.
const MAXIMUM_HTTP2_SERVERS: usize = 32;

/// How long to use the connection of another origin before looking up the address again.
const SHARED_CONNECTION_LIFETIME: Duration = Duration::from_secs(60);

/// How long requests wait to see whether they can use the connection of an earlier request.
const FIRST_CONNECTION_TIMEOUT: Duration = Duration::from_secs(1);

/// How many requests connect at the same time while it is unknown whether a server supports
/// HTTP/2. Without it they need their own connections, and a handshake can take a long time.
const MAXIMUM_FIRST_CONNECTIONS: usize = 6;

/// The number of servers without HTTP/2 to remember.
const MAXIMUM_HTTP1_SERVERS: usize = 256;

/// Scheme, host and port.
type ServerKey = (String, String);

struct Preconnection {
    start: Instant,
    /// The connection once it is established, unless a request has already taken it.
    stream: Option<oneshot::Receiver<InstrumentedStream<TokioIo<TcpStream>>>>,
}

#[derive(Default)]
struct Connections {
    preconnections: HashMap<ServerKey, Preconnection>,
    /// When requests have last connected to a server.
    recent: HashMap<ServerKey, Instant>,
    /// The servers that use HTTP/2, the most recently connected one last.
    http2_servers: Vec<Http2Server>,
    /// Which connections can be used for the requests to an origin.
    shared: HashMap<ServerKey, SharedConnection>,
    /// The first connections to servers that might use HTTP/2, while they are established.
    first_connections: HashMap<ServerKey, FirstConnections>,
    /// The servers that need a connection for each concurrent request.
    http1_servers: HashSet<ServerKey>,
}

#[derive(Clone, Copy)]
enum FirstConnection {
    /// All requests can use this connection.
    Http2,
    /// The other requests need their own connections, or this one has failed.
    Other,
}

/// The requests that are connecting to a server that might use HTTP/2.
struct FirstConnections {
    outcome: Arc<watch::Sender<Option<FirstConnection>>>,
    connecting: usize,
}

/// One of the requests in [`FirstConnections`].
struct FirstConnectionGuard {
    connections: Arc<Mutex<Connections>>,
    key: ServerKey,
    outcome: Arc<watch::Sender<Option<FirstConnection>>>,
}

impl FirstConnectionGuard {
    /// Tell the other requests, unless one of them has already done so. Returns false if another
    /// request has an HTTP/2 connection.
    fn finish(&self, outcome: FirstConnection) -> bool {
        let mut connections = self.connections.lock();
        if let Entry::Occupied(entry) = connections.first_connections.entry(self.key.clone()) &&
            Arc::ptr_eq(&entry.get().outcome, &self.outcome)
        {
            entry.remove();
            self.outcome.send_replace(Some(outcome));
            return true;
        }
        !matches!(*self.outcome.borrow(), Some(FirstConnection::Http2))
    }

    /// Wait until another request has an HTTP/2 connection.
    async fn wait_for_http2(&self) {
        let mut receiver = self.outcome.subscribe();
        let http2 = receiver.wait_for(|outcome| matches!(outcome, Some(FirstConnection::Http2)));
        if http2.await.is_err() {
            std::future::pending().await
        }
    }
}

impl Drop for FirstConnectionGuard {
    /// If there is no outcome, for example because all requests were canceled, the next request
    /// that notices connects instead.
    fn drop(&mut self) {
        let mut connections = self.connections.lock();
        if let Entry::Occupied(mut entry) = connections.first_connections.entry(self.key.clone()) &&
            Arc::ptr_eq(&entry.get().outcome, &self.outcome)
        {
            entry.get_mut().connecting -= 1;
            if entry.get().connecting == 0 {
                entry.remove();
            }
        }
    }
}

/// Wait for other requests that are connecting to the same server. Returns an error if one of
/// their connections can be used, and otherwise a guard for the first requests.
///
/// With HTTP/2 one connection is enough for all requests, but it is unknown before the end of the
/// handshake whether the server supports it. A page often starts dozens of requests until then.
async fn wait_for_first_connection(
    connections: &Arc<Mutex<Connections>>,
    key: Option<ServerKey>,
) -> Result<Option<FirstConnectionGuard>, UseOtherConnection> {
    let Some(key) = key.filter(|(scheme, _)| scheme == "https") else {
        return Ok(None);
    };
    let deadline = tokio::time::Instant::now() + FIRST_CONNECTION_TIMEOUT;
    loop {
        let mut receiver = {
            let mut locked = connections.lock();
            if locked.http1_servers.contains(&key) {
                return Ok(None);
            }
            let first = locked
                .first_connections
                .entry(key.clone())
                .or_insert_with(|| FirstConnections {
                    outcome: Arc::new(watch::channel(None).0),
                    connecting: 0,
                });
            if first.connecting < MAXIMUM_FIRST_CONNECTIONS {
                first.connecting += 1;
                let outcome = first.outcome.clone();
                return Ok(Some(FirstConnectionGuard {
                    connections: connections.clone(),
                    key,
                    outcome,
                }));
            }
            first.outcome.subscribe()
        };
        let outcome = tokio::time::timeout_at(deadline, receiver.wait_for(Option::is_some))
            .await
            .map(|result| result.ok().and_then(|outcome| *outcome));
        match outcome {
            Ok(Some(FirstConnection::Http2)) => return Err(UseOtherConnection),
            Ok(Some(FirstConnection::Other)) | Err(_) => return Ok(None),
            // The other requests are gone.
            Ok(None) => {},
        }
    }
}

/// A server whose connection might also be used for other origins.
#[derive(Clone)]
struct Http2Server {
    origin: ConnectionOrigin,
    address: IpAddr,
    certificate: CertificateDer<'static>,
}

struct SharedConnection {
    /// The origin whose connection to use, or `None` if the origin needs its own.
    origin: Option<ConnectionOrigin>,
    expiry: Instant,
}

fn server_key(destination: &Destination) -> Option<ServerKey> {
    Some((
        destination.scheme_str()?.to_owned(),
        destination.authority()?.as_str().to_ascii_lowercase(),
    ))
}

#[derive(Clone)]
pub struct InstrumentedConnector<T> {
    inner: HyperRustlsHttpsConnector<T>,
    connections: Arc<Mutex<Connections>>,
}

impl<T> InstrumentedConnector<T> {
    fn new(inner: HyperRustlsHttpsConnector<T>) -> Self {
        Self {
            inner,
            connections: Default::default(),
        }
    }
}

impl<T> InstrumentedConnector<T>
where
    T: Service<Destination, Response = TokioIo<TcpStream>> + Clone + Send + 'static,
    T::Future: Send + 'static,
    T::Error: Into<BoxError>,
{
    /// Connect to a server without sending a request, so that the next request to it does not
    /// have to wait for that.
    fn preconnect(&self, destination: Destination) {
        let Some(key) = server_key(&destination) else {
            return;
        };
        let start = Instant::now();
        let (sender, receiver) = oneshot::channel();
        {
            let mut connections = self.connections.lock();
            if connections.preconnections.len() >= MAXIMUM_PRECONNECTIONS ||
                connections.preconnections.contains_key(&key) ||
                connections
                    .recent
                    .get(&key)
                    .is_some_and(|time| time.elapsed() < RECENT_CONNECTION)
            {
                return;
            }
            connections.preconnections.insert(
                key.clone(),
                Preconnection {
                    start,
                    stream: Some(receiver),
                },
            );
        }

        let connecting = connect(self.inner.clone(), destination);
        let connections = self.connections.clone();
        spawn_task(async move {
            // Requests connect themselves if this fails, and then report the error.
            match connecting.await {
                Ok(stream) => {
                    let _ = sender.send(stream);
                },
                Err(_) => drop(sender),
            }
            tokio::time::sleep(PRECONNECTION_LIFETIME).await;
            let mut connections = connections.lock();
            if connections
                .preconnections
                .get(&key)
                .is_some_and(|preconnection| preconnection.start == start)
            {
                connections.preconnections.remove(&key);
            }
        });
    }
}

async fn connect<T>(
    mut connector: HyperRustlsHttpsConnector<T>,
    destination: Destination,
) -> Result<InstrumentedStream<TokioIo<TcpStream>>, BoxError>
where
    T: Service<Destination, Response = TokioIo<TcpStream>> + Send + 'static,
    T::Future: Send + 'static,
    T::Error: Into<BoxError>,
{
    // From: <https://fetch.spec.whatwg.org/#concept-connection-obtain>
    // Step 3. Let timingInfo be a new connection timing info.

    // From: <https://fetch.spec.whatwg.org/#create-a-connection>
    // Step 1. Set timingInfo's connection start time to the unsafe shared current time.
    //
    // TODO: Revisit when domain lookup start and end are implemented. Fetch
    // performs domain lookup before setting the connection start time, but the
    // inner connector performs DNS here, so this timestamp currently includes it.
    let connection_timing_info = ConnectionTimingInfo {
        // Fetch defaults these to 0 until their steps run.
        domain_lookup_start_time: None,
        connection_start_time: Some(CrossProcessInstant::now()),
        connection_end_time: None,
        secure_connection_start_time: None,
    };
    std::future::poll_fn(|cx| connector.poll_ready(cx)).await?;
    let stream = connector.call(destination).await?;
    Ok(InstrumentedStream::from_maybe_https_stream(
        stream,
        connection_timing_info,
    ))
}

impl<T> From<HyperRustlsHttpsConnector<T>> for InstrumentedConnector<T> {
    fn from(inner: HyperRustlsHttpsConnector<T>) -> Self {
        Self::new(inner)
    }
}

pub struct InstrumentedStream<T> {
    inner: MaybeHttpsStream<T>,
    tls_info: RefCell<Option<TlsHandshakeInfo>>,
    connection_timing_info: ConnectionTimingInfo,
}

impl<T: Unpin> Unpin for InstrumentedStream<T> {}

impl<T> fmt::Debug for InstrumentedStream<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstrumentedStream")
            .field("tls_info", &self.tls_info)
            .finish()
    }
}

#[derive(Clone, Debug)]
pub struct TlsHandshakeInfo {
    pub protocol_version: Option<ProtocolVersion>,
    pub cipher_suite: Option<CipherSuite>,
    pub kea_group_name: Option<NamedGroup>,
    pub signature_scheme_name: Option<String>,
    pub alpn_protocol: Option<String>,
    pub certificate_chain_der: Vec<Vec<u8>>,
    pub used_ech: bool,
}

impl TlsHandshakeInfo {
    fn from_connection(conn: &ClientConnection) -> Self {
        let protocol_version = conn.protocol_version();
        let cipher_suite = conn.negotiated_cipher_suite().map(|suite| suite.suite());
        let kea_group_name = conn
            .negotiated_key_exchange_group()
            .map(|group| group.name());
        let certificate_chain_der = conn
            .peer_certificates()
            .map(|certs| certs.iter().map(|cert| cert.as_ref().to_vec()).collect())
            .unwrap_or_default();
        let alpn_protocol = conn
            .alpn_protocol()
            .map(|proto| String::from_utf8_lossy(proto).into_owned());
        let used_ech = matches!(conn.ech_status(), EchStatus::Accepted);

        Self {
            protocol_version,
            cipher_suite,
            kea_group_name,
            signature_scheme_name: None,
            alpn_protocol,
            certificate_chain_der,
            used_ech,
        }
    }
}

impl<T> InstrumentedStream<T>
where
    T: Connection + hyper::rt::Read + hyper::rt::Write + Unpin,
{
    fn from_maybe_https_stream(
        stream: MaybeHttpsStream<T>,
        connection_timing_info: ConnectionTimingInfo,
    ) -> Self {
        match stream {
            MaybeHttpsStream::Http(inner) => Self {
                inner: MaybeHttpsStream::Http(inner),
                tls_info: RefCell::new(None),
                connection_timing_info,
            },
            MaybeHttpsStream::Https(tls_stream) => {
                let (_tcp, tls) = tls_stream.inner().get_ref();
                let tls_info = TlsHandshakeInfo::from_connection(tls);

                Self {
                    inner: MaybeHttpsStream::Https(tls_stream),
                    tls_info: RefCell::new(Some(tls_info)),
                    connection_timing_info,
                }
            },
        }
    }
}

impl InstrumentedStream<TokioIo<TcpStream>> {
    fn http2_server(&self, origin: ConnectionOrigin) -> Option<Http2Server> {
        let MaybeHttpsStream::Https(stream) = &self.inner else {
            return None;
        };
        let (tcp, tls) = stream.inner().get_ref();
        if tls.alpn_protocol() != Some(ALPN_H2.as_bytes()) {
            return None;
        }
        Some(Http2Server {
            origin,
            address: tcp.inner().inner().peer_addr().ok()?.ip(),
            certificate: tls.peer_certificates()?.first()?.clone().into_owned(),
        })
    }
}

impl<T> Connection for InstrumentedStream<T>
where
    T: Connection + hyper::rt::Read + hyper::rt::Write + Unpin,
{
    fn connected(&self) -> Connected {
        let connected = match &self.inner {
            MaybeHttpsStream::Http(stream) => stream.connected(),
            MaybeHttpsStream::Https(stream) => {
                let (tcp, tls) = stream.inner().get_ref();
                if tls.alpn_protocol() == Some(ALPN_H2.as_bytes()) {
                    tcp.inner().connected().negotiated_h2()
                } else {
                    tcp.inner().connected()
                }
            },
        };
        let connected = connected.extra(self.connection_timing_info.clone());
        if let Some(info) = self.tls_info.borrow_mut().take() {
            connected.extra(info)
        } else {
            connected
        }
    }
}

impl<T> hyper::rt::Read for InstrumentedStream<T>
where
    T: Connection + hyper::rt::Read + hyper::rt::Write + Unpin,
{
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: hyper::rt::ReadBufCursor<'_>,
    ) -> Poll<Result<(), io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<T> hyper::rt::Write for InstrumentedStream<T>
where
    T: Connection + hyper::rt::Read + hyper::rt::Write + Unpin,
{
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<Result<usize, io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_write_vectored(
        self: std::pin::Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<Result<usize, io::Error>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_write_vectored(cx, bufs)
    }
}

impl<T> Service<Destination> for InstrumentedConnector<T>
where
    T: Service<Destination, Response = TokioIo<TcpStream>> + Clone + Send + 'static,
    T::Future: Send + 'static,
    T::Error: Into<BoxError>,
{
    type Response = InstrumentedStream<TokioIo<TcpStream>>;
    type Error = BoxError;
    type Future =
        std::pin::Pin<Box<dyn Future<Output = Result<Self::Response, BoxError>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, dst: Destination) -> Self::Future {
        let key = server_key(&dst);
        if let Some(key) = key.clone() {
            let mut connections = self.connections.lock();
            connections
                .recent
                .retain(|_, time| time.elapsed() < RECENT_CONNECTION);
            connections.recent.insert(key, Instant::now());
        }
        let connector = self.inner.clone();
        let connections = self.connections.clone();
        let origin = dst
            .scheme()
            .cloned()
            .zip(dst.authority().cloned())
            .map(|(scheme, authority)| ConnectionOrigin(scheme, authority));
        Box::pin(async move {
            let first_connection = wait_for_first_connection(&connections, key.clone()).await?;
            let preconnection = key.and_then(|key| {
                let mut connections = connections.lock();
                connections.preconnections.get_mut(&key)?.stream.take()
            });
            let connecting = async move {
                let start = CrossProcessInstant::now();
                if let Some(preconnection) = preconnection &&
                    let Ok(mut stream) = preconnection.await
                {
                    // Nothing that happened before the request is part of its timing.
                    stream.connection_timing_info.connection_start_time = Some(start);
                    return Ok(stream);
                }
                connect(connector, dst).await
            };
            let result = match &first_connection {
                Some(first_connection) => tokio::select! {
                    biased;
                    _ = first_connection.wait_for_http2() => return Err(UseOtherConnection.into()),
                    result = connecting => result,
                },
                None => connecting.await,
            };
            let server = result
                .as_ref()
                .ok()
                .zip(origin)
                .and_then(|(stream, origin)| stream.http2_server(origin));
            if let Some(first_connection) = first_connection {
                let outcome = if server.is_some() {
                    FirstConnection::Http2
                } else {
                    FirstConnection::Other
                };
                if server.is_none() && result.is_ok() {
                    let http1_servers = &mut connections.lock().http1_servers;
                    if http1_servers.len() >= MAXIMUM_HTTP1_SERVERS {
                        http1_servers.clear();
                    }
                    http1_servers.insert(first_connection.key.clone());
                }
                if !first_connection.finish(outcome) && server.is_some() {
                    return Err(UseOtherConnection.into());
                }
            }
            let stream = result?;
            if let Some(server) = server {
                let mut connections = connections.lock();
                connections
                    .http2_servers
                    .retain(|other| other.origin != server.origin);
                if connections.http2_servers.len() >= MAXIMUM_HTTP2_SERVERS {
                    connections.http2_servers.remove(0);
                }
                connections.http2_servers.push(server);
            }
            Ok(stream)
        })
    }
}

pub type Connector = InstrumentedConnector<ServoHttpConnector>;
pub type TlsConfig = ClientConfig;

#[derive(Clone, Debug, Default)]
struct CertificateErrorOverrideManagerInternal {
    /// A mapping of certificates and their hosts, which have seen certificate errors.
    /// This is used to later create an override in this [CertificateErrorOverrideManager].
    certificates_failing_to_verify: HashMap<ServerName<'static>, CertificateDer<'static>>,
    /// A list of certificates that should be accepted despite encountering verification
    /// errors.
    overrides: Vec<CertificateDer<'static>>,
}

/// This data structure is used to track certificate verification errors and overrides.
/// It tracks:
///  - A list of [Certificate]s with verification errors mapped by their [ServerName]
///  - A list of [Certificate]s for which to ignore verification errors.
#[derive(Clone, Debug, Default)]
pub struct CertificateErrorOverrideManager(Arc<Mutex<CertificateErrorOverrideManagerInternal>>);

impl CertificateErrorOverrideManager {
    pub fn new() -> Self {
        Self(Default::default())
    }

    /// Add a certificate to this manager's list of certificates for which to ignore
    /// validation errors.
    pub fn add_override(&self, certificate: &CertificateDer<'static>) {
        self.0.lock().overrides.push(certificate.clone());
    }

    /// Whether a certificate is only accepted because of an override.
    fn is_overridden(&self, certificate: &CertificateDer<'_>) -> bool {
        self.0.lock().overrides.contains(certificate)
    }

    /// Given the a string representation of a sever host name, remove information about
    /// a [Certificate] with verification errors. If a certificate with
    /// verification errors was found, return it, otherwise None.
    pub(crate) fn remove_certificate_failing_verification(
        &self,
        host: &str,
    ) -> Option<CertificateDer<'static>> {
        let server_name = match ServerName::try_from(host) {
            Ok(name) => name.to_owned(),
            Err(error) => {
                warn!("Could not convert host string into RustTLS ServerName: {error:?}");
                return None;
            },
        };
        self.0
            .lock()
            .certificates_failing_to_verify
            .remove(&server_name)
    }
}

#[derive(Clone, Debug, Default)]
pub enum CACertificates<'de> {
    #[default]
    Default,
    Override(Vec<CertificateDer<'de>>),
}

/// Create a [TlsConfig] to use for managing a HTTP connection. This currently creates
/// a rustls [ClientConfig].
///
/// FIXME: The `ignore_certificate_errors` argument ignores all certificate errors. This
/// is used when running the WPT tests, because rustls currently rejects the WPT certificiate.
/// See <https://github.com/servo/servo/issues/30080>
#[servo_tracing::instrument(skip_all)]
pub fn create_tls_config(
    ca_certificates: CACertificates<'static>,
    ignore_certificate_errors: bool,
    override_manager: CertificateErrorOverrideManager,
) -> TlsConfig {
    let verifier = CertificateVerificationOverrideVerifier::new(
        ca_certificates,
        ignore_certificate_errors,
        override_manager,
    );
    // TODO: After <https://github.com/rustls/rustls-platform-verifier/pull/204> is merged,
    // `dangerous` can be removed.
    rustls::ClientConfig::builder_with_provider(TLS_CONFIG_PROVIDER.clone())
        .with_safe_default_protocol_versions()
        .expect("Could not use the default TLS versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth()
}

#[derive(Clone)]
struct TokioExecutor {}

impl<F> Executor<F> for TokioExecutor
where
    F: Future<Output = ()> + 'static + std::marker::Send,
{
    fn execute(&self, fut: F) {
        spawn_task(fut);
    }
}

static CRYPTO_PROVIDER_CACHE: LazyLock<Arc<CryptoProvider>> = LazyLock::new(|| {
    CryptoProvider::get_default()
        .cloned()
        // The embedder should have initialized the default crypto provider before
        // initializing servo, so this should never fail.
        .unwrap_or_else(|| {
            #[cfg(feature = "aws-lc-rs")]
            {
                warn!("Default crypto provider not initialized before first access in connector.");
                Arc::new(rustls::crypto::aws_lc_rs::default_provider())
            }
            #[cfg(not(feature = "aws-lc-rs"))]
            {
                panic!("Default crypto provider not initialized before first access in connector.");
            }
        })
});

static TLS_CONFIG_PROVIDER: LazyLock<Arc<CryptoProvider>> =
    LazyLock::new(|| Arc::new(prefer_x25519(CRYPTO_PROVIDER_CACHE.as_ref().clone())));

/// Prefer X25519 to the other key exchange groups that are not secure against quantum computers,
/// like other browsers.
///
/// The first message to a server contains a key share for the most preferred group of both kinds.
/// Servers that support neither of them have to request another one, which takes a round trip.
fn prefer_x25519(mut provider: CryptoProvider) -> CryptoProvider {
    let groups = &mut provider.kx_groups;
    let classical = groups.iter().position(|group| {
        matches!(
            group.name(),
            NamedGroup::secp256r1 | NamedGroup::secp384r1 | NamedGroup::X25519
        )
    });
    let x25519 = groups
        .iter()
        .position(|group| group.name() == NamedGroup::X25519);
    if let (Some(classical), Some(x25519)) = (classical, x25519) {
        groups[classical..=x25519].rotate_right(1);
    }
    provider
}

/// A cache for the default rustls platform verifier.
///
/// Instantiating a new verifier can be expensive, since it can read through all certificates:
/// <https://github.com/rustls/rustls-platform-verifier/blob/996b1c903491641b17b3c9afb65d1352f6fc6b76/rustls-platform-verifier/src/verification/others.rs#L92>
static RUSTLS_PLATFORM_VERIFIER_CACHE: LazyLock<Arc<rustls_platform_verifier::Verifier>> =
    LazyLock::new(|| {
        Arc::new(
            rustls_platform_verifier::Verifier::new(CRYPTO_PROVIDER_CACHE.clone())
                .expect("Could not initialize platform certificate verifier"),
        )
    });

/// Prewarm the TLS stack to speed up the first connection
///
/// Currently, this force-seeds the crypto provider (from aws_lc_rs),
/// which on my system takes around 30-50ms according to samply, spent in
/// `tree_jitter_initialize_once`. If we don't call this function, then
/// the initialization will happen much later, on a tokio runtime thread.
/// The returned handle must be joined when servo exits, since aws-lc will abort
/// if the seed happens after it's destructors ran, which can happen in fast runs.
#[inline]
pub fn prewarm_tls() -> Option<JoinHandle<()>> {
    #[servo_tracing::instrument]
    fn prewarm_tls_impl() {
        let mut sink = [0u8; 32];
        // The first access can be slow, if the provider needs to gather entropy.
        let _ = CRYPTO_PROVIDER_CACHE.secure_random.fill(&mut sink);
        // Note: We don't need to explicitly force initialize RUSTLS_PLATFORM_VERIFIER_CACHE,
        // since the resource manager thread will do that during startup.
    }

    match std::thread::Builder::new()
        .name("Net-TLS-prewarm".into())
        .spawn(prewarm_tls_impl)
    {
        Ok(handle) => Some(handle),
        Err(error) => {
            warn!("Failed to spawn thread to prewarm TLS: {error:?}");
            None
        },
    }
}

/// Everything that the verification of a server depends on, except for the time.
#[derive(Debug, Eq, Hash, PartialEq)]
struct VerifiedServer {
    name: ServerName<'static>,
    certificates: Vec<CertificateDer<'static>>,
    ocsp_response: Vec<u8>,
}

#[derive(Debug)]
struct CertificateVerificationOverrideVerifier {
    main_verifier: Arc<dyn ServerCertVerifier>,
    /// When servers were successfully verified. The lock of each entry is held during the
    /// verification, so that other connections to the same server wait for its result.
    verified_servers: Mutex<HashMap<VerifiedServer, (Instant, Arc<Mutex<bool>>)>>,
    ignore_certificate_errors: bool,
    override_manager: CertificateErrorOverrideManager,
}

impl CertificateVerificationOverrideVerifier {
    fn new(
        ca_certficates: CACertificates<'static>,
        ignore_certificate_errors: bool,
        override_manager: CertificateErrorOverrideManager,
    ) -> Self {
        // From <https://github.com/rustls/rustls-platform-verifier/blob/main/README.md>:
        // > Some manual setup is required, outside of cargo, to use this crate on
        // > Android. In order to use Android's certificate verifier, the crate needs to
        // > call into the JVM. A small Kotlin component must be included in your app's
        // > build to support rustls-platform-verifier.
        //
        // Since we cannot count on embedders to do this setup, just stick with webpki roots
        // on Android.
        let use_webpki_roots = cfg!(target_os = "android") || pref!(network_use_webpki_roots);
        let main_verifier = if !use_webpki_roots {
            let verifier = match ca_certficates {
                CACertificates::Default => RUSTLS_PLATFORM_VERIFIER_CACHE.clone(),
                // Android doesn't support `Verifier::new_with_extra_roots`, but currently Android
                // never uses the platform verifier at all.
                CACertificates::Override(_certificates) => {
                    #[cfg(target_os = "android")]
                    unreachable!("Android should always use the WebPKI verifier.");
                    #[cfg(not(target_os = "android"))]
                    {
                        let verifier = rustls_platform_verifier::Verifier::new_with_extra_roots(
                            _certificates,
                            CRYPTO_PROVIDER_CACHE.clone(),
                        )
                        .expect("Could not initialize platform certificate verifier");
                        Arc::new(verifier)
                    }
                },
            };
            verifier as Arc<dyn ServerCertVerifier>
        } else {
            let mut root_store =
                rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            match ca_certficates {
                CACertificates::Default => {},
                CACertificates::Override(certificates) => {
                    for certificate in certificates {
                        if root_store.add(certificate).is_err() {
                            log::error!("Could not add an override certificate.");
                        }
                    }
                },
            }
            rustls::client::WebPkiServerVerifier::builder(root_store.into())
                .build()
                .expect("Could not initialize platform certificate verifier.")
                as Arc<dyn ServerCertVerifier>
        };

        Self {
            main_verifier,
            verified_servers: Default::default(),
            ignore_certificate_errors,
            override_manager,
        }
    }
}

impl CertificateVerificationOverrideVerifier {
    /// Verify a server, unless the same certificates were accepted for it a moment ago.
    fn verify_once(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let server = VerifiedServer {
            name: server_name.to_owned(),
            certificates: std::iter::once(end_entity)
                .chain(intermediates)
                .map(|certificate| certificate.clone().into_owned())
                .collect(),
            ocsp_response: ocsp_response.to_vec(),
        };
        let verified = {
            let mut servers = self.verified_servers.lock();
            servers.retain(|_, (start, _)| start.elapsed() < CONNECTION_SETUP_LIFETIME);
            servers
                .entry(server)
                .or_insert_with(|| (Instant::now(), Default::default()))
                .1
                .clone()
        };
        let mut verified = verified.lock();
        if *verified {
            return Ok(rustls::client::danger::ServerCertVerified::assertion());
        }
        let result = self.main_verifier.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        );
        *verified = result.is_ok();
        result
    }
}

impl rustls::client::danger::ServerCertVerifier for CertificateVerificationOverrideVerifier {
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.main_verifier
            .verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.main_verifier
            .verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.main_verifier.supported_verify_schemes()
    }

    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let error = match self.verify_once(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(result) => return Ok(result),
            Err(error) => error,
        };

        if self.ignore_certificate_errors {
            warn!("Ignoring certficate error: {error:?}");
            return Ok(rustls::client::danger::ServerCertVerified::assertion());
        }

        // If there's an override for this certificate, just accept it.
        for cert_with_exception in &*self.override_manager.0.lock().overrides {
            if *end_entity == *cert_with_exception {
                return Ok(rustls::client::danger::ServerCertVerified::assertion());
            }
        }
        self.override_manager
            .0
            .lock()
            .certificates_failing_to_verify
            .insert(server_name.to_owned(), end_entity.clone().into_owned());
        Err(error)
    }
}

pub type BoxedBody = BoxBody<Bytes, hyper::Error>;

#[derive(Debug)]
/// The error type for the MaybeProxyConnector
pub enum ConnectionError {
    HttpError(BoxError),
    // It looks like currently the type is not exported.
    ProxyError(BoxError),
}

impl std::fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for ConnectionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            ConnectionError::HttpError(error) => error.source(),
            ConnectionError::ProxyError(error) => error.source(),
        }
    }
}

#[derive(Clone)]
/// A proxy connector. This will automatically open a proxy connection if the uri matches the proxy uri.
/// Also respects 'no_proxy'.
pub struct ProxyConnector {
    /// A client without proxy for `no_proxy` matches.
    client: ServoHttpConnector,
    /// Matcher to see if we should forward to the proxy or not.
    matcher: std::sync::Arc<hyper_util::client::proxy::matcher::Matcher>,
}

impl ProxyConnector {
    fn new() -> Self {
        let matcher_builder = hyper_util::client::proxy::matcher::Matcher::builder()
            .http(servo_config::pref!(network_http_proxy_uri))
            .https(servo_config::pref!(network_https_proxy_uri))
            .no(servo_config::pref!(network_http_no_proxy));
        ProxyConnector {
            client: ServoHttpConnector::new(),
            matcher: std::sync::Arc::new(matcher_builder.build()),
        }
    }
}

// Just forward everything to the inner type except that we modify the errors returned.
impl Service<Destination> for ProxyConnector {
    type Response = TokioIo<TcpStream>;
    type Error = ConnectionError;
    type Future =
        std::pin::Pin<Box<dyn Future<Output = Result<TokioIo<TcpStream>, ConnectionError>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.client
            .poll_ready(cx)
            .map_err(|error| ConnectionError::ProxyError(BoxError::from(error)))
    }

    fn call(&mut self, req: Destination) -> Self::Future {
        match self.matcher.intercept(&req) {
            Some(intercept) => {
                let mut tunnel = Tunnel::new(intercept.uri().clone(), self.client.clone());
                let final_tunnel = if let Some(auth) = intercept.basic_auth() {
                    tunnel.with_auth(auth.clone())
                } else {
                    tunnel
                }
                .call(req)
                .map_err(|error| ConnectionError::ProxyError(BoxError::from(error)));
                Box::pin(final_tunnel)
            },
            None => Box::pin(
                self.client
                    .call(req)
                    .map_err(|error| ConnectionError::ProxyError(BoxError::from(error))),
            ),
        }
    }
}

type HyperClient = Client<InstrumentedConnector<ProxyConnector>, BoxedBody>;

#[derive(Clone)]
pub struct ServoClient {
    client: HyperClient,
    connector: InstrumentedConnector<ProxyConnector>,
    proxy_matcher: Arc<hyper_util::client::proxy::matcher::Matcher>,
    /// The overrides of the certificate verifier, or `None` when certificates are not verified.
    override_manager: Option<CertificateErrorOverrideManager>,
}

/// Whether a certificate that was verified for one server is also valid for another host.
fn certificate_covers_host(certificate: &CertificateDer<'_>, host: &str) -> bool {
    let Ok(name) = ServerName::try_from(host) else {
        return false;
    };
    matches!(name, ServerName::DnsName(_)) &&
        ParsedCertificate::try_from(certificate)
            .is_ok_and(|certificate| verify_server_name(&certificate, &name).is_ok())
}

impl ServoClient {
    /// Connect to the server of a URL ahead of time.
    pub fn preconnect(&self, url: &ServoUrl) {
        if !matches!(url.scheme(), "http" | "https") {
            return;
        }
        // This has to be the same as what the client passes for requests.
        let origin = url.origin();
        let origin = origin.ascii_serialization();
        let Ok(destination) = format!("{origin}/").parse::<Destination>() else {
            return;
        };
        let client = self.clone();
        spawn_task(async move {
            if client.shared_connection(&destination).await.is_none() {
                client.connector.preconnect(destination);
            }
        });
    }

    /// Send a request, over the connection to another origin if possible.
    pub async fn send(
        &self,
        mut request: Request<BoxedBody>,
    ) -> Result<Response<Incoming>, ClientError> {
        // Servers can refuse requests for other origins, so it has to be possible to repeat them.
        if !matches!(*request.method(), Method::GET | Method::HEAD) ||
            !request.body().is_end_stream()
        {
            return self.client.request(request).await;
        }
        let Some(origin) = self.shared_connection(request.uri()).await else {
            return self.client.request(request).await;
        };

        let mut repeated = Request::new(Empty::new().map_err(|never| match never {}).boxed());
        *repeated.method_mut() = request.method().clone();
        *repeated.uri_mut() = request.uri().clone();
        *repeated.version_mut() = request.version();
        *repeated.headers_mut() = request.headers().clone();

        request.extensions_mut().insert(origin);
        let response = self.client.request(request).await?;
        if response.status() != StatusCode::MISDIRECTED_REQUEST {
            return Ok(response);
        }
        if let Some(key) = server_key(repeated.uri()) {
            self.connector.connections.lock().shared.insert(
                key,
                SharedConnection {
                    origin: None,
                    expiry: Instant::now() + SHARED_CONNECTION_LIFETIME,
                },
            );
        }
        self.client.request(repeated).await
    }

    /// Find another origin whose HTTP/2 connection can be used for a destination. The certificate
    /// of its server has to be valid for the destination too, and both need the same address.
    ///
    /// <https://www.rfc-editor.org/rfc/rfc9113.html#section-9.1.1>
    async fn shared_connection(&self, destination: &Destination) -> Option<ConnectionOrigin> {
        let override_manager = self.override_manager.as_ref()?;
        if destination.scheme() != Some(&Scheme::HTTPS) {
            return None;
        }
        let key = server_key(destination)?;
        let host = destination.host()?;
        let port = destination.port_u16().unwrap_or(443);
        let servers: Vec<_> = {
            let connections = self.connector.connections.lock();
            if let Some(shared) = connections.shared.get(&key) &&
                shared.expiry > Instant::now()
            {
                return shared.origin.clone();
            }
            // The origin already has its own connection.
            if connections
                .recent
                .get(&key)
                .is_some_and(|time| time.elapsed() < RECENT_CONNECTION)
            {
                return None;
            }
            connections
                .http2_servers
                .iter()
                .rev()
                .filter(|server| server.origin.1.port_u16().unwrap_or(443) == port)
                .cloned()
                .collect()
        };
        let servers: Vec<_> = servers
            .into_iter()
            .filter(|server| {
                certificate_covers_host(&server.certificate, host) &&
                    !override_manager.is_overridden(&server.certificate)
            })
            .collect();
        if servers.is_empty() || self.proxy_matcher.intercept(destination).is_some() {
            return None;
        }

        let addresses: Vec<_> = RESOLVER
            .clone()
            .lookup(replace_host(host).into_owned())
            .await
            .ok()?
            .iter()
            .map(|address| address.ip())
            .collect();
        let origin = servers
            .into_iter()
            .find(|server| addresses.contains(&server.address))
            .map(|server| server.origin);

        let now = Instant::now();
        let mut connections = self.connector.connections.lock();
        connections.shared.retain(|_, shared| shared.expiry > now);
        // A server may have refused the origin in the meantime.
        if let Some(shared) = connections.shared.get(&key) {
            return shared.origin.clone();
        }
        connections.shared.insert(
            key,
            SharedConnection {
                origin: origin.clone(),
                expiry: now + SHARED_CONNECTION_LIFETIME,
            },
        );
        origin
    }
}

impl Deref for ServoClient {
    type Target = HyperClient;

    fn deref(&self) -> &HyperClient {
        &self.client
    }
}

/// Create a client for a [`TlsConfig`] that uses the given overrides. These are `None` if it
/// ignores certificate errors.
pub fn create_http_client(
    tls_config: TlsConfig,
    override_manager: Option<CertificateErrorOverrideManager>,
) -> ServoClient {
    let proxy_connector = ProxyConnector::new();
    let proxy_matcher = proxy_connector.matcher.clone();
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(tls_config)
        .https_or_http()
        .enable_http1()
        .enable_http2()
        .wrap_connector(proxy_connector);

    let connector = InstrumentedConnector::from(connector);
    let client = Client::builder(TokioExecutor {})
        .http1_title_case_headers(true)
        // The default 16 KiB size is insufficient for certain sites like YouTube
        .http2_max_header_list_size(HTTP2_MAX_HEADER_LIST_SIZE)
        // This is necessary to allow hyper to perform various background tasks for HTTP/2.
        .timer(TokioTimer::new())
        // This is necessary for hyper to reap unused idle keep-alive connections.
        .pool_timer(TokioTimer::new())
        // Other browsers control the maximum connections per host, tyipcally set to 6, but hyper
        // does not allow controlling this directly. Until we have code to manually do that, this
        // limit controls the maximum idle connections per host, which we still don't want to grow
        // without bound.
        .pool_max_idle_per_host(6)
        .build(connector.clone());
    ServoClient {
        client,
        connector,
        proxy_matcher,
        override_manager,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified};
    use rustls::{DigitallySignedStruct, SignatureScheme};

    use super::*;

    /// Accepts `valid.test` only, and counts how often it is asked.
    #[derive(Debug, Default)]
    struct CountingVerifier(AtomicUsize);

    impl ServerCertVerifier for CountingVerifier {
        fn verify_server_cert(
            &self,
            _: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            server_name: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            self.0.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(50));
            if server_name.to_str() == "valid.test" {
                Ok(ServerCertVerified::assertion())
            } else {
                Err(rustls::Error::General("invalid".into()))
            }
        }

        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            unreachable!()
        }

        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            unreachable!()
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![]
        }
    }

    #[test]
    fn only_accepted_certificates_are_not_verified_again() {
        let counter = Arc::new(CountingVerifier::default());
        let verifier = CertificateVerificationOverrideVerifier {
            main_verifier: counter.clone(),
            verified_servers: Default::default(),
            ignore_certificate_errors: false,
            override_manager: Default::default(),
        };
        let verify = |host: &'static str, certificate: &'static [u8]| {
            verifier
                .verify_once(
                    &CertificateDer::from(certificate),
                    &[],
                    &ServerName::try_from(host).unwrap(),
                    &[],
                    UnixTime::now(),
                )
                .is_ok()
        };
        let count = || counter.0.swap(0, Ordering::Relaxed);

        std::thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| assert!(verify("valid.test", b"first")));
            }
        });
        assert_eq!(count(), 1);
        assert!(verify("valid.test", b"second"));
        assert_eq!(count(), 1);
        for _ in 0..2 {
            assert!(!verify("other.test", b"first"));
        }
        assert_eq!(count(), 2);
    }

    #[test]
    fn only_successful_lookups_are_used_again() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let resolver = Resolver::default();
        let lookup = |host: &str| runtime.block_on(resolver.clone().lookup(host.to_owned()));
        let first = lookup("localhost").unwrap();
        assert!(!first.is_empty());
        assert!(Arc::ptr_eq(&first, &lookup("localhost").unwrap()));
        assert!(lookup("host.invalid").is_err());
        assert_eq!(resolver.lookups.lock().len(), 1);
    }
}
