//! Fetch backends for ShoutingToad.
//!
//! A [`FetchBackend`] turns a [`FetchRequest`] into a [`FetchResponse`] or a
//! [`crate::net::FetchError`]. Every network fetch in the crawler goes through
//! this trait so replay and archive backends can plug in without changing crawl
//! or audit logic.
//!
//! Implementations:
//! - [`LiveBackend`]: live HTTP and HTTPS requests via `reqwest`.
//! - [`SavedHtmlBackend`]: replay from a `--save-html` store.
//! - [`WaybackBackend`]: replay from Wayback Machine captures.
//! - [`CommonCrawlBackend`]: replay from Common Crawl index lookups and WARC ranges.
//! - [`WarcBackend`]: replay from a local `.warc` or `.warc.gz` file.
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
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub use crate::archive::cc::CommonCrawlBackend;
pub use crate::archive::wayback::{
    WaybackBackend, ARCHIVE_TIMESTAMP_HEADER, ARCHIVE_URL_HEADER, SOURCE_HEADER,
};
pub use crate::warc::WarcBackend;

/// Ends the status text of a page whose download broke off twice.
pub(crate) const INCOMPLETE: &str = " (download broke off, page incomplete)";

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
    /// Short name for logs and run.json: "live", "saved-html", "wayback", "commoncrawl", "warc".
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
        let (first, whole) = self.fetch_once(req)?;
        if whole {
            return Ok(first);
        }
        // The connection broke off inside the body. Half a page looks like a page without an H1
        // or a footer, so ask again, and say so when that breaks off as well.
        let mut best = match self.fetch_once(req) {
            Ok((again, true)) => return Ok(again),
            Ok((again, false)) if again.body.len() > first.body.len() => again,
            _ => first,
        };
        best.reason = format!("{}{INCOMPLETE}", best.reason);
        Ok(best)
    }
}

impl LiveBackend {
    /// The answer, and whether its whole body arrived.
    fn fetch_once(&self, req: &FetchRequest) -> Result<(FetchResponse, bool), FetchError> {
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
            .map_err(|e| {
                let class = classify(&e);
                let addr = class.is_local().then(|| address_tried(&e)).flatten();
                let mut msg = describe_error(e);
                if class.is_local() {
                    msg = format!("Not checked, failed on our side: {msg}");
                }
                if let Some(a) = addr {
                    msg.push_str(&format!(" (address {a})"));
                }
                FetchError { msg, class }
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
        // Without a length, an old server ends the page by closing the connection, often not cleanly.
        let has_end = resp.version() >= reqwest::Version::HTTP_2
            || resp.headers().contains_key("content-length")
            || resp.headers().contains_key("transfer-encoding");
        let mut raw = Vec::new();
        let mut whole = true;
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
                    Ok(0) => break,
                    Err(_) => {
                        whole = !has_end;
                        break;
                    }
                    Ok(n) => raw.extend_from_slice(&buf[..n]),
                }
            }
        }
        let elapsed_ms = t0.elapsed().as_millis() as u64;
        let transfer = raw.len();
        let body = unpack(&encoding, raw, req.limit, !whole);
        let r = FetchResponse {
            status: status.as_u16(),
            reason: status.canonical_reason().unwrap_or("").to_string(),
            headers,
            version,
            elapsed_ms,
            body,
            transfer,
            encoding,
        };
        Ok((r, whole))
    }
}

#[derive(Clone, Debug)]
struct SavedRow {
    status: u16,
    content_type: String,
    fetched_at: String,
    file: String,
}

/// [`FetchBackend`] that replays HTML pages saved by `--save-html` without making network requests.
pub struct SavedHtmlBackend {
    dir: PathBuf,
    rows: HashMap<String, SavedRow>,
}

impl SavedHtmlBackend {
    /// Open a `--save-html` store directory and load its `index.csv` lookup table.
    pub fn open(dir: &Path) -> Result<Self, String> {
        let index = dir.join(crate::htmlstore::INDEX);
        let text = std::fs::read_to_string(&index)
            .map_err(|e| format!("could not read {}: {e}", index.display()))?;
        let mut records =
            crate::migrate::csv_records(text.trim_start_matches('\u{feff}')).into_iter();
        let header = records
            .next()
            .ok_or_else(|| format!("{} is missing its header row", index.display()))?;
        if header.len() < 8
            || header[0].trim() != "url"
            || header[1].trim() != "final_url"
            || header[2].trim() != "status"
            || header[7].trim() != "file"
        {
            return Err(format!("{} is missing a valid header row", index.display()));
        }
        let mut rows = HashMap::new();
        for r in records {
            if r.len() < 8 {
                continue;
            }
            let status = r[2]
                .trim()
                .parse::<u16>()
                .map_err(|_| format!("invalid status '{}' in {}", r[2], index.display()))?;
            let row = SavedRow {
                status,
                content_type: r[3].clone(),
                fetched_at: r[4].clone(),
                file: r[7].clone(),
            };
            let url = r[0].clone();
            let final_url = r[1].clone();
            if !url.is_empty() {
                rows.insert(url, row.clone());
            }
            if !final_url.is_empty() {
                rows.entry(final_url).or_insert(row);
            }
        }
        Ok(Self {
            dir: dir.to_path_buf(),
            rows,
        })
    }

    fn lookup(&self, url: &str) -> Option<&SavedRow> {
        let try_key = |candidate: &str| -> Option<&SavedRow> {
            if let Some(row) = self.rows.get(candidate) {
                return Some(row);
            }
            if let Some(stripped) = candidate.strip_suffix('/') {
                self.rows.get(stripped)
            } else {
                self.rows.get(&format!("{candidate}/"))
            }
        };
        if let Ok(norm) = crate::crawler::normalize_url(url) {
            if let Some(row) = try_key(norm.as_str()) {
                return Some(row);
            }
        }
        try_key(url)
    }
}

impl FetchBackend for SavedHtmlBackend {
    fn name(&self) -> &'static str {
        "saved-html"
    }

    fn fetch(&self, req: &FetchRequest) -> Result<FetchResponse, FetchError> {
        let t0 = Instant::now();
        let Some(row) = self.lookup(req.url) else {
            return Ok(FetchResponse {
                status: 404,
                reason: "Not in the saved pages".to_string(),
                headers: vec![(SOURCE_HEADER.to_string(), "saved-html".to_string())],
                elapsed_ms: t0.elapsed().as_millis() as u64,
                ..Default::default()
            });
        };

        let mut body = if req.head {
            Vec::new()
        } else {
            crate::htmlstore::load(&self.dir, &row.file).map_err(|e| FetchError {
                msg: format!("{}: {e}", row.file),
                class: ErrorClass::LocalIo,
            })?
        };
        let transfer = body.len();
        if body.len() > req.limit {
            body.truncate(req.limit);
        }

        let mut headers = Vec::new();
        if !row.content_type.is_empty() {
            headers.push(("content-type".to_string(), row.content_type.clone()));
        }
        headers.push((SOURCE_HEADER.to_string(), "saved-html".to_string()));
        headers.push((
            "x-shoutingtoad-fetched-at".to_string(),
            row.fetched_at.clone(),
        ));

        let reason = reqwest::StatusCode::from_u16(row.status)
            .ok()
            .and_then(|s| s.canonical_reason())
            .unwrap_or("")
            .to_string();

        Ok(FetchResponse {
            status: row.status,
            reason,
            headers,
            version: String::new(),
            elapsed_ms: t0.elapsed().as_millis() as u64,
            body,
            transfer,
            encoding: String::new(),
        })
    }
}

pub(crate) fn decompress(encoding: &str, raw: Vec<u8>, limit: usize) -> Vec<u8> {
    unpack(encoding, raw, limit, false)
}

/// `cut`: the download broke off, so keep what could be unpacked. Otherwise a failure means that
/// the encoding is labelled wrong, and the bytes are the page.
fn unpack(encoding: &str, raw: Vec<u8>, limit: usize, cut: bool) -> Vec<u8> {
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
    if ok || cut {
        out
    } else {
        raw
    }
}

/// The IP address a failed connection went to.
// ponytail: hyper-util's ConnectError only shows it in its Debug text, so this reads that; without
// it the message just lacks the address.
fn address_tried(e: &reqwest::Error) -> Option<std::net::SocketAddr> {
    let text = format!("{e:?}");
    let rest = text.split("ConnectError(").nth(1)?;
    rest.split(", ").nth(1)?.trim_end_matches(')').parse().ok()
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
    fn a_broken_download_is_fetched_again_and_never_passes_as_whole() {
        let answer = |length: usize, body: &str| {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
            )
        };
        for (answers, body, status) in [
            (
                vec![answer(8, "half"), answer(8, "complete")],
                "complete",
                "OK".to_string(),
            ),
            (
                vec![answer(8, "half"), answer(8, "ha")],
                "half",
                format!("OK{INCOMPLETE}"),
            ),
            (vec![answer(8, "complete")], "complete", "OK".to_string()),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            let server = thread::spawn(move || {
                for a in answers {
                    let (mut s, _) = listener.accept().unwrap();
                    let mut lines = BufReader::new(s.try_clone().unwrap()).lines();
                    while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
                    s.write_all(a.as_bytes()).unwrap();
                }
            });
            let backend = LiveBackend::new(
                reqwest::blocking::Client::new(),
                10,
                Duration::ZERO,
                Arc::new(AtomicBool::new(false)),
            );
            let r = backend.fetch(&FetchRequest::get(&url)).unwrap();
            server.join().unwrap();
            assert_eq!(String::from_utf8(r.body).unwrap(), body);
            assert_eq!(r.reason, status);
        }
    }

    #[test]
    fn a_cut_compressed_page_keeps_its_readable_part() {
        let page: String = (0..5000).map(|i| format!("<p>Toad {i}</p>")).collect();
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(page.as_bytes()).unwrap();
        let gz = enc.finish().unwrap();
        let half = gz[..gz.len() / 2].to_vec();
        let got = unpack("gzip", half, HTML_LIMIT, true);
        assert!(got.len() > 1000 && page.as_bytes().starts_with(&got));
        // Whole, but not gzip at all: the label is wrong.
        assert_eq!(
            unpack("gzip", b"<p>Toad".to_vec(), HTML_LIMIT, false),
            b"<p>Toad"
        );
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

    fn temp_store_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("st-saved-backend-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn finds_exact_and_final_url() {
        let dir = temp_store_dir("exact_and_final");
        let store = crate::htmlstore::Store::open(dir.to_str().unwrap(), 5120).unwrap();
        store
            .save(
                "https://example.com/old",
                "https://example.com/new",
                200,
                "text/html; charset=utf-8",
                b"<html><body>New</body></html>",
            )
            .unwrap();

        let backend = SavedHtmlBackend::open(&dir).unwrap();
        assert_eq!(backend.name(), "saved-html");

        for target in [
            "https://example.com/old",
            "https://example.com/old/",
            "https://example.com/new",
            "https://example.com/new/",
        ] {
            let resp = backend.fetch(&FetchRequest::get(target)).unwrap();
            assert_eq!(resp.status, 200, "{target}");
            assert_eq!(
                resp.header("content-type"),
                Some("text/html; charset=utf-8")
            );
            assert_eq!(resp.header(SOURCE_HEADER), Some("saved-html"));
            assert!(resp.header("x-shoutingtoad-fetched-at").is_some());
            assert_eq!(resp.body, b"<html><body>New</body></html>");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_is_404() {
        let dir = temp_store_dir("missing_404");
        let store = crate::htmlstore::Store::open(dir.to_str().unwrap(), 5120).unwrap();
        store
            .save(
                "https://example.com/",
                "https://example.com/",
                200,
                "text/html",
                b"<html>ok</html>",
            )
            .unwrap();

        let backend = SavedHtmlBackend::open(&dir).unwrap();
        let resp = backend
            .fetch(&FetchRequest::get("https://example.com/absent"))
            .unwrap();
        assert_eq!(resp.status, 404);
        assert_eq!(resp.reason, "Not in the saved pages");
        assert!(resp.body.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn head_has_no_body() {
        let dir = temp_store_dir("head_empty");
        let store = crate::htmlstore::Store::open(dir.to_str().unwrap(), 5120).unwrap();
        store
            .save(
                "https://example.com/page",
                "https://example.com/page",
                200,
                "text/html",
                b"<html><body>Body</body></html>",
            )
            .unwrap();

        let backend = SavedHtmlBackend::open(&dir).unwrap();
        let mut req = FetchRequest::get("https://example.com/page");
        req.head = true;
        let resp = backend.fetch(&req).unwrap();
        assert_eq!(resp.status, 200);
        assert!(resp.body.is_empty());
        assert_eq!(resp.header(SOURCE_HEADER), Some("saved-html"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn limit_cuts_body() {
        let dir = temp_store_dir("limit_cuts");
        let store = crate::htmlstore::Store::open(dir.to_str().unwrap(), 5120).unwrap();
        store
            .save(
                "https://example.com/big",
                "https://example.com/big",
                200,
                "text/html",
                b"0123456789abcdef",
            )
            .unwrap();

        let backend = SavedHtmlBackend::open(&dir).unwrap();
        let mut req = FetchRequest::get("https://example.com/big");
        req.limit = 6;
        let resp = backend.fetch(&req).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, b"012345");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
