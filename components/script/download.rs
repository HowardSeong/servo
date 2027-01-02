/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Resources that are saved instead of displayed. Their bodies go directly from the network to the
//! embedder, so that they do not depend on the document that requested them.

use std::cell::Cell;

use embedder_traits::{Download, DownloadData, EmbedderMsg, ScriptToEmbedderChan};
use headers::{ContentLength, HeaderMapExt};
use mime::Mime;
use net_traits::mime_classifier::{MediaType, MimeClassifier};
use net_traits::request::{CredentialsMode, Initiator, Referrer, RequestBuilder};
use net_traits::{FetchMetadata, FetchResponseMsg, Metadata, fetch_async};
use percent_encoding::percent_decode_str;
use servo_base::generic_channel::{self, GenericSender};
use servo_base::id::WebViewId;
use servo_url::ServoUrl;

use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::document::Document;
use crate::url::ensure_blob_referenced_by_url_is_kept_alive;

/// The longest name that common file systems accept is 255 bytes. Leave space for a suffix.
const LONGEST_NAME: usize = 200;

#[derive(Clone)]
pub(crate) struct DownloadSink {
    sender: GenericSender<DownloadData>,
    /// The bytes that are still missing, if the server has told the length.
    missing: Option<Cell<u64>>,
}

impl DownloadSink {
    pub(crate) fn new(
        webview_id: WebViewId,
        embedder: &ScriptToEmbedderChan,
        metadata: &Metadata,
        suggested_name: Option<&str>,
    ) -> Option<Self> {
        let (sender, receiver) = generic_channel::channel()?;
        let length = metadata
            .headers
            .as_ref()
            // The length is the one of the compressed data.
            .filter(|headers| !headers.contains_key(http::header::CONTENT_ENCODING))
            .and_then(|headers| headers.typed_get::<ContentLength>())
            .map(|length| length.0);
        let download = Download {
            url: metadata.final_url.clone().into_url(),
            file_name: file_name(metadata, suggested_name),
            length,
        };
        let _ = embedder.send(EmbedderMsg::StartDownload(webview_id, download, receiver));
        Some(Self {
            sender,
            missing: length.map(Cell::new),
        })
    }

    /// The embedder cancels a download by closing the channel, which is not reported.
    pub(crate) fn process(&self, message: FetchResponseMsg) {
        let data = match message {
            FetchResponseMsg::ProcessResponseChunk(_, chunk) => {
                if let Some(missing) = &self.missing {
                    missing.set(missing.get().saturating_sub(chunk.len() as u64));
                }
                DownloadData::Chunk(chunk.to_vec())
            },
            // The network does not report connections that end too early.
            FetchResponseMsg::ProcessResponseEOF(_, Ok(()), _)
                if self.missing.as_ref().is_some_and(|missing| missing.get() > 0) =>
            {
                DownloadData::Failed("The connection was closed".to_owned())
            },
            FetchResponseMsg::ProcessResponseEOF(_, Ok(()), _) => DownloadData::Finished,
            FetchResponseMsg::ProcessResponseEOF(_, Err(error), _) => {
                DownloadData::Failed(format!("{error:?}"))
            },
            _ => return,
        };
        let _ = self.sender.send(data);
    }
}

/// Whether a navigation to this response saves it.
/// <https://html.spec.whatwg.org/multipage/#process-a-navigate-response>
pub(crate) fn is_download(metadata: &Metadata) -> bool {
    if !metadata.status.is_success() || metadata.status.in_range(204..=205) {
        return false;
    }
    if content_disposition(metadata).is_some_and(|value| is_attachment(&value)) {
        return true;
    }
    let content_type: Option<Mime> = metadata
        .content_type
        .clone()
        .map(|content_type| content_type.into_inner().into());
    // A type that is missing or explicitly unknown is found out from the contents.
    content_type.is_some_and(|content_type| {
        !MimeClassifier::is_explicit_unknown(&content_type) &&
            !MimeClassifier::is_displayed_as_text(&content_type) &&
            matches!(
                MimeClassifier::get_media_type(&content_type),
                None | Some(MediaType::Font)
            )
    })
}

/// <https://html.spec.whatwg.org/multipage/#downloading-hyperlinks>
///
/// Returns false if the attribute does not apply, and the link has to be followed.
pub(crate) fn download_hyperlink(document: &Document, url: ServoUrl, suggested_name: &str) -> bool {
    let global = document.global();
    let is_local = matches!(url.scheme(), "blob" | "data");
    if !is_local && url.origin() != *global.origin().immutable() {
        return false;
    }
    save(document, url, Some(suggested_name));
    true
}

/// Save a resource for the user or the page, whatever its type is.
pub(crate) fn save(document: &Document, url: ServoUrl, suggested_name: Option<&str>) {
    let global = document.global();
    // The page may revoke a blob URL right after the click.
    let url = ensure_blob_referenced_by_url_is_kept_alive(&global, url);
    let webview_id = document.webview_id();
    let request = RequestBuilder::new(
        Some(webview_id),
        url,
        Referrer::ReferrerUrl(document.url()),
    )
    .initiator(Initiator::Download)
    .credentials_mode(CredentialsMode::Include)
    .use_url_credentials(true)
    .referrer_policy(document.get_referrer_policy())
    .origin(global.origin().immutable().clone())
    .pipeline_id(Some(global.pipeline_id()))
    .client(global.request_client(None))
    .policy_container(global.policy_container());

    let embedder = global.script_to_embedder_chan().clone();
    let suggested_name = suggested_name.map(str::to_owned);
    let mut sink = None;
    let callback = move |message| {
        if let FetchResponseMsg::ProcessResponse(_, Ok(metadata)) = &message {
            let metadata = FetchMetadata::metadata(metadata);
            if metadata.status.is_success() {
                sink = DownloadSink::new(webview_id, &embedder, metadata, suggested_name.as_deref());
            }
        } else if let Some(sink) = &sink {
            sink.process(message);
        }
    };
    fetch_async(
        &global.core_resource_thread(),
        request,
        None,
        Box::new(callback),
    );
}

fn content_disposition(metadata: &Metadata) -> Option<String> {
    let value = metadata
        .headers
        .as_ref()?
        .get(http::header::CONTENT_DISPOSITION)?
        .as_bytes();
    // Names are often sent as UTF-8, although the header does not allow it.
    Some(match std::str::from_utf8(value) {
        Ok(value) => value.to_owned(),
        Err(_) => value.iter().map(|byte| *byte as char).collect(),
    })
}

/// Everything but "inline" is an attachment. Without a type, there are only parameters.
/// <https://httpwg.org/specs/rfc6266.html#disposition.type>
fn is_attachment(value: &str) -> bool {
    let kind = value.split(';').next().unwrap_or_default().trim();
    !kind.is_empty() && !kind.contains('=') && !kind.eq_ignore_ascii_case("inline")
}

/// The parameters of a header, without the quotes around their values.
fn parameters(value: &str) -> Vec<(String, String)> {
    let mut parts = vec![String::new()];
    let mut quoted = false;
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        match character {
            '"' => quoted = !quoted,
            '\\' if quoted => parts.last_mut().unwrap().extend(characters.next()),
            ';' if !quoted => parts.push(String::new()),
            _ => parts.last_mut().unwrap().push(character),
        }
    }
    parts
        .iter()
        .filter_map(|part| part.split_once('='))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect()
}

fn disposition_name(value: &str) -> Option<String> {
    let parameters = parameters(value);
    let find = |wanted| {
        parameters
            .iter()
            .find(|(name, _)| name == wanted)
            .map(|(_, value)| value.as_str())
    };
    // <https://httpwg.org/specs/rfc8187.html>
    if let Some(value) = find("filename*") {
        let mut parts = value.splitn(3, '\'');
        if let (Some(charset), Some(_), Some(name)) = (parts.next(), parts.next(), parts.next()) {
            let bytes: Vec<u8> = percent_decode_str(name).collect();
            let encoding = encoding_rs::Encoding::for_label(charset.as_bytes())
                .unwrap_or(encoding_rs::UTF_8);
            return Some(encoding.decode_without_bom_handling(&bytes).0.into_owned());
        }
    }
    // Servers also use percent encoding here, like the other parameter.
    find("filename").map(|name| {
        percent_decode_str(name)
            .decode_utf8()
            .map_or_else(|_| name.to_owned(), |name| name.into_owned())
    })
}

fn file_name(metadata: &Metadata, suggested_name: Option<&str>) -> String {
    let disposition = content_disposition(metadata);
    let url = &metadata.final_url;
    let from_url = || {
        if matches!(url.scheme(), "blob" | "data") {
            return None;
        }
        let segment = url.path_segments()?.next_back()?;
        Some(percent_decode_str(segment).decode_utf8_lossy().into_owned())
    };
    let name = disposition
        .and_then(|value| disposition_name(&value))
        .map(|name| safe_name(&name))
        .filter(|name| !name.is_empty())
        .or_else(|| suggested_name.map(safe_name))
        .filter(|name| !name.is_empty())
        .or_else(|| from_url().map(|name| safe_name(&name)))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "download".to_owned());
    if name.contains('.') {
        return name;
    }
    let content_type: Option<Mime> = metadata
        .content_type
        .clone()
        .map(|content_type| content_type.into_inner().into());
    let extension = content_type.and_then(|content_type| {
        Some(match content_type.essence_str() {
            "text/plain" => "txt",
            "text/html" => "html",
            "image/jpeg" => "jpg",
            "application/octet-stream" => return None,
            essence => mime_guess::get_mime_extensions_str(essence)?.first()?,
        })
    });
    match extension {
        Some(extension) => format!("{name}.{extension}"),
        None => name,
    }
}

/// A name that cannot leave the folder, hide the file, or has a meaning for the system.
fn safe_name(name: &str) -> String {
    let name: String = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .chars()
        .map(|character| match character {
            ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            // Characters that change the direction can hide the real extension.
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '_',
            character if character.is_control() => '_',
            character => character,
        })
        .collect();
    let name = name.trim_start_matches(['.', ' ']).trim_end_matches(['.', ' ']);
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if extension.len() <= 16 => (stem, Some(extension)),
        _ => (name, None),
    };
    let mut stem = stem.to_owned();
    while stem.len() + extension.map_or(0, |extension| extension.len() + 1) > LONGEST_NAME {
        stem.pop();
    }
    // Windows opens devices by these names, with any extension.
    let device = stem.split('.').next().unwrap_or_default().to_ascii_uppercase();
    let is_device = matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL") ||
        device.len() == 4 &&
            (device.starts_with("COM") || device.starts_with("LPT")) &&
            device.ends_with(|character: char| character.is_ascii_digit());
    if is_device {
        stem.insert(0, '_');
    }
    match extension {
        Some(extension) => format!("{stem}.{extension}"),
        None => stem,
    }
}

#[cfg(test)]
mod tests {
    use super::{disposition_name, is_attachment, safe_name};

    #[test]
    fn names_of_dispositions() {
        for (value, name) in [
            ("attachment; filename=a.txt", "a.txt"),
            ("attachment; filename=\"a; \\\"b\\\".txt\"", "a; \"b\".txt"),
            ("attachment; filename=x; filename*=UTF-8''%ED%95%9C.txt", "한.txt"),
            ("attachment; FILENAME=\"%ED%95%9C.txt\"", "한.txt"),
            ("attachment; filename=\"100%.txt\"", "100%.txt"),
        ] {
            assert_eq!(disposition_name(value).as_deref(), Some(name), "{value}");
        }
        assert!(is_attachment("ATTACHMENT"));
        assert!(!is_attachment("inline; filename=a"));
        assert!(!is_attachment("filename=a"));
    }

    #[test]
    fn safe_names() {
        assert_eq!(safe_name("../../.bashrc"), "bashrc");
        assert_eq!(safe_name("C:\\a\\b.exe"), "b.exe");
        assert_eq!(safe_name("con.txt"), "_con.txt");
        assert_eq!(safe_name("a\u{202e}txt.exe"), "a_txt.exe");
        assert!(safe_name(&"한".repeat(300)).len() <= 200);
    }
}
