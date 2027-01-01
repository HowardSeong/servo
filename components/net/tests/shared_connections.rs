/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tests for using one HTTP/2 connection for several origins. The certificate of the server is
//! valid for `first.test`, `second.test`, `refused.test` and `elsewhere.test`.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioExecutor, TokioIo};
use net::async_runtime::{spawn_blocking_task, spawn_task};
use net::connector::{
    BoxedBody, CACertificates, CertificateErrorOverrideManager, ServoClient, create_http_client,
    create_tls_config,
};
use net::embedder::NetToEmbedderMsg;
use net::test_util::{create_generic_embedder_proxy, replace_host_table};
use parking_lot::Mutex;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use servo_config::prefs;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

const CA: &[u8] = include_bytes!("shared_connections_ca.crt");
const CERTIFICATE: &[u8] = include_bytes!("shared_connections.crt");
const KEY: &[u8] = include_bytes!("shared_connections.key");

/// The number of the connection, the method and the host of each request.
type Log = Arc<Mutex<Vec<(usize, String, String)>>>;

struct Server {
    port: u16,
    log: Log,
    /// The number of connections.
    accepted: Arc<AtomicUsize>,
}

impl Server {
    /// Start a server that only answers requests for `refused.test` on connections that started
    /// with this host.
    fn start(protocol: &'static str) -> Self {
        Self::start_slow(protocol, Duration::ZERO)
    }

    /// Like `start`, but wait before each handshake.
    fn start_slow(protocol: &'static str, delay: Duration) -> Self {
        // This also starts the runtime.
        create_generic_embedder_proxy::<NetToEmbedderMsg>();
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

        let mut config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from_pem_slice(CERTIFICATE).unwrap()],
                PrivateKeyDer::from_pem_slice(KEY).unwrap(),
            )
            .unwrap();
        config.alpn_protocols = vec![protocol.into()];
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener =
            spawn_blocking_task(async { TcpListener::bind("127.0.0.1:0").await.unwrap() });
        let port = listener.local_addr().unwrap().port();
        let log = Log::default();
        let server_log = log.clone();
        let accepted = Arc::<AtomicUsize>::default();
        let server_accepted = accepted.clone();
        spawn_task(async move {
            for connection in 0.. {
                let (stream, _) = listener.accept().await.unwrap();
                server_accepted.fetch_add(1, Ordering::Relaxed);
                let (acceptor, log) = (acceptor.clone(), server_log.clone());
                spawn_task(async move {
                    tokio::time::sleep(delay).await;
                    let Ok(stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    let service = service_fn(move |request: Request<Incoming>| {
                        let host = request.uri().host().map(str::to_owned).unwrap_or_else(|| {
                            let host = request.headers()["host"].to_str().unwrap();
                            host.split(':').next().unwrap().to_owned()
                        });
                        let mut log = log.lock();
                        let first = log
                            .iter()
                            .find(|(other, ..)| *other == connection)
                            .map_or(host.clone(), |(_, _, host)| host.clone());
                        log.push((connection, request.method().to_string(), host.clone()));
                        let mut response = Response::new(Full::new(Bytes::from(host.clone())));
                        if host == "refused.test" && first != host {
                            *response.status_mut() = StatusCode::MISDIRECTED_REQUEST;
                        }
                        async { Ok::<_, Infallible>(response) }
                    });
                    let _ = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        Self {
            port,
            log,
            accepted,
        }
    }

    fn requests(&self) -> Vec<(usize, String, String)> {
        std::mem::take(&mut self.log.lock())
    }

    /// Send a request, and return the status and the body of the response.
    fn send(&self, client: &ServoClient, method: Method, host: &str) -> Option<(u16, String)> {
        self.send_body(client, method, host, "")
    }

    fn send_body(
        &self,
        client: &ServoClient,
        method: Method,
        host: &str,
        body: &'static str,
    ) -> Option<(u16, String)> {
        let body: BoxedBody = if body.is_empty() {
            Empty::new().map_err(|never| match never {}).boxed()
        } else {
            Full::from(body).map_err(|never| match never {}).boxed()
        };
        let request = Request::builder()
            .method(method)
            .uri(format!("https://{host}:{}/", self.port))
            .body(body)
            .unwrap();
        let client = client.clone();
        spawn_blocking_task(async move {
            let response = client.send(request).await.ok()?;
            let status = response.status().as_u16();
            let body = response.into_body().collect().await.ok()?.to_bytes();
            Some((status, String::from_utf8(body.to_vec()).unwrap()))
        })
    }
}

fn client(manager: Option<CertificateErrorOverrideManager>, trusted: bool) -> ServoClient {
    static CLIENTS: AtomicUsize = AtomicUsize::new(0);
    static SETUP: Mutex<()> = Mutex::new(());
    let _guard = SETUP.lock();
    if CLIENTS.fetch_add(1, Ordering::Relaxed) == 0 {
        // The verifiers of some platforms do not accept certificates that are valid for long.
        let mut preferences = prefs::get().clone();
        preferences.network_use_webpki_roots = true;
        prefs::set(preferences);
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        let mut table: HashMap<_, _> = ["first.test", "second.test", "refused.test", "other.test"]
            .into_iter()
            .map(|host| (host.to_owned(), local))
            .collect();
        table.insert("elsewhere.test".into(), "127.0.0.2".parse().unwrap());
        replace_host_table(table);
    }
    let certificates = if trusted {
        CACertificates::Override(vec![CertificateDer::from_pem_slice(CA).unwrap()])
    } else {
        CACertificates::Default
    };
    let ignore_errors = manager.is_none();
    create_http_client(
        create_tls_config(
            certificates,
            ignore_errors,
            manager.clone().unwrap_or_default(),
        ),
        manager,
    )
}

fn entry(connection: usize, method: &str, host: &str) -> (usize, String, String) {
    (connection, method.into(), host.into())
}

fn answer(host: &str) -> Option<(u16, String)> {
    Some((200, host.into()))
}

#[test]
fn origins_share_a_connection() {
    let server = Server::start("h2");
    let client = client(Some(Default::default()), true);
    for host in ["first.test", "second.test", "second.test", "first.test"] {
        assert_eq!(server.send(&client, Method::GET, host), answer(host));
    }
    assert_eq!(
        server.requests(),
        [
            entry(0, "GET", "first.test"),
            entry(0, "GET", "second.test"),
            entry(0, "GET", "second.test"),
            entry(0, "GET", "first.test"),
        ]
    );
}

#[test]
fn requests_with_a_body_use_their_own_connection() {
    let server = Server::start("h2");
    let client = client(Some(Default::default()), true);
    server.send(&client, Method::GET, "first.test");
    assert_eq!(
        server.send_body(&client, Method::POST, "second.test", "data"),
        answer("second.test")
    );
    assert_eq!(
        server.requests(),
        [
            entry(0, "GET", "first.test"),
            entry(1, "POST", "second.test"),
        ]
    );
}

#[test]
fn refused_requests_are_repeated() {
    let server = Server::start("h2");
    let client = client(Some(Default::default()), true);
    server.send(&client, Method::GET, "first.test");
    for _ in 0..2 {
        assert_eq!(
            server.send(&client, Method::GET, "refused.test"),
            answer("refused.test")
        );
    }
    assert_eq!(
        server.requests(),
        [
            entry(0, "GET", "first.test"),
            entry(0, "GET", "refused.test"),
            entry(1, "GET", "refused.test"),
            entry(1, "GET", "refused.test"),
        ]
    );
}

#[test]
fn certificate_and_address_have_to_match() {
    let server = Server::start("h2");
    let client = client(Some(Default::default()), true);
    server.send(&client, Method::GET, "first.test");
    // The certificate is not valid for the first host, and the other one has another address.
    assert_eq!(server.send(&client, Method::GET, "other.test"), None);
    assert_eq!(server.send(&client, Method::GET, "elsewhere.test"), None);
    assert_eq!(server.requests(), [entry(0, "GET", "first.test")]);
}

#[test]
fn http1_connections_are_not_shared() {
    let server = Server::start("http/1.1");
    let client = client(Some(Default::default()), true);
    for host in ["first.test", "second.test"] {
        assert_eq!(server.send(&client, Method::GET, host), answer(host));
    }
    assert_eq!(
        server.requests(),
        [
            entry(0, "GET", "first.test"),
            entry(1, "GET", "second.test")
        ]
    );
}

#[test]
fn unverified_certificates_are_not_shared() {
    // Once with an exception for the certificate, and once without any verification.
    let manager = CertificateErrorOverrideManager::new();
    manager.add_override(&CertificateDer::from_pem_slice(CERTIFICATE).unwrap());
    for manager in [Some(manager), None] {
        let server = Server::start("h2");
        let client = client(manager, false);
        for host in ["first.test", "second.test"] {
            assert_eq!(server.send(&client, Method::GET, host), answer(host));
        }
        assert_eq!(
            server.requests(),
            [
                entry(0, "GET", "first.test"),
                entry(1, "GET", "second.test")
            ]
        );
    }
}

/// Send requests at the same time, and return the numbers of the connections they used.
fn send_together(server: &Server, client: &ServoClient, count: usize) -> Vec<usize> {
    std::thread::scope(|scope| {
        let threads: Vec<_> = (0..count)
            .map(|_| scope.spawn(|| server.send(client, Method::GET, "first.test")))
            .collect();
        for thread in threads {
            assert_eq!(thread.join().unwrap(), answer("first.test"));
        }
    });
    server
        .requests()
        .into_iter()
        .map(|(connection, ..)| connection)
        .collect()
}

#[test]
fn simultaneous_requests_share_the_first_connection() {
    for delay in [0, 200] {
        let server = Server::start_slow("h2", Duration::from_millis(delay));
        let client = client(Some(Default::default()), true);
        let connections = send_together(&server, &client, 20);
        assert_eq!(connections, [connections[0]; 20]);
        // Only some of the requests have tried to connect.
        assert!(server.accepted.load(Ordering::Relaxed) <= 6);
    }
}

#[test]
fn http1_requests_do_not_wait_for_the_first_handshake() {
    let server = Server::start_slow("http/1.1", Duration::from_millis(1000));
    let client = client(Some(Default::default()), true);
    std::thread::scope(|scope| {
        let requests = scope.spawn(|| send_together(&server, &client, 6));
        // No handshake has started yet.
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(server.accepted.load(Ordering::Relaxed), 6);
        assert_eq!(requests.join().unwrap().len(), 6);
    });
}

#[test]
fn simultaneous_http1_requests_use_several_connections() {
    let server = Server::start("http/1.1");
    let client = client(Some(Default::default()), true);
    assert_eq!(send_together(&server, &client, 20).len(), 20);
    assert!(server.accepted.load(Ordering::Relaxed) > 1);
}

#[test]
fn requests_do_not_wait_for_a_failed_connection() {
    let server = Server::start("h2");
    let client = client(Some(Default::default()), true);
    // The certificate is not valid for this host.
    std::thread::scope(|scope| {
        let threads: Vec<_> = (0..5)
            .map(|_| scope.spawn(|| server.send(&client, Method::GET, "other.test")))
            .collect();
        for thread in threads {
            assert_eq!(thread.join().unwrap(), None);
        }
    });
    assert_eq!(server.requests(), []);
}
