//! Client for the Wayback Machine CDX server API.

use crate::archive::pace::{Pacer, Verdict};
use crate::archive::{base_url, ArchiveError};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CDX_FIELDS: &str = "urlkey,timestamp,original,mimetype,statuscode,digest,length";
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
const MAX_TRANSIENT_RETRIES: usize = 3;

/// One capture row returned by the Wayback Machine CDX server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capture {
    /// Canonical SURT URL key.
    pub urlkey: String,
    /// 14-digit capture timestamp (`YYYYMMDDhhmmss`).
    pub timestamp: String,
    /// Original captured URL.
    pub original: String,
    /// MIME type reported by CDX.
    pub mimetype: String,
    /// HTTP status code, or `None` for revisit rows (`-`).
    pub status: Option<u16>,
    /// Base32-encoded content digest.
    pub digest: String,
    /// Compressed WARC record length in bytes, when present.
    pub length: Option<u64>,
}

impl Capture {
    /// Archive playback URL with the given modifier (`"id_"` for raw, `"if_"` for rewritten).
    pub fn raw_url_with(&self, modifier: &str) -> String {
        format!(
            "{}/web/{}{}/{}",
            base_url(),
            self.timestamp,
            modifier,
            self.original
        )
    }

    /// Raw archive playback URL (`<base>/web/<timestamp>id_/<original>`).
    pub fn raw_url(&self) -> String {
        self.raw_url_with("id_")
    }
}

/// CDX URL matching scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchType {
    /// Exact URL only.
    Exact,
    /// URLs sharing the given path prefix.
    Prefix,
    /// All URLs on the exact host.
    Host,
    /// All URLs on the host and any subdomain.
    Domain,
}

impl MatchType {
    /// Lowercase query parameter value accepted by the CDX server.
    pub fn as_str(self) -> &'static str {
        match self {
            MatchType::Exact => "exact",
            MatchType::Prefix => "prefix",
            MatchType::Host => "host",
            MatchType::Domain => "domain",
        }
    }
}

impl std::fmt::Display for MatchType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MatchType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "exact" => Ok(MatchType::Exact),
            "prefix" => Ok(MatchType::Prefix),
            "host" => Ok(MatchType::Host),
            "domain" => Ok(MatchType::Domain),
            _ => Err(format!(
                "invalid match type '{s}' (expected exact, prefix, host or domain)"
            )),
        }
    }
}

/// Filter applied to CDX results.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusFilter {
    /// Keep only HTTP 200 captures (`filter=statuscode:200`).
    Ok200,
    /// Include all status codes (no `filter` parameter).
    All,
    /// Custom CDX `filter=` expression.
    Raw(String),
}

/// Parameters for a paginated CDX query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CdxQuery {
    /// Target URL, prefix, host or domain pattern.
    pub url: String,
    /// Match scope.
    pub match_type: MatchType,
    /// Inclusive lower bound timestamp (1 to 14 digits).
    pub from: Option<String>,
    /// Inclusive upper bound timestamp (1 to 14 digits).
    pub to: Option<String>,
    /// Status code filter.
    pub statuses: StatusFilter,
    /// Optional CDX `collapse=` parameter.
    pub collapse: Option<String>,
    /// Target timestamp for `sort=closest` (`closest=` parameter).
    pub closest: Option<String>,
    /// Optional CDX `sort=` parameter (for example `"closest"`).
    pub sort: Option<String>,
    /// Rows requested per CDX page (default 5000).
    pub page_size: usize,
    /// Optional total row cap across all pages.
    pub max_rows: Option<usize>,
    /// Resume key from an earlier stopped query.
    pub resume_key: Option<String>,
}

impl CdxQuery {
    /// Build a query with default settings: exact match, HTTP 200 only, page size 5000.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            match_type: MatchType::Exact,
            from: None,
            to: None,
            statuses: StatusFilter::Ok200,
            collapse: None,
            closest: None,
            sort: None,
            page_size: 5000,
            max_rows: None,
            resume_key: None,
        }
    }
}

/// Summary returned after [`CdxClient::query`] finishes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CdxOutcome {
    /// Total rows passed to `on_page`.
    pub rows: usize,
    /// Resume key when more results exist, or `None` when exhausted.
    pub resume_key: Option<String>,
    /// True when the full query finished without hitting a limit or early stop.
    pub complete: bool,
}

/// Paginated Wayback Machine CDX client backed by a shared [`Pacer`].
pub struct CdxClient {
    client: reqwest::blocking::Client,
    pacer: Arc<Pacer>,
    stop: Arc<AtomicBool>,
    base: String,
    last_resume_key: Mutex<Option<String>>,
}

impl CdxClient {
    /// Create a CDX client using [`base_url`] as the default server base.
    pub fn new(
        client: reqwest::blocking::Client,
        pacer: Arc<Pacer>,
        stop: Arc<AtomicBool>,
    ) -> Self {
        Self {
            client,
            pacer,
            stop,
            base: base_url(),
            last_resume_key: Mutex::new(None),
        }
    }

    /// Override the archive base URL (for tests).
    pub fn with_base(mut self, base: &str) -> Self {
        self.base = base.trim().trim_end_matches('/').to_string();
        self
    }

    /// Resume key of the most recently fetched page, or the starting resume key
    /// if the first page has not succeeded yet.
    pub fn last_resume_key(&self) -> Option<String> {
        self.last_resume_key
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn set_last_resume_key(&self, key: Option<String>) {
        *self
            .last_resume_key
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = key;
    }

    /// Page through CDX results using `resumeKey`, calling `on_page` after each
    /// request. Stops early if `on_page` returns `false` or `max_rows` is reached.
    pub fn query(
        &self,
        q: &CdxQuery,
        on_page: &mut dyn FnMut(&[Capture]) -> bool,
    ) -> Result<CdxOutcome, ArchiveError> {
        let mut resume_key = q.resume_key.clone();
        self.set_last_resume_key(resume_key.clone());
        let mut total_rows = 0usize;

        if q.max_rows == Some(0) {
            return Ok(CdxOutcome {
                rows: 0,
                resume_key,
                complete: false,
            });
        }

        loop {
            let page_limit = match q.max_rows {
                Some(max) => {
                    let rem = max.saturating_sub(total_rows);
                    if rem == 0 {
                        return Ok(CdxOutcome {
                            rows: total_rows,
                            resume_key,
                            complete: false,
                        });
                    }
                    q.page_size.max(1).min(rem)
                }
                None => q.page_size.max(1),
            };

            let url = build_cdx_url(&self.base, q, page_limit, resume_key.as_deref())?;
            let page = self.fetch_page(&url)?;
            let next_key = page.resume_key;
            self.set_last_resume_key(next_key.clone());

            let (slice, truncated) = match q.max_rows {
                Some(max) => {
                    let rem = max.saturating_sub(total_rows);
                    if page.rows.len() > rem {
                        (&page.rows[..rem], true)
                    } else {
                        (page.rows.as_slice(), false)
                    }
                }
                None => (page.rows.as_slice(), false),
            };

            let keep_going = if slice.is_empty() {
                true
            } else {
                total_rows += slice.len();
                on_page(slice)
            };

            if !keep_going || truncated || q.max_rows.is_some_and(|m| total_rows >= m) {
                return Ok(CdxOutcome {
                    rows: total_rows,
                    resume_key: next_key,
                    complete: false,
                });
            }

            if next_key.is_none() {
                return Ok(CdxOutcome {
                    rows: total_rows,
                    resume_key: None,
                    complete: true,
                });
            }

            resume_key = next_key;
        }
    }

    /// Collect all captures matching `q` in order.
    pub fn captures(&self, q: &CdxQuery) -> Result<Vec<Capture>, ArchiveError> {
        let mut out = Vec::new();
        self.query(q, &mut |page| {
            out.extend_from_slice(page);
            true
        })?;
        Ok(out)
    }

    fn fetch_page(&self, url: &str) -> Result<ParsedPage, ArchiveError> {
        let mut transient_attempts = 0usize;
        loop {
            let response = {
                let _slot = self.pacer.acquire(&self.stop)?;
                self.send_once(url)
            };

            match response {
                Ok(HttpReply {
                    status: 429,
                    retry_after,
                    ..
                }) => match self.pacer.report(429, retry_after) {
                    Verdict::Paused(_) => continue,
                    Verdict::GiveUp => return Err(ArchiveError::RateLimited),
                    Verdict::Ok => continue,
                },
                Ok(HttpReply { status, body, .. }) if (500..=599).contains(&status) => {
                    let _ = self.pacer.report(status, None);
                    let _ = body;
                    if transient_attempts >= MAX_TRANSIENT_RETRIES {
                        return Err(ArchiveError::Http(status));
                    }
                    sleep_backoff(transient_attempts, &self.stop)?;
                    transient_attempts += 1;
                }
                Ok(HttpReply {
                    status: 200, body, ..
                }) => {
                    let _ = self.pacer.report(200, None);
                    return parse_cdx_json(&body);
                }
                Ok(HttpReply { status, .. }) => {
                    let _ = self.pacer.report(status, None);
                    return Err(ArchiveError::Http(status));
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

    fn send_once(&self, url: &str) -> Result<HttpReply, ArchiveError> {
        let mut resp = self
            .client
            .get(url)
            .header("Accept-Encoding", "gzip, deflate, br")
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
        let mut limited = (&mut resp).take(MAX_BODY_BYTES as u64);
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
        let body = if encoding.is_empty() {
            raw
        } else {
            crate::backend::decompress(&encoding, raw, MAX_BODY_BYTES)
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

struct ParsedPage {
    rows: Vec<Capture>,
    resume_key: Option<String>,
}

pub(crate) fn sleep_backoff(attempt: usize, stop: &AtomicBool) -> Result<(), ArchiveError> {
    let base_ms = 1000u64.saturating_mul(1u64 << attempt.min(10));
    let jitter_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::from(d.subsec_nanos() % 251))
        .unwrap_or(0);
    let deadline = Instant::now() + Duration::from_millis(base_ms + jitter_ms);
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(ArchiveError::Stopped);
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(());
        }
        thread::sleep((deadline - now).min(Duration::from_millis(200)));
    }
}

fn build_cdx_url(
    base: &str,
    q: &CdxQuery,
    limit: usize,
    resume_key: Option<&str>,
) -> Result<String, ArchiveError> {
    let endpoint = format!("{}/cdx/search/cdx", base.trim_end_matches('/'));
    let mut url = url::Url::parse(&endpoint)
        .map_err(|e| ArchiveError::Network(format!("invalid archive base URL '{base}': {e}")))?;
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("url", &q.url);
        qp.append_pair("matchType", q.match_type.as_str());
        if let Some(from) = q.from.as_deref().filter(|s| !s.is_empty()) {
            qp.append_pair("from", from);
        }
        if let Some(to) = q.to.as_deref().filter(|s| !s.is_empty()) {
            qp.append_pair("to", to);
        }
        if let Some(closest) = q.closest.as_deref().filter(|s| !s.is_empty()) {
            qp.append_pair("closest", closest);
        }
        if let Some(sort) = q.sort.as_deref().filter(|s| !s.is_empty()) {
            qp.append_pair("sort", sort);
        }
        qp.append_pair("output", "json");
        qp.append_pair("fl", CDX_FIELDS);
        match &q.statuses {
            StatusFilter::Ok200 => {
                qp.append_pair("filter", "statuscode:200");
            }
            StatusFilter::All => {}
            StatusFilter::Raw(expr) if !expr.is_empty() => {
                qp.append_pair("filter", expr);
            }
            StatusFilter::Raw(_) => {}
        }
        if let Some(collapse) = q.collapse.as_deref().filter(|s| !s.is_empty()) {
            qp.append_pair("collapse", collapse);
        }
        qp.append_pair("limit", &limit.to_string());
        qp.append_pair("showResumeKey", "true");
        if let Some(key) = resume_key.filter(|s| !s.is_empty()) {
            qp.append_pair("resumeKey", key);
        }
    }
    Ok(url.into())
}

fn parse_cdx_json(raw: &[u8]) -> Result<ParsedPage, ArchiveError> {
    if raw.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(ParsedPage {
            rows: Vec::new(),
            resume_key: None,
        });
    }
    let val: Value = serde_json::from_slice(raw)
        .map_err(|e| ArchiveError::Parse(format!("not valid JSON: {e}")))?;
    let outer = val
        .as_array()
        .ok_or_else(|| ArchiveError::Parse("expected JSON array".into()))?;
    if outer.is_empty() {
        return Ok(ParsedPage {
            rows: Vec::new(),
            resume_key: None,
        });
    }

    let header = outer[0]
        .as_array()
        .ok_or_else(|| ArchiveError::Parse("expected header array in row 0".into()))?;
    let mut col_idx = HashMap::with_capacity(header.len());
    for (i, cell) in header.iter().enumerate() {
        let name = cell
            .as_str()
            .ok_or_else(|| ArchiveError::Parse("expected string column name in header".into()))?;
        col_idx.insert(name, i);
    }
    let idx_urlkey = *col_idx
        .get("urlkey")
        .ok_or_else(|| ArchiveError::Parse("missing urlkey column".into()))?;
    let idx_ts = *col_idx
        .get("timestamp")
        .ok_or_else(|| ArchiveError::Parse("missing timestamp column".into()))?;
    let idx_orig = *col_idx
        .get("original")
        .ok_or_else(|| ArchiveError::Parse("missing original column".into()))?;
    let idx_mime = *col_idx
        .get("mimetype")
        .ok_or_else(|| ArchiveError::Parse("missing mimetype column".into()))?;
    let idx_status = *col_idx
        .get("statuscode")
        .ok_or_else(|| ArchiveError::Parse("missing statuscode column".into()))?;
    let idx_digest = *col_idx
        .get("digest")
        .ok_or_else(|| ArchiveError::Parse("missing digest column".into()))?;
    let idx_length = *col_idx
        .get("length")
        .ok_or_else(|| ArchiveError::Parse("missing length column".into()))?;

    let mut data_end = outer.len();
    let mut resume_key = None;
    if outer.len() >= 3 {
        let maybe_sep = outer.get(outer.len() - 2).and_then(Value::as_array);
        let maybe_key_row = outer.last().and_then(Value::as_array);
        if let (Some(sep), Some(key_row)) = (maybe_sep, maybe_key_row) {
            if sep.is_empty() {
                if key_row.len() != 1 {
                    return Err(ArchiveError::Parse("malformed resumeKey row".into()));
                }
                let key = key_row
                    .first()
                    .and_then(Value::as_str)
                    .ok_or_else(|| ArchiveError::Parse("resumeKey is not a string".into()))?;
                if !key.is_empty() {
                    resume_key = Some(key.to_string());
                }
                data_end = outer.len() - 2;
            }
        }
    }

    let mut rows = Vec::with_capacity(data_end.saturating_sub(1));
    for row_val in &outer[1..data_end] {
        let row = row_val
            .as_array()
            .ok_or_else(|| ArchiveError::Parse("expected array for CDX row".into()))?;
        let urlkey = cell_string(row, idx_urlkey)?;
        let timestamp = cell_string(row, idx_ts)?;
        let original = cell_string(row, idx_orig)?;
        let mimetype = cell_string(row, idx_mime)?;
        let status = cell_status(row, idx_status)?;
        let digest = cell_string(row, idx_digest)?;
        let length = cell_length(row, idx_length)?;
        rows.push(Capture {
            urlkey,
            timestamp,
            original,
            mimetype,
            status,
            digest,
            length,
        });
    }

    Ok(ParsedPage { rows, resume_key })
}

fn cell_string(row: &[Value], idx: usize) -> Result<String, ArchiveError> {
    let v = row
        .get(idx)
        .ok_or_else(|| ArchiveError::Parse("CDX row has too few columns".into()))?;
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Null => Ok(String::new()),
        _ => Err(ArchiveError::Parse(
            "expected string cell in CDX row".into(),
        )),
    }
}

fn cell_status(row: &[Value], idx: usize) -> Result<Option<u16>, ArchiveError> {
    let v = row
        .get(idx)
        .ok_or_else(|| ArchiveError::Parse("CDX row has too few columns".into()))?;
    match v {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() || t == "-" {
                Ok(None)
            } else {
                t.parse::<u16>()
                    .map(Some)
                    .map_err(|_| ArchiveError::Parse(format!("invalid statuscode '{s}'")))
            }
        }
        Value::Number(n) => n
            .as_u64()
            .and_then(|x| u16::try_from(x).ok())
            .map(Some)
            .ok_or_else(|| ArchiveError::Parse("invalid numeric statuscode".into())),
        Value::Null => Ok(None),
        _ => Err(ArchiveError::Parse("invalid statuscode cell".into())),
    }
}

fn cell_length(row: &[Value], idx: usize) -> Result<Option<u64>, ArchiveError> {
    let v = row
        .get(idx)
        .ok_or_else(|| ArchiveError::Parse("CDX row has too few columns".into()))?;
    match v {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() || t == "-" {
                Ok(None)
            } else {
                t.parse::<u64>()
                    .map(Some)
                    .map_err(|_| ArchiveError::Parse(format!("invalid length '{s}'")))
            }
        }
        Value::Number(n) => n
            .as_u64()
            .map(Some)
            .ok_or_else(|| ArchiveError::Parse("invalid numeric length".into())),
        Value::Null => Ok(None),
        _ => Err(ArchiveError::Parse("invalid length cell".into())),
    }
}

/// Drop any row whose `urlkey` and `digest` equal the previous kept row for that `urlkey`.
///
/// Preserves the relative order of kept rows.
pub fn dedupe_by_digest(rows: Vec<Capture>) -> Vec<Capture> {
    let mut last_by_key: HashMap<String, String> = HashMap::new();
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        if last_by_key.get(&row.urlkey) == Some(&row.digest) {
            continue;
        }
        last_by_key.insert(row.urlkey.clone(), row.digest.clone());
        out.push(row);
    }
    out
}

/// Keep one capture per `original` URL: the row with the greatest timestamp.
///
/// Stable: preserves the order of first appearance of each `original` URL.
pub fn newest_per_url(rows: &[Capture]) -> Vec<Capture> {
    let mut pos: HashMap<&str, usize> = HashMap::new();
    let mut out: Vec<Capture> = Vec::new();
    for row in rows {
        match pos.get(row.original.as_str()).copied() {
            None => {
                pos.insert(row.original.as_str(), out.len());
                out.push(row.clone());
            }
            Some(idx) => {
                if row.timestamp > out[idx].timestamp {
                    out[idx] = row.clone();
                }
            }
        }
    }
    out
}

/// Keep one capture per `original` URL: the newest timestamp at or before `ts`
/// after padding `ts` to 14 digits with `'9'`.
///
/// URLs whose captures are all later than the padded timestamp are omitted.
/// Stable: preserves the order of first appearance of each kept `original` URL.
pub fn nearest_at(rows: &[Capture], ts: &str) -> Vec<Capture> {
    let mut bound = String::with_capacity(14);
    for ch in ts.chars().take(14) {
        bound.push(ch);
    }
    while bound.len() < 14 {
        bound.push('9');
    }

    let mut pos: HashMap<&str, usize> = HashMap::new();
    let mut out: Vec<Capture> = Vec::new();
    for row in rows {
        if row.timestamp.as_str() > bound.as_str() {
            continue;
        }
        match pos.get(row.original.as_str()).copied() {
            None => {
                pos.insert(row.original.as_str(), out.len());
                out.push(row.clone());
            }
            Some(idx) => {
                if row.timestamp > out[idx].timestamp {
                    out[idx] = row.clone();
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::archive_client;
    use std::io::Write as _;
    use std::net::TcpListener;

    struct MockReply {
        status: u16,
        headers: Vec<(&'static str, &'static str)>,
        body: String,
    }

    impl MockReply {
        fn ok(body: impl Into<String>) -> Self {
            Self {
                status: 200,
                headers: vec![("Content-Type", "application/json")],
                body: body.into(),
            }
        }

        fn with_status(status: u16, body: impl Into<String>) -> Self {
            Self {
                status,
                headers: vec![("Content-Type", "text/plain")],
                body: body.into(),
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

    fn cap(urlkey: &str, ts: &str, orig: &str, status: Option<u16>, digest: &str) -> Capture {
        Capture {
            urlkey: urlkey.to_string(),
            timestamp: ts.to_string(),
            original: orig.to_string(),
            mimetype: "text/html".to_string(),
            status,
            digest: digest.to_string(),
            length: Some(100),
        }
    }

    #[test]
    fn pages_follow_resume_key() {
        let page1 = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/a","20230101000000","https://example.com/a","text/html","200","D1","100"],
            [],
            ["KEY1"]
        ]"#;
        let page2 = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/b","20230201000000","https://example.com/b","text/html","200","D2","200"]
        ]"#;
        let (base, reqs, handle) = start_mock(vec![MockReply::ok(page1), MockReply::ok(page2)]);
        let pacer = Arc::new(Pacer::new("cdx", 6000, 6000));
        let stop = Arc::new(AtomicBool::new(false));
        let client = CdxClient::new(archive_client("ShoutingToad-Test/1.0", 5), pacer, stop)
            .with_base(&base);

        let rows = client
            .captures(&CdxQuery::new("https://example.com/"))
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].original, "https://example.com/a");
        assert_eq!(rows[1].original, "https://example.com/b");
        assert_eq!(client.last_resume_key(), None);

        let log = reqs.lock().unwrap();
        assert_eq!(log.len(), 2);
        assert!(
            log[1].contains("resumeKey=KEY1"),
            "second request: {}",
            log[1]
        );
        handle.join().unwrap();
    }

    #[test]
    fn revisit_rows_have_no_status() {
        let body = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/","20230101000000","https://example.com/","warc/revisit","-","D1","50"]
        ]"#;
        let (base, _, handle) = start_mock(vec![MockReply::ok(body)]);
        let pacer = Arc::new(Pacer::new("cdx", 6000, 6000));
        let stop = Arc::new(AtomicBool::new(false));
        let client = CdxClient::new(archive_client("ShoutingToad-Test/1.0", 5), pacer, stop)
            .with_base(&base);

        let rows = client
            .captures(&CdxQuery::new("https://example.com/"))
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, None);
        assert_eq!(rows[0].digest, "D1");
        handle.join().unwrap();
    }

    #[test]
    fn parse_error_is_reported() {
        let (base, _, handle) = start_mock(vec![MockReply::ok("not json at all")]);
        let pacer = Arc::new(Pacer::new("cdx", 6000, 6000));
        let stop = Arc::new(AtomicBool::new(false));
        let client = CdxClient::new(archive_client("ShoutingToad-Test/1.0", 5), pacer, stop)
            .with_base(&base);

        let err = client
            .captures(&CdxQuery::new("https://example.com/"))
            .unwrap_err();
        assert!(matches!(err, ArchiveError::Parse(_)), "got {err:?}");
        handle.join().unwrap();
    }

    #[test]
    fn retries_5xx_then_ok() {
        let ok = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/","20230101000000","https://example.com/","text/html","200","D1","100"]
        ]"#;
        let (base, reqs, handle) =
            start_mock(vec![MockReply::with_status(503, "busy"), MockReply::ok(ok)]);
        let pacer = Arc::new(Pacer::new("cdx", 6000, 6000));
        let stop = Arc::new(AtomicBool::new(false));
        let client = CdxClient::new(archive_client("ShoutingToad-Test/1.0", 5), pacer, stop)
            .with_base(&base);

        let rows = client
            .captures(&CdxQuery::new("https://example.com/"))
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(reqs.lock().unwrap().len(), 2);
        handle.join().unwrap();
    }

    #[test]
    fn cdx_429_pauses_then_continues() {
        let ok = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/","20230101000000","https://example.com/","text/html","200","D1","100"]
        ]"#;
        let (base, reqs, handle) = start_mock(vec![
            MockReply::with_status(429, "slow down"),
            MockReply::ok(ok),
        ]);
        let pacer =
            Arc::new(Pacer::new("cdx", 6000, 6000).with_pause_floor(Duration::from_millis(10)));
        let stop = Arc::new(AtomicBool::new(false));
        let client = CdxClient::new(
            archive_client("ShoutingToad-Test/1.0", 5),
            pacer.clone(),
            stop,
        )
        .with_base(&base);

        let rows = client
            .captures(&CdxQuery::new("https://example.com/"))
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(pacer.per_minute(), 3000);
        assert_eq!(reqs.lock().unwrap().len(), 2);
        handle.join().unwrap();
    }

    #[test]
    fn give_up_after_three_429s_keeps_resume_key() {
        let page1 = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/a","20230101000000","https://example.com/a","text/html","200","D1","100"],
            [],
            ["KEEP_ME"]
        ]"#;
        let (base, _, handle) = start_mock(vec![
            MockReply::ok(page1),
            MockReply::with_status(429, "1"),
            MockReply::with_status(429, "2"),
            MockReply::with_status(429, "3"),
        ]);
        let pacer =
            Arc::new(Pacer::new("cdx", 6000, 6000).with_pause_floor(Duration::from_millis(10)));
        let stop = Arc::new(AtomicBool::new(false));
        let client = CdxClient::new(archive_client("ShoutingToad-Test/1.0", 5), pacer, stop)
            .with_base(&base);

        let err = client
            .captures(&CdxQuery::new("https://example.com/"))
            .unwrap_err();
        assert_eq!(err, ArchiveError::RateLimited);
        assert_eq!(client.last_resume_key().as_deref(), Some("KEEP_ME"));
        handle.join().unwrap();
    }

    #[test]
    fn dedupe_by_digest_keeps_only_changes() {
        let rows = vec![
            cap("k1", "20200101000000", "https://e.com/1", Some(200), "A"),
            cap("k1", "20200201000000", "https://e.com/1", None, "A"),
            cap("k2", "20200201000000", "https://e.com/2", Some(200), "A"),
            cap("k1", "20200301000000", "https://e.com/1", Some(200), "B"),
            cap("k1", "20200401000000", "https://e.com/1", Some(200), "A"),
        ];
        let kept = dedupe_by_digest(rows);
        let ts: Vec<&str> = kept.iter().map(|c| c.timestamp.as_str()).collect();
        assert_eq!(
            ts,
            vec![
                "20200101000000",
                "20200201000000",
                "20200301000000",
                "20200401000000"
            ]
        );
        assert_eq!(kept[1].original, "https://e.com/2");
    }

    #[test]
    fn newest_per_url_picks_greatest_timestamp_stably() {
        let rows = vec![
            cap("k1", "20200101000000", "https://e.com/1", Some(200), "A"),
            cap("k2", "20210101000000", "https://e.com/2", Some(200), "B"),
            cap("k1", "20230101000000", "https://e.com/1", Some(200), "C"),
            cap("k1", "20220101000000", "https://e.com/1", Some(200), "D"),
        ];
        let newest = newest_per_url(&rows);
        assert_eq!(newest.len(), 2);
        assert_eq!(newest[0].original, "https://e.com/1");
        assert_eq!(newest[0].timestamp, "20230101000000");
        assert_eq!(newest[1].original, "https://e.com/2");
        assert_eq!(newest[1].timestamp, "20210101000000");
    }

    #[test]
    fn nearest_at_pads_with_nines_and_skips_later() {
        let rows = vec![
            cap("k1", "20180501000000", "https://e.com/1", Some(200), "A"),
            cap("k1", "20191231235959", "https://e.com/1", Some(200), "B"),
            cap("k1", "20200101000000", "https://e.com/1", Some(200), "C"),
            cap("k2", "20200601000000", "https://e.com/2", Some(200), "D"),
        ];
        let picked = nearest_at(&rows, "2019");
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].original, "https://e.com/1");
        assert_eq!(picked[0].timestamp, "20191231235959");
    }
}
