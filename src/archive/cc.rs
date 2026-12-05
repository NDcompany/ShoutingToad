//! Common Crawl index lookup, byte-range WARC fetch, and [`CommonCrawlBackend`].

use crate::archive::cdx::sleep_backoff;
use crate::archive::wayback::{ARCHIVE_TIMESTAMP_HEADER, ARCHIVE_URL_HEADER, SOURCE_HEADER};
use crate::archive::{archive_client, ArchiveError};
use crate::backend::{decompress, FetchBackend, FetchRequest, FetchResponse};
use crate::net::{ErrorClass, FetchError};
use crate::warc::{self, warc_timestamp, Record};
use flate2::read::GzDecoder;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Default base URL for Common Crawl index requests.
pub const DEFAULT_INDEX_BASE: &str = "https://index.commoncrawl.org";

/// Default base URL for Common Crawl WARC data requests.
pub const DEFAULT_DATA_BASE: &str = "https://data.commoncrawl.org";

const DEFAULT_MIN_GAP: Duration = Duration::from_secs(1);
const DEFAULT_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(120),
];
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(200);
const DEFAULT_TIMEOUT_SECS: u64 = 30;
const LOOKUP_LIMIT: usize = 50;
const MAX_INDEX_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_WARC_RECORD_BYTES: usize = 100 * 1024 * 1024;
const MAX_TRANSIENT_RETRIES: usize = 3;

/// Validate that `crawl_id` matches `^CC-MAIN-\d{4}-\d{2}$` (for example `CC-MAIN-2023-50`).
pub fn validate_crawl_id(crawl_id: &str) -> Result<(), String> {
    let ok = crawl_id
        .strip_prefix("CC-MAIN-")
        .map(str::as_bytes)
        .is_some_and(|b| {
            b.len() == 7
                && b[..4].iter().all(u8::is_ascii_digit)
                && b[4] == b'-'
                && b[5..7].iter().all(u8::is_ascii_digit)
        });
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid Common Crawl id '{crawl_id}': must match ^CC-MAIN-\\d{{4}}-\\d{{2}}$ (for example CC-MAIN-2023-50)"
        ))
    }
}

fn env_url(var: &str, default: &str) -> String {
    std::env::var(var)
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn env_pause_ms() -> Option<u64> {
    std::env::var("SHOUTINGTOAD_CC_PAUSE_MS")
        .ok()
        .or_else(|| std::env::var("SHOUTINGTOAD_ARCHIVE_PAUSE_MS").ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

/// One capture entry returned by a Common Crawl index lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CcCapture {
    /// Captured URL reported by the index.
    pub url: String,
    /// 14-digit UTC capture timestamp (`YYYYMMDDhhmmss`).
    pub timestamp: String,
    /// HTTP status code recorded for the capture.
    pub status: u16,
    /// Relative WARC file path under the Common Crawl data bucket.
    pub filename: String,
    /// Byte offset of the gzipped WARC member within `filename`.
    pub offset: u64,
    /// Byte length of the gzipped WARC member within `filename`.
    pub length: u64,
    /// Content digest reported by the index.
    pub digest: String,
    /// MIME type reported by the index.
    pub mime: String,
}

struct PacerState {
    in_flight: bool,
    next_allowed: Option<Instant>,
    paused_until: Option<Instant>,
    consecutive_rate_limits: u32,
}

struct CcPacer {
    min_gap: Duration,
    retry_delays: [Duration; 3],
    state: Mutex<PacerState>,
    cv: Condvar,
}

struct CcSlot<'a> {
    pacer: &'a CcPacer,
}

impl Drop for CcSlot<'_> {
    fn drop(&mut self) {
        let mut state = self.pacer.state.lock().unwrap_or_else(|e| e.into_inner());
        state.in_flight = false;
        state.next_allowed = Some(Instant::now() + self.pacer.min_gap);
        self.pacer.cv.notify_all();
    }
}

impl CcPacer {
    fn new(min_gap: Duration, retry_delays: [Duration; 3]) -> Self {
        Self {
            min_gap,
            retry_delays,
            state: Mutex::new(PacerState {
                in_flight: false,
                next_allowed: None,
                paused_until: None,
                consecutive_rate_limits: 0,
            }),
            cv: Condvar::new(),
        }
    }

    fn acquire(&self, stop: &AtomicBool) -> Result<CcSlot<'_>, ArchiveError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(ArchiveError::Stopped);
            }
            if state.in_flight {
                let (guard, _) = self
                    .cv
                    .wait_timeout(state, STOP_POLL_INTERVAL)
                    .unwrap_or_else(|e| e.into_inner());
                state = guard;
                continue;
            }
            let now = Instant::now();
            let mut wait_until: Option<Instant> = None;
            if let Some(p) = state.paused_until {
                if p > now {
                    wait_until = Some(p);
                } else {
                    state.paused_until = None;
                }
            }
            if let Some(n) = state.next_allowed {
                if n > now {
                    wait_until = Some(wait_until.map_or(n, |w| w.max(n)));
                }
            }
            if let Some(until) = wait_until {
                let slice = until.saturating_duration_since(now).min(STOP_POLL_INTERVAL);
                let (guard, _) = self
                    .cv
                    .wait_timeout(state, slice)
                    .unwrap_or_else(|e| e.into_inner());
                state = guard;
                continue;
            }
            state.in_flight = true;
            return Ok(CcSlot { pacer: self });
        }
    }

    fn report_rate_limit(&self, retry_after: Option<u64>) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.consecutive_rate_limits += 1;
        let idx = (state.consecutive_rate_limits - 1) as usize;
        if idx >= self.retry_delays.len() {
            return false;
        }
        let base_delay = self.retry_delays[idx];
        let pause = retry_after
            .map(Duration::from_secs)
            .map_or(base_delay, |ra| base_delay.max(ra));
        let until = Instant::now() + pause;
        state.paused_until = Some(state.paused_until.map_or(until, |p| p.max(until)));
        self.cv.notify_all();
        true
    }

    fn report_ok(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.consecutive_rate_limits = 0;
    }
}

/// Client for Common Crawl index lookups and byte-range WARC record fetches.
///
/// Serializes all index and data requests behind a single pacer (`min_gap`
/// default 1 s) and pauses all callers on HTTP 503, HTTP 429, or `SlowDown`
/// responses (30 s, 60 s, 120 s, then gives up as [`ArchiveError::RateLimited`]).
pub struct CcClient {
    crawl_id: String,
    index_base: String,
    data_base: String,
    client: reqwest::blocking::Client,
    pacer: CcPacer,
    stop: Arc<AtomicBool>,
}

impl CcClient {
    /// Create a Common Crawl client for `crawl_id` (matching `^CC-MAIN-\d{4}-\d{2}$`)
    /// sending `ua` as its `User-Agent` header.
    ///
    /// Reads `SHOUTINGTOAD_CC_INDEX_BASE`, `SHOUTINGTOAD_CC_DATA_BASE`, and
    /// `SHOUTINGTOAD_CC_PAUSE_MS` / `SHOUTINGTOAD_ARCHIVE_PAUSE_MS` when set (for tests only).
    pub fn new(crawl_id: &str, ua: &str) -> Result<CcClient, String> {
        validate_crawl_id(crawl_id)?;
        let (min_gap, retry_delays) = match env_pause_ms() {
            Some(ms) => (
                Duration::from_millis(ms),
                [
                    Duration::from_millis(ms.saturating_mul(3)),
                    Duration::from_millis(ms.saturating_mul(6)),
                    Duration::from_millis(ms.saturating_mul(12)),
                ],
            ),
            None => (DEFAULT_MIN_GAP, DEFAULT_RETRY_DELAYS),
        };
        Ok(CcClient {
            crawl_id: crawl_id.to_string(),
            index_base: env_url("SHOUTINGTOAD_CC_INDEX_BASE", DEFAULT_INDEX_BASE),
            data_base: env_url("SHOUTINGTOAD_CC_DATA_BASE", DEFAULT_DATA_BASE),
            client: archive_client(ua, DEFAULT_TIMEOUT_SECS),
            pacer: CcPacer::new(min_gap, retry_delays),
            stop: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Override the Common Crawl index base URL (for tests).
    pub fn with_index_base(mut self, base: &str) -> Self {
        self.index_base = base.trim().trim_end_matches('/').to_string();
        self
    }

    /// Override the Common Crawl data base URL (for tests).
    pub fn with_data_base(mut self, base: &str) -> Self {
        self.data_base = base.trim().trim_end_matches('/').to_string();
        self
    }

    /// Attach a shared stop flag checked while waiting on pacing or retries.
    pub fn with_stop(mut self, stop: Arc<AtomicBool>) -> Self {
        self.stop = stop;
        self
    }

    /// Override the minimum gap between consecutive requests (for tests).
    pub fn with_min_gap(mut self, gap: Duration) -> Self {
        self.pacer.min_gap = gap;
        self
    }

    /// Override the 503/429/`SlowDown` retry delays (for tests).
    pub fn with_retry_delays(mut self, delays: [Duration; 3]) -> Self {
        self.pacer.retry_delays = delays;
        self
    }

    /// Full Common Crawl data URL for a capture's `filename`.
    pub fn data_url(&self, filename: &str) -> String {
        format!(
            "{}/{}",
            self.data_base.trim_end_matches('/'),
            filename.trim_start_matches('/')
        )
    }

    /// Look up `url` in the Common Crawl index.
    ///
    /// Picks the newest HTTP 200 capture (`text/html` preferred over other MIME
    /// types), or the newest capture of any status when no 200 exists. Returns
    /// `Ok(None)` on HTTP 404 or an empty index response.
    pub fn lookup(&self, url: &str) -> Result<Option<CcCapture>, ArchiveError> {
        let target = build_index_url(&self.index_base, &self.crawl_id, url)?;
        let reply = self.send_with_pacing(&target, None, MAX_INDEX_BODY_BYTES)?;
        if reply.status == 404 {
            return Ok(None);
        }
        if reply.status != 200 {
            return Err(ArchiveError::Http(reply.status));
        }
        let captures = parse_index_lines(&reply.body)?;
        Ok(pick_best_capture(captures))
    }

    /// Fetch the single gzipped WARC member for `c` using `Range: bytes=O-E`,
    /// gunzip it, and parse the contained HTTP response record.
    pub fn fetch_record(&self, c: &CcCapture) -> Result<Record, ArchiveError> {
        if c.length == 0 {
            return Err(ArchiveError::Parse(
                "Common Crawl capture has zero length".to_string(),
            ));
        }
        let end = c
            .offset
            .checked_add(c.length - 1)
            .ok_or_else(|| ArchiveError::Parse("Common Crawl byte range overflow".to_string()))?;
        let range = format!("bytes={}-{}", c.offset, end);
        let target = self.data_url(&c.filename);
        let reply = self.send_with_pacing(&target, Some(&range), MAX_WARC_RECORD_BYTES)?;
        if reply.status != 200 && reply.status != 206 {
            return Err(ArchiveError::Http(reply.status));
        }
        let mut warc_bytes = Vec::new();
        let mut gz = GzDecoder::new(&reply.body[..]).take(MAX_WARC_RECORD_BYTES as u64 + 1);
        gz.read_to_end(&mut warc_bytes).map_err(|e| {
            ArchiveError::Parse(format!("could not gunzip Common Crawl record: {e}"))
        })?;
        if warc_bytes.len() > MAX_WARC_RECORD_BYTES {
            return Err(ArchiveError::Parse(
                "Common Crawl WARC record exceeds 100 MiB limit".to_string(),
            ));
        }
        warc::parse_record(&warc_bytes).map_err(ArchiveError::Parse)
    }

    fn send_with_pacing(
        &self,
        url: &str,
        range: Option<&str>,
        max_bytes: usize,
    ) -> Result<HttpReply, ArchiveError> {
        let mut transient_attempts = 0usize;
        loop {
            let reply = {
                let _slot = self.pacer.acquire(&self.stop)?;
                self.send_once(url, range, max_bytes)
            };

            match reply {
                Ok(r) if is_rate_limited_reply(&r, range.is_some()) => {
                    if self.pacer.report_rate_limit(r.retry_after) {
                        continue;
                    }
                    return Err(ArchiveError::RateLimited);
                }
                Ok(r) if (500..=599).contains(&r.status) => {
                    self.pacer.report_ok();
                    if transient_attempts >= MAX_TRANSIENT_RETRIES {
                        return Err(ArchiveError::Http(r.status));
                    }
                    sleep_backoff(transient_attempts, &self.stop)?;
                    transient_attempts += 1;
                }
                Ok(r) => {
                    self.pacer.report_ok();
                    return Ok(r);
                }
                Err(ArchiveError::Stopped) => return Err(ArchiveError::Stopped),
                Err(err @ ArchiveError::Network(_)) => {
                    if transient_attempts >= MAX_TRANSIENT_RETRIES {
                        return Err(err);
                    }
                    sleep_backoff(transient_attempts, &self.stop)?;
                    transient_attempts += 1;
                }
                Err(other) => return Err(other),
            }
        }
    }

    fn send_once(
        &self,
        url: &str,
        range: Option<&str>,
        max_bytes: usize,
    ) -> Result<HttpReply, ArchiveError> {
        let mut req = self.client.get(url);
        if let Some(r) = range {
            req = req.header("Range", r).header("Accept-Encoding", "identity");
        } else {
            req = req.header("Accept-Encoding", "gzip, deflate, br");
        }
        let mut resp = req
            .send()
            .map_err(|e| ArchiveError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let encoding = resp
            .headers()
            .get("content-encoding")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();

        let mut raw = Vec::new();
        let mut limited = (&mut resp).take(max_bytes as u64);
        let mut buf = [0u8; 16 * 1024];
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Err(ArchiveError::Stopped);
            }
            match limited.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
                Err(e) => return Err(ArchiveError::Network(e.to_string())),
            }
        }
        let body = if range.is_some() || encoding.is_empty() {
            raw
        } else {
            decompress(&encoding, raw, max_bytes)
        };
        Ok(HttpReply {
            status,
            retry_after,
            body,
        })
    }
}

struct HttpReply {
    status: u16,
    retry_after: Option<u64>,
    body: Vec<u8>,
}

fn is_rate_limited_reply(r: &HttpReply, is_data: bool) -> bool {
    if r.status == 503 || r.status == 429 {
        return true;
    }
    let check_body = if is_data {
        !r.body.starts_with(&[0x1f, 0x8b])
    } else {
        r.status != 200 || r.body.trim_ascii_start().starts_with(b"<")
    };
    check_body && contains_slowdown(&r.body)
}

fn contains_slowdown(body: &[u8]) -> bool {
    const NEEDLE: &[u8] = b"SlowDown";
    body.windows(NEEDLE.len()).any(|w| w == NEEDLE)
}

fn build_index_url(base: &str, crawl_id: &str, target: &str) -> Result<String, ArchiveError> {
    let endpoint = format!("{}/{}-index", base.trim_end_matches('/'), crawl_id);
    let mut url = url::Url::parse(&endpoint).map_err(|e| {
        ArchiveError::Network(format!("invalid Common Crawl index base URL '{base}': {e}"))
    })?;
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("url", target);
        qp.append_pair("output", "json");
        qp.append_pair("limit", &LOOKUP_LIMIT.to_string());
    }
    Ok(url.into())
}

fn parse_index_lines(body: &[u8]) -> Result<Vec<CcCapture>, ArchiveError> {
    let text = std::str::from_utf8(body)
        .map_err(|e| ArchiveError::Parse(format!("Common Crawl index is not UTF-8: {e}")))?;
    let mut captures = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let val: Value = serde_json::from_str(line)
            .map_err(|e| ArchiveError::Parse(format!("invalid Common Crawl index JSON: {e}")))?;
        let obj = val.as_object().ok_or_else(|| {
            ArchiveError::Parse("expected JSON object in Common Crawl index".to_string())
        })?;
        if !obj.contains_key("filename") {
            if let Some(msg) = obj.get("message").and_then(Value::as_str) {
                if msg.to_ascii_lowercase().contains("no captures") {
                    continue;
                }
                return Err(ArchiveError::Parse(msg.to_string()));
            }
            if let Some(err) = obj.get("error").and_then(Value::as_str) {
                return Err(ArchiveError::Parse(err.to_string()));
            }
            return Err(ArchiveError::Parse(
                "missing filename in Common Crawl index row".to_string(),
            ));
        }
        let filename = obj
            .get("filename")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ArchiveError::Parse("missing filename in Common Crawl index row".to_string())
            })?
            .to_string();
        let offset = json_u64(obj.get("offset"))?.ok_or_else(|| {
            ArchiveError::Parse("missing offset in Common Crawl index row".to_string())
        })?;
        let length = json_u64(obj.get("length"))?.ok_or_else(|| {
            ArchiveError::Parse("missing length in Common Crawl index row".to_string())
        })?;
        let url = obj
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let timestamp = obj
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let status = json_u16(obj.get("status"))?;
        let digest = obj
            .get("digest")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let mime = obj
            .get("mime")
            .or_else(|| obj.get("mime-detected"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        captures.push(CcCapture {
            url,
            timestamp,
            status,
            filename,
            offset,
            length,
            digest,
            mime,
        });
    }
    Ok(captures)
}

fn json_u16(val: Option<&Value>) -> Result<u16, ArchiveError> {
    match val {
        None | Some(Value::Null) => Ok(0),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|x| u16::try_from(x).ok())
            .ok_or_else(|| {
                ArchiveError::Parse("invalid numeric status in Common Crawl index".into())
            }),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() || t == "-" {
                Ok(0)
            } else {
                t.parse::<u16>().map_err(|_| {
                    ArchiveError::Parse(format!("invalid status '{s}' in Common Crawl index"))
                })
            }
        }
        _ => Err(ArchiveError::Parse(
            "invalid status field in Common Crawl index".to_string(),
        )),
    }
}

fn json_u64(val: Option<&Value>) -> Result<Option<u64>, ArchiveError> {
    match val {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_u64().map(Some).ok_or_else(|| {
            ArchiveError::Parse("invalid numeric field in Common Crawl index".into())
        }),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                Ok(None)
            } else {
                t.parse::<u64>().map(Some).map_err(|_| {
                    ArchiveError::Parse(format!("invalid integer '{s}' in Common Crawl index"))
                })
            }
        }
        _ => Err(ArchiveError::Parse(
            "invalid integer field in Common Crawl index".to_string(),
        )),
    }
}

fn pick_best_capture(captures: Vec<CcCapture>) -> Option<CcCapture> {
    captures.into_iter().max_by(|a, b| {
        capture_rank(a)
            .cmp(&capture_rank(b))
            .then_with(|| a.timestamp.cmp(&b.timestamp))
    })
}

fn capture_rank(c: &CcCapture) -> u8 {
    if c.status == 200 {
        let mime_base = c.mime.split(';').next().unwrap_or("").trim();
        if mime_base.eq_ignore_ascii_case("text/html") {
            2
        } else {
            1
        }
    } else {
        0
    }
}

/// [`FetchBackend`] that replays URLs from a Common Crawl index and WARC archive.
pub struct CommonCrawlBackend {
    client: CcClient,
    cache: Mutex<HashMap<String, Option<CcCapture>>>,
}

impl CommonCrawlBackend {
    /// Wrap a configured [`CcClient`] as a [`FetchBackend`].
    pub fn new(client: CcClient) -> Self {
        Self {
            client,
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn lookup_capture(&self, url: &str) -> Result<Option<CcCapture>, FetchError> {
        if let Some(cached) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(url)
            .cloned()
        {
            return Ok(cached);
        }
        let cap = self.client.lookup(url).map_err(archive_err_to_fetch)?;
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(url.to_string(), cap.clone());
        Ok(cap)
    }
}

impl FetchBackend for CommonCrawlBackend {
    fn name(&self) -> &'static str {
        "commoncrawl"
    }

    fn fetch(&self, req: &FetchRequest) -> Result<FetchResponse, FetchError> {
        if self.client.stop.load(Ordering::Relaxed) {
            return Err(stopped_err());
        }
        let t0 = Instant::now();
        let Some(cap) = self.lookup_capture(req.url)? else {
            return Ok(FetchResponse {
                status: 404,
                reason: "Not in the saved pages".to_string(),
                headers: vec![(SOURCE_HEADER.to_string(), "commoncrawl".to_string())],
                elapsed_ms: t0.elapsed().as_millis() as u64,
                ..Default::default()
            });
        };

        let archive_url = self.client.data_url(&cap.filename);
        if req.head {
            let status = if cap.status == 0 { 200 } else { cap.status };
            let reason = reqwest::StatusCode::from_u16(status)
                .ok()
                .and_then(|s| s.canonical_reason())
                .unwrap_or("")
                .to_string();
            let mut headers = Vec::new();
            if !cap.mime.is_empty() && cap.mime != "-" {
                headers.push(("content-type".to_string(), cap.mime));
            }
            headers.push((SOURCE_HEADER.to_string(), "commoncrawl".to_string()));
            if !cap.timestamp.is_empty() {
                headers.push((ARCHIVE_TIMESTAMP_HEADER.to_string(), cap.timestamp));
            }
            headers.push((ARCHIVE_URL_HEADER.to_string(), archive_url));
            return Ok(FetchResponse {
                status,
                reason,
                headers,
                elapsed_ms: t0.elapsed().as_millis() as u64,
                ..Default::default()
            });
        }

        let rec = self
            .client
            .fetch_record(&cap)
            .map_err(archive_err_to_fetch)?;
        let encoding = rec
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
            .map(|(_, v)| v.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let transfer = rec.body.len();
        let mut body = decompress(&encoding, rec.body, req.limit);
        if body.len() > req.limit {
            body.truncate(req.limit);
        }

        let mut headers = rec.headers;
        headers.retain(|(k, _)| {
            !k.eq_ignore_ascii_case(SOURCE_HEADER)
                && !k.eq_ignore_ascii_case(ARCHIVE_TIMESTAMP_HEADER)
                && !k.eq_ignore_ascii_case(ARCHIVE_URL_HEADER)
        });
        headers.push((SOURCE_HEADER.to_string(), "commoncrawl".to_string()));
        let ts = if !cap.timestamp.is_empty() {
            Some(cap.timestamp)
        } else {
            warc_timestamp(&rec.date)
        };
        if let Some(ts) = ts {
            headers.push((ARCHIVE_TIMESTAMP_HEADER.to_string(), ts));
        }
        headers.push((ARCHIVE_URL_HEADER.to_string(), archive_url));

        let reason = reqwest::StatusCode::from_u16(rec.status)
            .ok()
            .and_then(|s| s.canonical_reason())
            .unwrap_or("")
            .to_string();

        Ok(FetchResponse {
            status: rec.status,
            reason,
            headers,
            version: String::new(),
            elapsed_ms: t0.elapsed().as_millis() as u64,
            body,
            transfer,
            encoding,
        })
    }
}

fn stopped_err() -> FetchError {
    FetchError {
        msg: "Stopped".to_string(),
        class: ErrorClass::Other,
    }
}

fn archive_err_to_fetch(err: ArchiveError) -> FetchError {
    match err {
        ArchiveError::RateLimited => FetchError {
            msg: "Common Crawl rate limit: stopped after 3 retries".to_string(),
            class: ErrorClass::RateLimited,
        },
        ArchiveError::Stopped => stopped_err(),
        ArchiveError::Http(code) => FetchError {
            msg: format!("Common Crawl server returned HTTP {code}"),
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

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;
    use std::thread;

    struct MockReply {
        status: u16,
        headers: Vec<(&'static str, &'static str)>,
        body: Vec<u8>,
    }

    impl MockReply {
        fn text(status: u16, body: impl AsRef<[u8]>) -> Self {
            Self {
                status,
                headers: vec![("Content-Type", "text/plain")],
                body: body.as_ref().to_vec(),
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
                req_log
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf).into_owned());

                let mut resp = format!("HTTP/1.1 {} Mock\r\n", reply.status).into_bytes();
                for (k, v) in &reply.headers {
                    resp.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
                }
                resp.extend_from_slice(
                    format!(
                        "Content-Length: {}\r\nConnection: close\r\n\r\n",
                        reply.body.len()
                    )
                    .as_bytes(),
                );
                resp.extend_from_slice(&reply.body);
                let _ = stream.write_all(&resp);
                let _ = stream.flush();
            }
        });
        (format!("http://127.0.0.1:{port}"), requests, handle)
    }

    fn fast_client(crawl_id: &str, index_base: &str, data_base: &str) -> CcClient {
        CcClient::new(crawl_id, "ShoutingToad-Test/1.0")
            .unwrap()
            .with_index_base(index_base)
            .with_data_base(data_base)
            .with_min_gap(Duration::from_millis(1))
            .with_retry_delays([
                Duration::from_millis(10),
                Duration::from_millis(20),
                Duration::from_millis(40),
            ])
    }

    fn gzip_warc_record(url: &str, date: &str, html: &str) -> Vec<u8> {
        let http = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
            html.len(),
            html
        );
        let warc = format!(
            "WARC/1.0\r\n\
             WARC-Type: response\r\n\
             WARC-Target-URI: {url}\r\n\
             WARC-Date: {date}\r\n\
             Content-Type: application/http; msgtype=response\r\n\
             Content-Length: {}\r\n\
             \r\n\
             {http}\r\n\r\n",
            http.len()
        );
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(warc.as_bytes()).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn bad_crawl_id_is_rejected() {
        for bad in [
            "",
            "CC-MAIN-2023",
            "CC-MAIN-2023-5",
            "2023-50",
            "CC-MAIN-2023-50-extra",
        ] {
            let err = CcClient::new(bad, "ShoutingToad-Test/1.0")
                .err()
                .expect("bad crawl id must error");
            assert!(err.contains("CC-MAIN-"), "{err}");
        }
        assert!(CcClient::new("CC-MAIN-2023-50", "ShoutingToad-Test/1.0").is_ok());
    }

    #[test]
    fn lookup_picks_newest_200() {
        let lines = concat!(
            r#"{"url":"https://example.com/","timestamp":"20231001000000","status":"200","mime":"application/pdf","filename":"crawl-data/a.warc.gz","offset":"100","length":"500","digest":"D1"}"#,
            "\n",
            r#"{"url":"https://example.com/","timestamp":"20231201000000","status":"301","mime":"text/html","filename":"crawl-data/b.warc.gz","offset":"200","length":"600","digest":"D2"}"#,
            "\n",
            r#"{"url":"https://example.com/","timestamp":"20231115120000","status":"200","mime":"text/html","filename":"crawl-data/c.warc.gz","offset":"300","length":"700","digest":"D3"}"#,
            "\n",
        );
        let (base, reqs, handle) = start_mock(vec![MockReply::text(200, lines)]);
        let client = fast_client("CC-MAIN-2023-50", &base, &base);
        let cap = client
            .lookup("https://example.com/")
            .unwrap()
            .expect("expected capture");
        assert_eq!(cap.timestamp, "20231115120000");
        assert_eq!(cap.status, 200);
        assert_eq!(cap.mime, "text/html");
        assert_eq!(cap.filename, "crawl-data/c.warc.gz");
        assert_eq!(cap.offset, 300);
        assert_eq!(cap.length, 700);
        let log = reqs.lock().unwrap();
        assert!(log[0].contains("/CC-MAIN-2023-50-index?"), "{}", log[0]);
        assert!(log[0].contains("output=json"), "{}", log[0]);
        handle.join().unwrap();
    }

    #[test]
    fn lookup_none_on_404() {
        let (base, _, handle) = start_mock(vec![MockReply::text(
            404,
            r#"{"message":"No Captures found"}"#,
        )]);
        let client = fast_client("CC-MAIN-2023-50", &base, &base);
        let res = client.lookup("https://example.com/missing").unwrap();
        assert!(res.is_none());
        handle.join().unwrap();
    }

    #[test]
    fn fetch_record_uses_range_header() {
        let gz = gzip_warc_record(
            "https://example.com/page",
            "2023-11-28T10:20:30Z",
            "<html><title>CC Page</title></html>",
        );
        let len = gz.len() as u64;
        let offset = 1024u64;
        let expected_range = format!("bytes={}-{}", offset, offset + len - 1);
        let (base, reqs, handle) = start_mock(vec![MockReply {
            status: 206,
            headers: vec![("Content-Type", "application/octet-stream")],
            body: gz,
        }]);
        let client = fast_client("CC-MAIN-2023-50", &base, &base);
        let cap = CcCapture {
            url: "https://example.com/page".to_string(),
            timestamp: "20231128102030".to_string(),
            status: 200,
            filename: "crawl-data/CC-MAIN-2023-50/segments/1/warc/part.warc.gz".to_string(),
            offset,
            length: len,
            digest: "D1".to_string(),
            mime: "text/html".to_string(),
        };
        let rec = client.fetch_record(&cap).unwrap();
        assert_eq!(rec.url, "https://example.com/page");
        assert_eq!(rec.status, 200);
        assert_eq!(rec.body, b"<html><title>CC Page</title></html>");

        let log = reqs.lock().unwrap();
        let lower = log[0].to_ascii_lowercase();
        assert!(
            lower.contains(&format!("range: {expected_range}")),
            "missing Range header '{expected_range}' in:\n{}",
            log[0]
        );
        handle.join().unwrap();
    }

    #[test]
    fn retry_on_503_then_ok() {
        let line = r#"{"url":"https://example.com/","timestamp":"20231101000000","status":"200","mime":"text/html","filename":"crawl-data/a.warc.gz","offset":"0","length":"100","digest":"D1"}"#;
        let (base, reqs, handle) = start_mock(vec![
            MockReply::text(503, "SlowDown"),
            MockReply::text(200, line),
        ]);
        let client = fast_client("CC-MAIN-2023-50", &base, &base);
        let cap = client.lookup("https://example.com/").unwrap().unwrap();
        assert_eq!(cap.timestamp, "20231101000000");
        assert_eq!(reqs.lock().unwrap().len(), 2);
        handle.join().unwrap();
    }

    #[test]
    fn gives_up_after_three_503s_as_rate_limited() {
        let (base, reqs, handle) = start_mock(vec![
            MockReply::text(503, "SlowDown"),
            MockReply::text(503, "SlowDown"),
            MockReply::text(503, "SlowDown"),
            MockReply::text(503, "SlowDown"),
        ]);
        let client = fast_client("CC-MAIN-2023-50", &base, &base);
        let err = client.lookup("https://example.com/").unwrap_err();
        assert_eq!(err, ArchiveError::RateLimited);
        assert_eq!(err.exit_code(), 4);
        assert_eq!(reqs.lock().unwrap().len(), 4);
        handle.join().unwrap();
    }

    #[test]
    fn requests_are_serialized() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let active_srv = active.clone();
        let max_srv = max_active.clone();

        let srv = thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let cur = active_srv.fetch_add(1, Ordering::SeqCst) + 1;
                max_srv.fetch_max(cur, Ordering::SeqCst);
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
                thread::sleep(Duration::from_millis(30));
                let body = r#"{"url":"https://example.com/","timestamp":"20231101000000","status":"200","mime":"text/html","filename":"crawl-data/a.warc.gz","offset":"0","length":"100","digest":"D1"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                active_srv.fetch_sub(1, Ordering::SeqCst);
            }
        });

        let client = Arc::new(fast_client("CC-MAIN-2023-50", &base, &base));
        let c1 = client.clone();
        let c2 = client.clone();
        let t1 = thread::spawn(move || {
            c1.lookup("https://example.com/1").unwrap();
            c1.lookup("https://example.com/2").unwrap();
        });
        let t2 = thread::spawn(move || {
            c2.lookup("https://example.com/3").unwrap();
            c2.lookup("https://example.com/4").unwrap();
        });
        t1.join().unwrap();
        t2.join().unwrap();
        srv.join().unwrap();

        assert_eq!(max_active.load(Ordering::SeqCst), 1);
    }
}
