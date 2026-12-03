//! Fetch backends for ShoutingToad.
//!
//! A [`FetchBackend`] turns a [`FetchRequest`] into a [`FetchResponse`] or a
//! [`crate::net::FetchError`]. Every network fetch in the crawler goes through
//! this trait so replay and archive backends can plug in without changing crawl
//! or audit logic.
//!
//! Planned implementations:
//! - [`LiveBackend`]: live HTTP and HTTPS requests via `reqwest`.
//! - `SavedHtml` (coming in this update): replay from a `--save-html` store.
//! - `Wayback` (coming in this update): replay from Wayback Machine captures.
//!
//! ```no_run
//! use shouting_toad::backend::{FetchBackend, FetchRequest, LiveBackend};
//! use std::sync::{atomic::AtomicBool, Arc};
//! use std::time::Duration;
//!
//! let client = reqwest::blocking::Client::new();
//! let stop = Arc::new(AtomicBool::new(false));
//! let backend = LiveBackend::new(client, 20, Duration::ZERO, stop);
//! let resp = backend.fetch(&FetchRequest::get("https://example.com")).unwrap();
//! println!("{} ({} bytes)", resp.status, resp.body.len());
//! ```

use crate::hosts::{host_key, HostTable};
use crate::net::{classify, ErrorClass, FetchError};
use crate::tls::TlsCert;
use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub(crate) const HTML_LIMIT: usize = 15 * 1024 * 1024;
pub(crate) const ACCEPT_HTML: &str =
    "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

/// One request to a backend.
#[derive(Clone, Debug)]
pub struct FetchRequest<'a> {
    pub url: &'a str,
    /// HEAD instead of GET (live backends only; replay backends answer a HEAD like a GET without the body).
    pub head: bool,
    /// Largest body to keep, in bytes (decompressed).
    pub limit: usize,
    pub accept: &'a str,
    /// Overrides the client's user agent for this request.
    pub user_agent: Option<&'a str>,
}

impl<'a> FetchRequest<'a> {
    /// Build a GET request accepting HTML with a 15 MiB body limit.
    pub fn get(url: &'a str) -> Self {
        Self {
            url,
            head: false,
            limit: HTML_LIMIT,
            accept: ACCEPT_HTML,
            user_agent: None,
        }
    }
}

/// What came back from a backend fetch.
#[derive(Clone, Debug, Default)]
pub struct FetchResponse {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub version: String,
    pub elapsed_ms: u64,
    pub body: Vec<u8>,
    pub transfer: usize,
    pub encoding: String,
}

impl FetchResponse {
    /// Return the first header value matching `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Pluggable transport that serves [`FetchRequest`]s for the crawler.
pub trait FetchBackend: Send + Sync {
    /// Short name for logs and run.json: "live", "saved-html", "wayback".
    fn name(&self) -> &'static str;
    /// Fetch the requested URL or return a classified [`FetchError`].
    fn fetch(&self, req: &FetchRequest) -> Result<FetchResponse, FetchError>;
}

/// Live HTTP and HTTPS backend backed by `reqwest::blocking::Client`.
pub struct LiveBackend {
    client: reqwest::blocking::Client,
    timeout_secs: u64,
    delay: Duration,
    stop: Arc<AtomicBool>,
    pub hosts: Arc<HostTable>,
    pub tls: Arc<Mutex<HashMap<String, TlsCert>>>,
}

impl LiveBackend {
    /// Create a live backend with fresh per-host pacing and TLS certificate tables.
    pub fn new(
        client: reqwest::blocking::Client,
        timeout_secs: u64,
        delay: Duration,
        stop: Arc<AtomicBool>,
    ) -> Self {
        Self {
            client,
            timeout_secs,
            delay,
            stop,
            hosts: Arc::new(HostTable::default()),
            tls: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl FetchBackend for LiveBackend {
    fn name(&self) -> &'static str {
        "live"
    }

    fn fetch(&self, req: &FetchRequest) -> Result<FetchResponse, FetchError> {
        let wait = self.hosts.reserve(&host_key(req.url), self.delay);
        if !wait.is_zero() {
            thread::sleep(wait);
        }
        let t0 = Instant::now();
        let builder = if req.head {
            self.client.head(req.url)
        } else {
            self.client.get(req.url)
        };
        let builder = match req.user_agent {
            Some(ua) => builder.header("User-Agent", ua),
            None => builder,
        };
        let resp = builder
            .header("Accept", req.accept)
            .header("Accept-Encoding", "gzip, deflate, br")
            .send()
            .map_err(|e| FetchError {
                class: classify(&e),
                msg: describe_error(e),
            })?;
        let status = resp.status();
        let host = host_key(req.url);
        if status.as_u16() != 429 {
            self.hosts.ok(&host);
        }
        if req
            .url
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
            && !host.is_empty()
            && !self.tls.lock().unwrap().contains_key(&host)
        {
            if let Some(der) = resp
                .extensions()
                .get::<reqwest::tls::TlsInfo>()
                .and_then(|t| t.peer_certificate())
            {
                if let Some(mut cert) = crate::tls::parse_cert(der) {
                    cert.host = host.clone();
                    self.tls.lock().unwrap().entry(host).or_insert(cert);
                }
            }
        }
        let headers: Vec<(String, String)> = resp
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_string(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();
        let version = format!("{:?}", resp.version());
        let encoding = resp
            .headers()
            .get("content-encoding")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let mut raw = Vec::new();
        if !req.head {
            // reqwest's blocking timeout is per read, so a server dripping a byte every few seconds
            // would hold this worker forever: enforce the timeout over the whole body, and stop.
            let deadline = t0 + Duration::from_secs(self.timeout_secs.max(1));
            let mut body = resp.take(req.limit as u64);
            let mut buf = [0u8; 16 * 1024];
            loop {
                if self.stop.load(Ordering::Relaxed) {
                    return Err(FetchError {
                        msg: "Stopped".into(),
                        class: ErrorClass::Other,
                    });
                }
                if Instant::now() > deadline {
                    return Err(FetchError {
                        msg: format!(
                            "Timeout: the body took longer than {}s to download",
                            self.timeout_secs.max(1)
                        ),
                        class: ErrorClass::Timeout,
                    });
                }
                match body.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => raw.extend_from_slice(&buf[..n]),
                }
            }
        }
        let elapsed_ms = t0.elapsed().as_millis() as u64;
        let transfer = raw.len();
        let body = decompress(&encoding, raw, req.limit);
        Ok(FetchResponse {
            status: status.as_u16(),
            reason: status.canonical_reason().unwrap_or("").to_string(),
            headers,
            version,
            elapsed_ms,
            body,
            transfer,
            encoding,
        })
    }
}

pub(crate) fn decompress(encoding: &str, raw: Vec<u8>, limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let ok = match encoding {
        "gzip" | "x-gzip" => flate2::read::GzDecoder::new(&raw[..])
            .take(limit as u64)
            .read_to_end(&mut out)
            .is_ok(),
        "deflate" => {
            flate2::read::ZlibDecoder::new(&raw[..])
                .take(limit as u64)
                .read_to_end(&mut out)
                .is_ok()
                || {
                    out.clear();
                    flate2::read::DeflateDecoder::new(&raw[..])
                        .take(limit as u64)
                        .read_to_end(&mut out)
                        .is_ok()
                }
        }
        "br" => brotli_decompressor::Decompressor::new(&raw[..], 4096)
            .take(limit as u64)
            .read_to_end(&mut out)
            .is_ok(),
        _ => return raw,
    };
    if ok {
        out
    } else {
        raw
    }
}

pub(crate) fn describe_error(e: reqwest::Error) -> String {
    use std::error::Error;
    // rustls reports handshake failures as io::ErrorKind::InvalidData inside the connect error.
    // The io errors nest through get_ref(), not source().
    let tls = std::iter::successors(e.source(), |&s| s.source()).any(|s| {
        let mut io = s.downcast_ref::<std::io::Error>();
        while let Some(i) = io {
            if i.kind() == std::io::ErrorKind::InvalidData {
                return true;
            }
            io = i.get_ref().and_then(|r| r.downcast_ref::<std::io::Error>());
        }
        false
    });
    let mut msg = if e.is_timeout() {
        "Timeout".to_string()
    } else if e.is_connect() && tls {
        "SSL/TLS error".to_string()
    } else if e.is_connect() {
        "Connection failed".to_string()
    } else {
        "Request failed".to_string()
    };
    let mut src = e.source();
    let mut detail = String::new();
    while let Some(s) = src {
        detail = s.to_string();
        src = s.source();
    }
    if !detail.is_empty() {
        msg.push_str(": ");
        msg.push_str(&detail);
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    fn serve_once(response: Vec<u8>) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first_line = String::new();
            let _ = reader.read_line(&mut first_line);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
            }
            stream.write_all(&response).unwrap();
            stream.flush().unwrap();
            first_line
        });
        (format!("http://127.0.0.1:{port}/"), handle)
    }

    #[test]
    fn live_backend_fetches_and_decompresses() {
        let plain = b"<html><body>Hello ShoutingToad</body></html>";
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(plain).unwrap();
        let compressed = enc.finish().unwrap();

        let mut raw_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            compressed.len()
        )
        .into_bytes();
        raw_resp.extend_from_slice(&compressed);

        let (url, server) = serve_once(raw_resp);
        let backend = LiveBackend::new(
            reqwest::blocking::Client::new(),
            10,
            Duration::ZERO,
            Arc::new(AtomicBool::new(false)),
        );
        let resp = backend.fetch(&FetchRequest::get(&url)).unwrap();
        let req_line = server.join().unwrap();

        assert!(req_line.starts_with("GET "));
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, plain);
        assert_eq!(resp.transfer, compressed.len());
        assert_eq!(resp.encoding, "gzip");
    }

    #[test]
    fn live_backend_head_has_empty_body() {
        let raw_resp = b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 128\r\nConnection: close\r\n\r\n".to_vec();
        let (url, server) = serve_once(raw_resp);
        let backend = LiveBackend::new(
            reqwest::blocking::Client::new(),
            10,
            Duration::ZERO,
            Arc::new(AtomicBool::new(false)),
        );
        let mut req = FetchRequest::get(&url);
        req.head = true;
        let resp = backend.fetch(&req).unwrap();
        let req_line = server.join().unwrap();

        assert!(req_line.starts_with("HEAD "));
        assert_eq!(resp.status, 200);
        assert!(resp.body.is_empty());
        assert_eq!(resp.transfer, 0);
    }

    #[test]
    fn fetch_response_header_is_case_insensitive() {
        let resp = FetchResponse {
            headers: vec![
                ("Content-Type".into(), "text/html".into()),
                ("X-Cache-Status".into(), "HIT".into()),
            ],
            ..Default::default()
        };
        assert_eq!(resp.header("content-type"), Some("text/html"));
        assert_eq!(resp.header("CONTENT-TYPE"), Some("text/html"));
        assert_eq!(resp.header("x-cache-status"), Some("HIT"));
        assert_eq!(resp.header("missing"), None);
    }
}
