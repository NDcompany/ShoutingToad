//! Replay backend backed by the Wayback Machine CDX and raw `id_` APIs.

use crate::archive::cdx::{sleep_backoff, Capture, CdxClient, CdxQuery, MatchType, StatusFilter};
use crate::archive::pace::{ArchivePacers, Verdict};
use crate::archive::{base_url, ArchiveError};
use crate::backend::{decompress, FetchBackend, FetchRequest, FetchResponse};
use crate::net::{ErrorClass, FetchError};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Response header naming the backend that served a response (`"saved-html"`, `"wayback"` or `"warc"`).
pub const SOURCE_HEADER: &str = "x-shoutingtoad-source";

/// Response header carrying the 14-digit Wayback Machine capture timestamp.
pub const ARCHIVE_TIMESTAMP_HEADER: &str = "x-shoutingtoad-archive-timestamp";

/// Response header carrying the raw Wayback Machine `id_` playback URL.
pub const ARCHIVE_URL_HEADER: &str = "x-shoutingtoad-archive-url";

const MAX_TRANSIENT_RETRIES: u32 = 3;

/// Raw capture response returned by [`fetch_capture`].
#[derive(Clone, Debug)]
pub struct RawCapture {
    /// HTTP status code returned by the archive server.
    pub status: u16,
    /// Response headers with `x-archive-orig-*` mapped back to plain names.
    pub headers: Vec<(String, String)>,
    /// Decompressed response body (capped at the requested byte limit).
    pub body: Vec<u8>,
}

/// Fetch one Wayback capture URL with pacing, 429 pause, 5xx/network retries
/// and redirects disabled.
///
/// `url` may be a full HTTP(S) URL or a path relative to `base`.
pub fn fetch_capture(
    client: &reqwest::blocking::Client,
    pacers: &ArchivePacers,
    stop: &AtomicBool,
    base: &str,
    url: &str,
    limit: usize,
    retries: u32,
) -> Result<RawCapture, ArchiveError> {
    let target = if url.starts_with("http://") || url.starts_with("https://") {
        url.to_string()
    } else {
        format!(
            "{}/{}",
            base.trim_end_matches('/'),
            url.trim_start_matches('/')
        )
    };
    let mut transient_attempts = 0u32;
    loop {
        let _slot = pacers.captures.acquire(stop)?;

        let resp = match client
            .get(&target)
            .header("Accept-Encoding", "gzip, deflate, br")
            .send()
        {
            Ok(r) => r,
            Err(e) => {
                drop(_slot);
                if stop.load(Ordering::Relaxed) {
                    return Err(ArchiveError::Stopped);
                }
                if transient_attempts >= retries {
                    return Err(ArchiveError::Network(e.to_string()));
                }
                sleep_backoff(transient_attempts as usize, stop)?;
                transient_attempts += 1;
                continue;
            }
        };

        let code = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());

        if code == 429 {
            drop(resp);
            drop(_slot);
            match pacers.captures.report(429, retry_after) {
                Verdict::Paused(_) | Verdict::Ok => continue,
                Verdict::GiveUp => return Err(ArchiveError::RateLimited),
            }
        }

        if (500..=599).contains(&code) {
            let _ = pacers.captures.report(code, None);
            drop(resp);
            drop(_slot);
            if transient_attempts >= retries {
                return Err(ArchiveError::Http(code));
            }
            sleep_backoff(transient_attempts as usize, stop)?;
            transient_attempts += 1;
            continue;
        }

        let _ = pacers.captures.report(code, None);
        let raw_headers: Vec<(String, String)> = resp
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_string(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();
        let encoding = resp
            .headers()
            .get("content-encoding")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();

        let mut raw = Vec::new();
        let mut limited = resp.take(limit as u64);
        let mut buf = [0u8; 16 * 1024];
        let mut read_err = None;
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(ArchiveError::Stopped);
            }
            match limited.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
                Err(e) => {
                    read_err = Some(e);
                    break;
                }
            }
        }
        drop(_slot);

        if let Some(e) = read_err {
            if transient_attempts >= retries {
                return Err(ArchiveError::Network(e.to_string()));
            }
            sleep_backoff(transient_attempts as usize, stop)?;
            transient_attempts += 1;
            continue;
        }

        let body = decompress(&encoding, raw, limit);
        let headers = map_archive_headers(&raw_headers);
        return Ok(RawCapture {
            status: code,
            headers,
            body,
        });
    }
}

/// [`FetchBackend`] that replays URLs from the Wayback Machine nearest a target date.
///
/// Each URL is looked up once in the CDX index (`matchType=exact`, `sort=closest`,
/// no status filter) and cached in memory. Raw captures are fetched via
/// `<base>/web/<ts>id_/<original>` without following redirects, paced by the
/// shared [`ArchivePacers`].
pub struct WaybackBackend {
    client: reqwest::blocking::Client,
    pacers: Arc<ArchivePacers>,
    stop: Arc<AtomicBool>,
    at: String,
    base: String,
    cdx: CdxClient,
    cache: Mutex<HashMap<String, Option<Capture>>>,
}

impl WaybackBackend {
    /// Create a Wayback replay backend targeting captures nearest `at`.
    ///
    /// `at` is a 1 to 14 digit timestamp; a 4-digit year (such as `"2019"`) is
    /// expanded to July 1st of that year (`20190701000000`), and any other
    /// length is zero-padded on the right to 14 digits.
    pub fn new(
        client: reqwest::blocking::Client,
        pacers: Arc<ArchivePacers>,
        stop: Arc<AtomicBool>,
        at: &str,
    ) -> Self {
        let base = base_url();
        let cdx = CdxClient::new(client.clone(), pacers.cdx.clone(), stop.clone()).with_base(&base);
        Self {
            client,
            pacers,
            stop,
            at: normalize_at(at),
            base,
            cdx,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Override the archive base URL (for tests).
    pub fn with_base(mut self, base: &str) -> Self {
        let clean = base.trim().trim_end_matches('/').to_string();
        self.cdx = self.cdx.with_base(&clean);
        self.base = clean;
        self
    }

    fn lookup_capture(&self, url: &str) -> Result<Option<Capture>, FetchError> {
        if let Some(cached) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(url)
            .cloned()
        {
            return Ok(cached);
        }

        let mut q = CdxQuery::new(url);
        q.match_type = MatchType::Exact;
        q.statuses = StatusFilter::All;
        q.closest = Some(self.at.clone());
        q.sort = Some("closest".to_string());
        q.page_size = 1;
        q.max_rows = Some(1);

        let rows = self.cdx.captures(&q).map_err(archive_err_to_fetch)?;
        let cap = rows.into_iter().next();
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(url.to_string(), cap.clone());
        Ok(cap)
    }
}

impl FetchBackend for WaybackBackend {
    fn name(&self) -> &'static str {
        "wayback"
    }

    fn fetch(&self, req: &FetchRequest) -> Result<FetchResponse, FetchError> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(stopped_err());
        }
        let t0 = Instant::now();
        let Some(cap) = self.lookup_capture(req.url)? else {
            return Ok(FetchResponse {
                status: 404,
                reason: "Not archived".to_string(),
                headers: vec![(SOURCE_HEADER.to_string(), "wayback".to_string())],
                elapsed_ms: t0.elapsed().as_millis() as u64,
                ..Default::default()
            });
        };

        let archive_url = format!("{}/web/{}id_/{}", self.base, cap.timestamp, cap.original);
        if req.head {
            let status = cap.status.unwrap_or(200);
            let reason = reqwest::StatusCode::from_u16(status)
                .ok()
                .and_then(|s| s.canonical_reason())
                .unwrap_or("")
                .to_string();
            let mut headers = Vec::new();
            if !cap.mimetype.is_empty() && cap.mimetype != "-" {
                headers.push(("content-type".to_string(), cap.mimetype));
            }
            headers.push((SOURCE_HEADER.to_string(), "wayback".to_string()));
            headers.push((ARCHIVE_TIMESTAMP_HEADER.to_string(), cap.timestamp));
            headers.push((ARCHIVE_URL_HEADER.to_string(), archive_url));
            return Ok(FetchResponse {
                status,
                reason,
                headers,
                elapsed_ms: t0.elapsed().as_millis() as u64,
                ..Default::default()
            });
        }

        let raw = fetch_capture(
            &self.client,
            &self.pacers,
            &self.stop,
            &self.base,
            &archive_url,
            req.limit,
            MAX_TRANSIENT_RETRIES,
        )
        .map_err(archive_err_to_fetch)?;
        let mut headers = raw.headers;
        headers.retain(|(k, _)| {
            !k.eq_ignore_ascii_case(SOURCE_HEADER)
                && !k.eq_ignore_ascii_case(ARCHIVE_TIMESTAMP_HEADER)
                && !k.eq_ignore_ascii_case(ARCHIVE_URL_HEADER)
        });
        headers.push((SOURCE_HEADER.to_string(), "wayback".to_string()));
        headers.push((ARCHIVE_TIMESTAMP_HEADER.to_string(), cap.timestamp));
        headers.push((ARCHIVE_URL_HEADER.to_string(), archive_url));
        let reason = reqwest::StatusCode::from_u16(raw.status)
            .ok()
            .and_then(|s| s.canonical_reason())
            .unwrap_or("")
            .to_string();
        let transfer = raw.body.len();
        Ok(FetchResponse {
            status: raw.status,
            reason,
            headers,
            version: String::new(),
            elapsed_ms: t0.elapsed().as_millis() as u64,
            body: raw.body,
            transfer,
            encoding: String::new(),
        })
    }
}

fn normalize_at(at: &str) -> String {
    let mut digits: String = at
        .trim()
        .chars()
        .filter(|c| c.is_ascii_digit())
        .take(14)
        .collect();
    if digits.len() == 4 {
        digits.push_str("0701000000");
        return digits;
    }
    while digits.len() < 14 {
        digits.push('0');
    }
    digits
}

fn stopped_err() -> FetchError {
    FetchError {
        msg: "Stopped".to_string(),
        class: ErrorClass::Other,
    }
}

fn rate_limit_err() -> FetchError {
    FetchError {
        msg: "Archive rate limit: stopped after 3 consecutive 429s".to_string(),
        class: ErrorClass::RateLimited,
    }
}

fn archive_err_to_fetch(err: ArchiveError) -> FetchError {
    match err {
        ArchiveError::RateLimited => rate_limit_err(),
        ArchiveError::Stopped => stopped_err(),
        ArchiveError::Http(code) => FetchError {
            msg: format!("archive server returned HTTP {code}"),
            class: ErrorClass::Http,
        },
        ArchiveError::Network(msg) => FetchError {
            msg,
            class: ErrorClass::Other,
        },
        ArchiveError::Parse(msg) => FetchError {
            msg,
            class: ErrorClass::Other,
        },
    }
}

fn map_archive_headers(raw: &[(String, String)]) -> Vec<(String, String)> {
    let mut mapped = Vec::new();
    let mut overridden = HashSet::new();
    for (k, v) in raw {
        let lower = k.to_ascii_lowercase();
        if let Some(orig) = lower.strip_prefix("x-archive-orig-") {
            if !orig.is_empty() {
                overridden.insert(orig.to_string());
                mapped.push((orig.to_string(), v.clone()));
            }
        }
    }
    for (k, v) in raw {
        let lower = k.to_ascii_lowercase();
        if lower.starts_with("x-archive-") {
            if lower == "x-archive-src" {
                mapped.push((lower, v.clone()));
            }
            continue;
        }
        if overridden.contains(&lower) {
            continue;
        }
        mapped.push((k.clone(), v.clone()));
    }
    mapped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::archive_client;
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    struct MockReply {
        status: u16,
        headers: Vec<(&'static str, &'static str)>,
        body: &'static str,
    }

    impl MockReply {
        fn json(body: &'static str) -> Self {
            Self {
                status: 200,
                headers: vec![("Content-Type", "application/json")],
                body,
            }
        }
    }

    fn start_mock(
        replies: Vec<MockReply>,
    ) -> (String, Arc<Mutex<Vec<String>>>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let req_log = requests.clone();
        let handle = thread::spawn(move || {
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf);
                let first_line = head.lines().next().unwrap_or("").to_string();
                req_log.lock().unwrap().push(first_line);

                let mut resp = format!("HTTP/1.1 {} Mock\r\n", reply.status);
                for (k, v) in &reply.headers {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                resp.push_str(&format!(
                    "Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.body.len(),
                    reply.body
                ));
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://127.0.0.1:{port}"), requests, handle)
    }

    fn fast_pacers() -> Arc<ArchivePacers> {
        let mut p = ArchivePacers::with_rates(40, 240);
        p.cdx = Arc::new(
            crate::archive::pace::Pacer::new("cdx", 6000, 6000)
                .with_pause_floor(Duration::from_millis(10)),
        );
        p.captures = Arc::new(
            crate::archive::pace::Pacer::new("captures", 6000, 6000)
                .with_pause_floor(Duration::from_millis(10)),
        );
        Arc::new(p)
    }

    #[test]
    fn nearest_capture_then_raw_fetch() {
        let cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/","20190101000000","https://example.com/","text/html","200","D1","12"]
        ]"#;
        let (base, reqs, handle) = start_mock(vec![
            MockReply::json(cdx),
            MockReply {
                status: 200,
                headers: vec![
                    ("Content-Type", "application/octet-stream"),
                    ("X-Archive-Orig-Content-Type", "text/html; charset=utf-8"),
                    ("X-Archive-Orig-X-Custom", "kept"),
                    ("X-Archive-Src", "liveweb"),
                    ("X-Archive-Guessed-Content-Type", "drop-me"),
                ],
                body: "<html>ok</html>",
            },
        ]);
        let stop = Arc::new(AtomicBool::new(false));
        let backend = WaybackBackend::new(
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            stop,
            "20190101000000",
        )
        .with_base(&base);

        let resp = backend
            .fetch(&FetchRequest::get("https://example.com/"))
            .unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, b"<html>ok</html>");
        assert_eq!(
            resp.header("content-type"),
            Some("text/html; charset=utf-8")
        );
        assert_eq!(resp.header("x-custom"), Some("kept"));
        assert_eq!(resp.header("x-archive-src"), Some("liveweb"));
        assert_eq!(resp.header("x-archive-guessed-content-type"), None);
        assert_eq!(resp.header(SOURCE_HEADER), Some("wayback"));
        assert_eq!(
            resp.header(ARCHIVE_TIMESTAMP_HEADER),
            Some("20190101000000")
        );
        assert_eq!(
            resp.header(ARCHIVE_URL_HEADER),
            Some(format!("{base}/web/20190101000000id_/https://example.com/").as_str())
        );

        let log = reqs.lock().unwrap();
        assert_eq!(log.len(), 2);
        assert!(
            log[1].contains("/web/20190101000000id_/https://example.com/"),
            "{}",
            log[1]
        );
        handle.join().unwrap();
    }

    #[test]
    fn no_capture_is_404_not_archived() {
        let (base, reqs, handle) = start_mock(vec![MockReply::json("[]")]);
        let stop = Arc::new(AtomicBool::new(false));
        let backend = WaybackBackend::new(
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            stop,
            "2019",
        )
        .with_base(&base);

        let resp = backend
            .fetch(&FetchRequest::get("https://example.com/missing"))
            .unwrap();
        assert_eq!(resp.status, 404);
        assert_eq!(resp.reason, "Not archived");
        assert!(resp.body.is_empty());
        assert_eq!(resp.header(SOURCE_HEADER), Some("wayback"));
        assert_eq!(reqs.lock().unwrap().len(), 1);
        handle.join().unwrap();
    }

    #[test]
    fn captured_301_is_not_followed() {
        let cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/old","20190501000000","https://example.com/old","text/html","301","D1","0"]
        ]"#;
        let (base, reqs, handle) = start_mock(vec![
            MockReply::json(cdx),
            MockReply {
                status: 301,
                headers: vec![("X-Archive-Orig-Location", "https://example.com/new")],
                body: "",
            },
        ]);
        let stop = Arc::new(AtomicBool::new(false));
        let backend = WaybackBackend::new(
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            stop,
            "2019",
        )
        .with_base(&base);

        let resp = backend
            .fetch(&FetchRequest::get("https://example.com/old"))
            .unwrap();
        assert_eq!(resp.status, 301);
        assert_eq!(resp.header("location"), Some("https://example.com/new"));
        assert_eq!(reqs.lock().unwrap().len(), 2);
        handle.join().unwrap();
    }

    #[test]
    fn head_uses_cdx_only() {
        let cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/doc","20190501000000","https://example.com/doc","application/pdf","200","D1","512"]
        ]"#;
        let (base, reqs, handle) = start_mock(vec![MockReply::json(cdx)]);
        let stop = Arc::new(AtomicBool::new(false));
        let backend = WaybackBackend::new(
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            stop,
            "2019",
        )
        .with_base(&base);

        let mut req = FetchRequest::get("https://example.com/doc");
        req.head = true;
        let resp = backend.fetch(&req).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.header("content-type"), Some("application/pdf"));
        assert!(resp.body.is_empty());
        assert_eq!(reqs.lock().unwrap().len(), 1);
        handle.join().unwrap();
    }

    #[test]
    fn year_means_july_first() {
        let (base, reqs, handle) = start_mock(vec![MockReply::json("[]")]);
        let stop = Arc::new(AtomicBool::new(false));
        let backend = WaybackBackend::new(
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            stop,
            "2019",
        )
        .with_base(&base);

        let resp = backend
            .fetch(&FetchRequest::get("https://example.com/"))
            .unwrap();
        assert_eq!(resp.status, 404);
        let log = reqs.lock().unwrap();
        assert_eq!(log.len(), 1);
        assert!(log[0].contains("closest=20190701000000"), "{}", log[0]);
        assert!(log[0].contains("sort=closest"), "{}", log[0]);
        assert!(!log[0].contains("filter="), "{}", log[0]);
        handle.join().unwrap();
    }

    #[test]
    fn give_up_429_is_rate_limited_error() {
        let cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/","20190101000000","https://example.com/","text/html","200","D1","10"]
        ]"#;
        let (base, _, handle) = start_mock(vec![
            MockReply::json(cdx),
            MockReply {
                status: 429,
                headers: vec![],
                body: "1",
            },
            MockReply {
                status: 429,
                headers: vec![],
                body: "2",
            },
            MockReply {
                status: 429,
                headers: vec![],
                body: "3",
            },
        ]);
        let stop = Arc::new(AtomicBool::new(false));
        let backend = WaybackBackend::new(
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            stop,
            "2019",
        )
        .with_base(&base);

        let err = backend
            .fetch(&FetchRequest::get("https://example.com/"))
            .unwrap_err();
        assert_eq!(err.class, ErrorClass::RateLimited);
        assert!(err.msg.starts_with("Archive rate limit"), "{}", err.msg);
        handle.join().unwrap();
    }
}
