//! WARC 1.0 and 1.1 reader and [`FetchBackend`] implementation.
//!
//! Supports plain `.warc` files, per-record `.warc.gz` files (one gzip member per
//! record, as written by Common Crawl and the Internet Archive), and single-stream
//! `.warc.gz` files. Indexes `response` records in a single streaming pass while
//! keeping memory flat.

use crate::backend::{
    decompress, FetchBackend, FetchRequest, FetchResponse, ARCHIVE_TIMESTAMP_HEADER, SOURCE_HEADER,
};
use crate::net::FetchError;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

const MAX_RECORD_BYTES: u64 = 100 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 64 * 1024;
const MAX_HEADER_BYTES: u64 = 1024 * 1024;

/// A parsed HTTP response record from a WARC file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// Target URI from the `WARC-Target-URI` header.
    pub url: String,
    /// `WARC-Date` header value as written in the record.
    pub date: String,
    /// HTTP status code from the response status line.
    pub status: u16,
    /// HTTP response headers as `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// HTTP response body (de-chunked if `Transfer-Encoding: chunked`).
    pub body: Vec<u8>,
}

#[derive(Clone, Debug)]
struct Entry {
    /// Byte offset in the file (record start for plain WARC; gzip member start for `.warc.gz`).
    file_offset: u64,
    /// Byte offset of the record within the decompressed member (0 for plain or per-record gzip).
    inner_offset: u64,
    /// Total byte length of the uncompressed WARC record (WARC header block + payload).
    record_len: u64,
    /// `WARC-Date` value as written, used to pick the newest capture when a URL repeats.
    date: String,
}

/// In-memory index of `response` records in a WARC 1.0 or 1.1 file.
#[derive(Debug)]
pub struct WarcIndex {
    file: Mutex<File>,
    gzip: bool,
    order: Vec<String>,
    entries: HashMap<String, Vec<Entry>>,
    skipped_oversize: usize,
    skipped_malformed: usize,
}

#[derive(Default)]
struct IndexBuilder {
    order: Vec<String>,
    entries: HashMap<String, Vec<Entry>>,
    indexed_count: usize,
    skipped_oversize: usize,
    skipped_malformed: usize,
}

impl IndexBuilder {
    fn push(&mut self, url: String, entry: Entry) {
        self.indexed_count += 1;
        let list = self.entries.entry(url.clone()).or_default();
        if list.is_empty() {
            self.order.push(url);
        }
        list.push(entry);
    }
}

/// Open and index a plain `.warc` or gzip-compressed `.warc.gz` file in one pass.
pub fn open(path: &Path) -> Result<WarcIndex, String> {
    let mut file =
        File::open(path).map_err(|e| format!("could not open {}: {e}", path.display()))?;
    let mut magic = [0u8; 2];
    let mut n = 0;
    while n < 2 {
        match file.read(&mut magic[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) => return Err(format!("could not read {}: {e}", path.display())),
        }
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("could not seek {}: {e}", path.display()))?;

    let gzip = n == 2 && magic == [0x1f, 0x8b];
    let mut builder = IndexBuilder::default();

    if gzip {
        let mut reader = BufReader::new(file);
        loop {
            let member_offset = reader
                .stream_position()
                .map_err(|e| format!("could not seek {}: {e}", path.display()))?;
            let mut hdr = [0u8; 2];
            let mut hn = 0;
            while hn < 2 {
                match reader.read(&mut hdr[hn..]) {
                    Ok(0) => break,
                    Ok(k) => hn += k,
                    Err(e) => return Err(format!("could not read {}: {e}", path.display())),
                }
            }
            if hn == 0 {
                break;
            }
            if hn < 2 || hdr != [0x1f, 0x8b] {
                builder.skipped_malformed += 1;
                break;
            }
            reader
                .seek(SeekFrom::Start(member_offset))
                .map_err(|e| format!("could not seek {}: {e}", path.display()))?;

            let before_indexed = builder.indexed_count;
            let before_bad = builder.skipped_malformed;
            let before_over = builder.skipped_oversize;
            {
                let mut gz = BufReader::new(flate2::bufread::GzDecoder::new(&mut reader));
                index_stream(&mut gz, member_offset, true, &mut builder);
            }
            let after_pos = reader.stream_position().unwrap_or(member_offset);
            if after_pos == member_offset
                && builder.indexed_count == before_indexed
                && builder.skipped_malformed == before_bad
                && builder.skipped_oversize == before_over
            {
                builder.skipped_malformed += 1;
                break;
            }
        }
        let mut file = reader.into_inner();
        let _ = file.seek(SeekFrom::Start(0));
        return Ok(WarcIndex {
            file: Mutex::new(file),
            gzip: true,
            order: builder.order,
            entries: builder.entries,
            skipped_oversize: builder.skipped_oversize,
            skipped_malformed: builder.skipped_malformed,
        });
    }

    let mut reader = BufReader::new(file);
    index_stream(&mut reader, 0, false, &mut builder);
    let mut file = reader.into_inner();
    let _ = file.seek(SeekFrom::Start(0));
    Ok(WarcIndex {
        file: Mutex::new(file),
        gzip: false,
        order: builder.order,
        entries: builder.entries,
        skipped_oversize: builder.skipped_oversize,
        skipped_malformed: builder.skipped_malformed,
    })
}

impl WarcIndex {
    /// Return each unique indexed response URL once, in file order of first appearance.
    pub fn urls(&self) -> Vec<String> {
        self.order.clone()
    }

    /// Number of unique response URLs in the index.
    pub fn len(&self) -> usize {
        self.order.len()
    }

    /// Return `true` when the index contains no response URLs.
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// Number of WARC records skipped during indexing because they exceeded 100 MiB.
    pub fn skipped_oversize(&self) -> usize {
        self.skipped_oversize
    }

    /// Number of malformed or truncated WARC records skipped during indexing.
    pub fn skipped_malformed(&self) -> usize {
        self.skipped_malformed
    }

    /// Read and parse the latest response record for `url` (by `WARC-Date`).
    pub fn get(&self, url: &str) -> Option<Record> {
        let entries = self.lookup_entries(url)?;
        let best = entries
            .iter()
            .max_by(|a, b| compare_dates(&a.date, &b.date))?;

        let rec_len = usize::try_from(best.record_len).ok()?;
        if (rec_len as u64) > MAX_RECORD_BYTES.saturating_add(MAX_HEADER_BYTES) {
            return None;
        }

        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        file.seek(SeekFrom::Start(best.file_offset)).ok()?;

        let buf = if self.gzip {
            let mut gz = flate2::read::GzDecoder::new(&mut *file);
            if best.inner_offset > 0 {
                let mut sink = io::sink();
                let copied = io::copy(&mut (&mut gz).take(best.inner_offset), &mut sink).ok()?;
                if copied < best.inner_offset {
                    return None;
                }
            }
            let mut buf = Vec::with_capacity(rec_len.min(1024 * 1024));
            (&mut gz).take(best.record_len).read_to_end(&mut buf).ok()?;
            if buf.len() != rec_len {
                return None;
            }
            buf
        } else {
            let mut buf = vec![0u8; rec_len];
            file.read_exact(&mut buf).ok()?;
            buf
        };

        parse_record(&buf).ok()
    }

    fn lookup_entries(&self, url: &str) -> Option<&Vec<Entry>> {
        let try_key = |candidate: &str| -> Option<&Vec<Entry>> {
            if let Some(v) = self.entries.get(candidate) {
                return Some(v);
            }
            if let Some(stripped) = candidate.strip_suffix('/') {
                self.entries.get(stripped)
            } else {
                self.entries.get(&format!("{candidate}/"))
            }
        };
        if let Some(v) = try_key(url) {
            return Some(v);
        }
        if let Ok(norm) = crate::crawler::normalize_url(url) {
            if let Some(v) = try_key(norm.as_str()) {
                return Some(v);
            }
        }
        None
    }
}

/// Parse one complete WARC `response` record (WARC header block + HTTP response).
///
/// De-chunks the HTTP body when `Transfer-Encoding: chunked` is present.
pub fn parse_record(bytes: &[u8]) -> Result<Record, String> {
    let mut pos = 0usize;
    while let Some(&b) = bytes.get(pos) {
        if b == b'\r' || b == b'\n' {
            pos += 1;
        } else {
            break;
        }
    }

    let ver_line = next_line(bytes, &mut pos).ok_or_else(|| "empty WARC record".to_string())?;
    if !is_warc_version(ver_line) {
        return Err("missing WARC/1.0 or WARC/1.1 version line".to_string());
    }

    let mut warc_type = None;
    let mut target_uri = None;
    let mut warc_date = None;
    let mut content_type = None;
    let mut content_length: Option<u64> = None;
    let mut last_key: Option<String> = None;

    let mut saw_blank = false;
    while let Some(line) = next_line(bytes, &mut pos) {
        if line.is_empty() {
            saw_blank = true;
            break;
        }
        if line.starts_with(b" ") || line.starts_with(b"\t") {
            let cont = String::from_utf8_lossy(line).trim().to_string();
            if let Some(ref k) = last_key {
                append_warc_header(
                    k,
                    &cont,
                    &mut warc_type,
                    &mut target_uri,
                    &mut warc_date,
                    &mut content_type,
                );
            }
            continue;
        }
        let s = String::from_utf8_lossy(line);
        let Some((k, v)) = s.split_once(':') else {
            return Err("malformed WARC header line".to_string());
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        match key.as_str() {
            "warc-type" => warc_type = Some(val.to_string()),
            "warc-target-uri" => target_uri = Some(clean_uri(val)),
            "warc-date" => warc_date = Some(val.to_string()),
            "content-type" => content_type = Some(val.to_string()),
            "content-length" => {
                let cl = val
                    .parse::<u64>()
                    .map_err(|_| format!("invalid Content-Length '{val}'"))?;
                content_length = Some(cl);
            }
            _ => {}
        }
        last_key = Some(key);
    }

    if !saw_blank {
        return Err("truncated WARC header block".to_string());
    }
    let cl = content_length.ok_or_else(|| "missing Content-Length header".to_string())?;
    if cl > MAX_RECORD_BYTES {
        return Err("WARC record exceeds 100 MiB limit".to_string());
    }
    let cl_usize = usize::try_from(cl).map_err(|_| "Content-Length out of range".to_string())?;
    let payload_end = pos
        .checked_add(cl_usize)
        .ok_or_else(|| "Content-Length overflow".to_string())?;
    let payload = bytes
        .get(pos..payload_end)
        .ok_or_else(|| "truncated WARC record payload".to_string())?;

    if !warc_type
        .as_deref()
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("response"))
    {
        return Err("WARC record is not of type response".to_string());
    }
    if !content_type
        .as_deref()
        .is_some_and(is_http_response_content_type)
    {
        return Err("WARC response does not contain an HTTP response".to_string());
    }
    let url = target_uri
        .filter(|u| !u.is_empty())
        .ok_or_else(|| "missing WARC-Target-URI".to_string())?;
    let date = warc_date.unwrap_or_default();

    let HttpResponseParts {
        status,
        headers,
        mut body,
    } = parse_http_response(payload)?;
    let is_chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding")
            && v.split(',')
                .any(|part| part.trim().eq_ignore_ascii_case("chunked"))
    });
    if is_chunked {
        body = dechunk(&body)?;
    }

    Ok(Record {
        url,
        date,
        status,
        headers,
        body,
    })
}

/// Format a `WARC-Date` header value as a 14-digit UTC timestamp (`YYYYMMDDhhmmss`).
pub fn warc_timestamp(date: &str) -> Option<String> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(date.trim()) {
        return Some(
            dt.with_timezone(&chrono::Utc)
                .format("%Y%m%d%H%M%S")
                .to_string(),
        );
    }
    let digits: String = date.chars().filter(|c| c.is_ascii_digit()).collect();
    if let Some(prefix) = digits.get(..14) {
        Some(prefix.to_string())
    } else if digits.len() >= 8 {
        let mut padded = digits;
        while padded.len() < 14 {
            padded.push('0');
        }
        Some(padded)
    } else {
        None
    }
}

/// [`FetchBackend`] that replays HTTP responses from an indexed local WARC file.
pub struct WarcBackend {
    index: WarcIndex,
}

impl WarcBackend {
    /// Wrap an indexed WARC file as a [`FetchBackend`].
    pub fn new(index: WarcIndex) -> Self {
        Self { index }
    }

    /// Borrow the underlying [`WarcIndex`].
    pub fn index(&self) -> &WarcIndex {
        &self.index
    }
}

impl FetchBackend for WarcBackend {
    fn name(&self) -> &'static str {
        "warc"
    }

    fn fetch(&self, req: &FetchRequest) -> Result<FetchResponse, FetchError> {
        let t0 = Instant::now();
        let Some(rec) = self.index.get(req.url) else {
            return Ok(FetchResponse {
                status: 404,
                reason: "Not in the saved pages".to_string(),
                headers: vec![(SOURCE_HEADER.to_string(), "warc".to_string())],
                elapsed_ms: t0.elapsed().as_millis() as u64,
                ..Default::default()
            });
        };

        let encoding = rec
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
            .map(|(_, v)| v.trim().to_ascii_lowercase())
            .unwrap_or_default();

        let (body, transfer) = if req.head {
            (Vec::new(), 0)
        } else {
            let transfer = rec.body.len();
            let mut body = decompress(&encoding, rec.body, req.limit);
            if body.len() > req.limit {
                body.truncate(req.limit);
            }
            (body, transfer)
        };

        let mut headers = rec.headers;
        headers.retain(|(k, _)| {
            !k.eq_ignore_ascii_case(SOURCE_HEADER)
                && !k.eq_ignore_ascii_case(ARCHIVE_TIMESTAMP_HEADER)
        });
        headers.push((SOURCE_HEADER.to_string(), "warc".to_string()));
        if let Some(ts) = warc_timestamp(&rec.date) {
            headers.push((ARCHIVE_TIMESTAMP_HEADER.to_string(), ts));
        }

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

fn index_stream<R: BufRead>(
    r: &mut R,
    file_offset: u64,
    is_gzip: bool,
    builder: &mut IndexBuilder,
) {
    let mut pos = 0u64;
    let mut line = Vec::with_capacity(256);
    let mut pending_version: Option<(u64, u64)> = None;

    loop {
        let (record_start, ver_len) = if let Some((start, len)) = pending_version.take() {
            (start, len)
        } else {
            loop {
                let start = pos;
                match read_line_limited(r, &mut line, MAX_LINE_BYTES) {
                    Ok(false) => return,
                    Ok(true) => {
                        let len = line.len() as u64;
                        pos += len;
                        let trimmed = trim_crlf(&line);
                        if trimmed.is_empty() {
                            continue;
                        }
                        if is_warc_version(trimmed) {
                            break (start, len);
                        }
                        builder.skipped_malformed += 1;
                        if let Some(found) = scan_to_next_version(r, &mut line, &mut pos) {
                            break found;
                        }
                        return;
                    }
                    Err(_) => {
                        builder.skipped_malformed += 1;
                        return;
                    }
                }
            }
        };

        let mut header_bytes = ver_len;
        let mut warc_type: Option<String> = None;
        let mut target_uri: Option<String> = None;
        let mut warc_date: Option<String> = None;
        let mut content_type: Option<String> = None;
        let mut content_length: Option<u64> = None;
        let mut bad_header = false;
        let mut last_key: Option<String> = None;

        loop {
            match read_line_limited(r, &mut line, MAX_LINE_BYTES) {
                Ok(false) | Err(_) => {
                    builder.skipped_malformed += 1;
                    return;
                }
                Ok(true) => {
                    let len = line.len() as u64;
                    let line_start = pos;
                    pos += len;
                    header_bytes += len;
                    if header_bytes > MAX_HEADER_BYTES {
                        bad_header = true;
                    }
                    let trimmed = trim_crlf(&line);
                    if trimmed.is_empty() {
                        break;
                    }
                    if is_warc_version(trimmed) {
                        // Previous record was truncated mid-header; restart from this version line.
                        builder.skipped_malformed += 1;
                        pending_version = Some((line_start, len));
                        bad_header = true;
                        break;
                    }
                    if trimmed.starts_with(b" ") || trimmed.starts_with(b"\t") {
                        let cont = String::from_utf8_lossy(trimmed).trim().to_string();
                        if let Some(ref k) = last_key {
                            append_warc_header(
                                k,
                                &cont,
                                &mut warc_type,
                                &mut target_uri,
                                &mut warc_date,
                                &mut content_type,
                            );
                        }
                        continue;
                    }
                    let s = String::from_utf8_lossy(trimmed);
                    if let Some((k, v)) = s.split_once(':') {
                        let key = k.trim().to_ascii_lowercase();
                        let val = v.trim();
                        match key.as_str() {
                            "warc-type" => warc_type = Some(val.to_string()),
                            "warc-target-uri" => target_uri = Some(clean_uri(val)),
                            "warc-date" => warc_date = Some(val.to_string()),
                            "content-type" => content_type = Some(val.to_string()),
                            "content-length" => match val.parse::<u64>() {
                                Ok(cl) => content_length = Some(cl),
                                Err(_) => bad_header = true,
                            },
                            _ => {}
                        }
                        last_key = Some(key);
                    } else {
                        bad_header = true;
                    }
                }
            }
        }

        if pending_version.is_some() {
            continue;
        }

        let Some(cl) = content_length else {
            builder.skipped_malformed += 1;
            pending_version = scan_to_next_version(r, &mut line, &mut pos);
            if pending_version.is_none() {
                return;
            }
            continue;
        };
        if bad_header {
            builder.skipped_malformed += 1;
            let skipped = match skip_bytes(r, cl) {
                Ok(n) => n,
                Err(_) => return,
            };
            pos += skipped;
            if skipped < cl {
                return;
            }
            continue;
        }

        let skipped = match skip_bytes(r, cl) {
            Ok(n) => n,
            Err(_) => {
                builder.skipped_malformed += 1;
                return;
            }
        };
        pos += skipped;
        if skipped < cl {
            builder.skipped_malformed += 1;
            return;
        }

        if cl > MAX_RECORD_BYTES {
            builder.skipped_oversize += 1;
            continue;
        }

        let is_response = warc_type
            .as_deref()
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("response"));
        let is_http = content_type
            .as_deref()
            .is_some_and(is_http_response_content_type);
        if !is_response || !is_http {
            continue;
        }
        let Some(url) = target_uri.filter(|u| !u.is_empty()) else {
            builder.skipped_malformed += 1;
            continue;
        };

        let (entry_file_offset, entry_inner_offset) = if is_gzip {
            (file_offset, record_start)
        } else {
            (record_start, 0)
        };
        builder.push(
            url,
            Entry {
                file_offset: entry_file_offset,
                inner_offset: entry_inner_offset,
                record_len: header_bytes + cl,
                date: warc_date.unwrap_or_default(),
            },
        );
    }
}

fn scan_to_next_version<R: BufRead>(
    r: &mut R,
    line: &mut Vec<u8>,
    pos: &mut u64,
) -> Option<(u64, u64)> {
    loop {
        let start = *pos;
        match read_line_limited(r, line, MAX_LINE_BYTES) {
            Ok(false) | Err(_) => return None,
            Ok(true) => {
                let len = line.len() as u64;
                *pos += len;
                if is_warc_version(trim_crlf(line)) {
                    return Some((start, len));
                }
            }
        }
    }
}

fn read_line_limited<R: BufRead>(
    r: &mut R,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<bool> {
    out.clear();
    loop {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            return Ok(!out.is_empty());
        }
        if let Some(nl) = buf.iter().position(|&b| b == b'\n') {
            let take = nl + 1;
            if out.len() + take > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "WARC header line too long",
                ));
            }
            out.extend_from_slice(&buf[..take]);
            r.consume(take);
            return Ok(true);
        }
        let take = buf.len();
        if out.len() + take > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WARC header line too long",
            ));
        }
        out.extend_from_slice(buf);
        r.consume(take);
    }
}

fn skip_bytes<R: BufRead>(r: &mut R, mut remaining: u64) -> io::Result<u64> {
    let mut skipped = 0u64;
    while remaining > 0 {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            break;
        }
        let take = (buf.len() as u64).min(remaining) as usize;
        r.consume(take);
        skipped += take as u64;
        remaining -= take as u64;
    }
    Ok(skipped)
}

fn next_line<'a>(bytes: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let rest = bytes.get(*pos..)?;
    if rest.is_empty() {
        return None;
    }
    if let Some(nl) = rest.iter().position(|&b| b == b'\n') {
        let line = trim_crlf(&rest[..nl]);
        *pos += nl + 1;
        Some(line)
    } else {
        *pos = bytes.len();
        Some(trim_crlf(rest))
    }
}

fn trim_crlf(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn is_warc_version(line: &[u8]) -> bool {
    line == b"WARC/1.0" || line == b"WARC/1.1"
}

fn clean_uri(val: &str) -> String {
    let t = val.trim();
    if t.starts_with('<') && t.ends_with('>') && t.len() >= 2 {
        t[1..t.len() - 1].trim().to_string()
    } else {
        t.to_string()
    }
}

fn append_warc_header(
    key: &str,
    cont: &str,
    warc_type: &mut Option<String>,
    target_uri: &mut Option<String>,
    warc_date: &mut Option<String>,
    content_type: &mut Option<String>,
) {
    if cont.is_empty() {
        return;
    }
    let dst = match key {
        "warc-type" => warc_type,
        "warc-target-uri" => target_uri,
        "warc-date" => warc_date,
        "content-type" => content_type,
        _ => return,
    };
    if let Some(s) = dst.as_mut() {
        s.push(' ');
        s.push_str(cont);
    }
}

fn is_http_response_content_type(ct: &str) -> bool {
    let mut parts = ct.split(';');
    let Some(mime) = parts.next() else {
        return false;
    };
    if !mime.trim().eq_ignore_ascii_case("application/http") {
        return false;
    }
    parts.any(|p| {
        p.split_once('=').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("msgtype")
                && v.trim().trim_matches('"').eq_ignore_ascii_case("response")
        })
    })
}

struct HttpResponseParts {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn parse_http_response(payload: &[u8]) -> Result<HttpResponseParts, String> {
    let mut pos = 0usize;
    let status_line =
        next_line(payload, &mut pos).ok_or_else(|| "empty HTTP response payload".to_string())?;
    let status_str = String::from_utf8_lossy(status_line);
    let mut tokens = status_str.split_ascii_whitespace();
    let proto = tokens.next().unwrap_or("");
    if !proto
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("HTTP/"))
    {
        return Err(format!("invalid HTTP status line: '{status_str}'"));
    }
    let code_str = tokens
        .next()
        .ok_or_else(|| format!("missing HTTP status code in '{status_str}'"))?;
    let status = code_str
        .parse::<u16>()
        .map_err(|_| format!("invalid HTTP status code '{code_str}'"))?;

    let mut headers: Vec<(String, String)> = Vec::new();
    let mut saw_blank = false;
    while let Some(line) = next_line(payload, &mut pos) {
        if line.is_empty() {
            saw_blank = true;
            break;
        }
        if line.starts_with(b" ") || line.starts_with(b"\t") {
            if let Some((_, v)) = headers.last_mut() {
                let cont = String::from_utf8_lossy(line).trim().to_string();
                if !cont.is_empty() {
                    v.push(' ');
                    v.push_str(&cont);
                }
            }
            continue;
        }
        let s = String::from_utf8_lossy(line);
        if let Some((k, v)) = s.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    if !saw_blank {
        return Err("truncated HTTP headers".to_string());
    }

    let body = payload.get(pos..).unwrap_or_default().to_vec();
    Ok(HttpResponseParts {
        status,
        headers,
        body,
    })
}

fn dechunk(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let line = next_line(raw, &mut pos).ok_or_else(|| "truncated chunked body".to_string())?;
        let size_hex = String::from_utf8_lossy(line);
        let size_hex = size_hex.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("invalid chunk size '{size_hex}'"))?;
        if size == 0 {
            return Ok(out);
        }
        let end = pos
            .checked_add(size)
            .ok_or_else(|| "chunk size overflow".to_string())?;
        let chunk = raw
            .get(pos..end)
            .ok_or_else(|| "truncated chunk payload".to_string())?;
        out.extend_from_slice(chunk);
        pos = end;
        if raw.get(pos..pos + 2) == Some(b"\r\n") {
            pos += 2;
        } else if raw.get(pos) == Some(&b'\n') {
            pos += 1;
        } else {
            return Err("missing CRLF after chunk payload".to_string());
        }
    }
}

fn compare_dates(a: &str, b: &str) -> Ordering {
    match (
        chrono::DateTime::parse_from_rfc3339(a.trim()),
        chrono::DateTime::parse_from_rfc3339(b.trim()),
    ) {
        (Ok(da), Ok(db)) => da.cmp(&db),
        _ => match (warc_timestamp(a), warc_timestamp(b)) {
            (Some(ta), Some(tb)) => ta.cmp(&tb),
            _ => a.trim().cmp(b.trim()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn tmp_path(name: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("st-warc-test-{}-{n}-{name}", std::process::id()))
    }

    fn make_record(
        version: &str,
        warc_type: &str,
        url: &str,
        date: &str,
        content_type: &str,
        payload: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        write!(
            out,
            "{version}\r\n\
             WARC-Type: {warc_type}\r\n\
             WARC-Target-URI: {url}\r\n\
             WARC-Date: {date}\r\n\
             Content-Type: {content_type}\r\n\
             Content-Length: {}\r\n\
             \r\n",
            payload.len()
        )
        .unwrap();
        out.extend_from_slice(payload);
        out.extend_from_slice(b"\r\n\r\n");
        out
    }

    fn make_http_response(
        status: u16,
        reason: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        write!(out, "HTTP/1.1 {status} {reason}\r\n").unwrap();
        for (k, v) in headers {
            write!(out, "{k}: {v}\r\n").unwrap();
        }
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(body);
        out
    }

    fn gzip_bytes(raw: &[u8]) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(raw).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn reads_plain_warc() {
        let path = tmp_path("plain.warc");
        let p1 = make_http_response(
            200,
            "OK",
            &[("Content-Type", "text/html; charset=utf-8")],
            b"<html><title>A</title></html>",
        );
        let p2 = make_http_response(
            404,
            "Not Found",
            &[("Content-Type", "text/plain")],
            b"missing",
        );
        let mut data = Vec::new();
        data.extend_from_slice(&make_record(
            "WARC/1.0",
            "response",
            "https://example.com/a",
            "2024-03-15T10:20:30Z",
            "application/http; msgtype=response",
            &p1,
        ));
        data.extend_from_slice(&make_record(
            "WARC/1.1",
            "response",
            "https://example.com/b",
            "2024-03-15T10:21:00Z",
            "application/http; msgtype=response",
            &p2,
        ));
        std::fs::write(&path, &data).unwrap();

        let idx = open(&path).unwrap();
        assert_eq!(idx.len(), 2);
        assert!(!idx.is_empty());
        assert_eq!(
            idx.urls(),
            vec!["https://example.com/a", "https://example.com/b"]
        );
        let r1 = idx.get("https://example.com/a").unwrap();
        assert_eq!(r1.status, 200);
        assert_eq!(r1.date, "2024-03-15T10:20:30Z");
        assert_eq!(r1.body, b"<html><title>A</title></html>");

        let r2 = idx.get("https://example.com/b").unwrap();
        assert_eq!(r2.status, 404);
        assert_eq!(r2.body, b"missing");
        assert!(idx.get("https://example.com/nope").is_none());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reads_per_record_gzip() {
        let path = tmp_path("per_record.warc.gz");
        let r1 = make_record(
            "WARC/1.0",
            "response",
            "https://example.com/one",
            "2024-04-01T00:00:00Z",
            "application/http; msgtype=response",
            &make_http_response(200, "OK", &[("Content-Type", "text/html")], b"one"),
        );
        let r2 = make_record(
            "WARC/1.0",
            "response",
            "https://example.com/two",
            "2024-04-01T00:01:00Z",
            "application/http; msgtype=response",
            &make_http_response(200, "OK", &[("Content-Type", "text/html")], b"two"),
        );
        let mut gz = Vec::new();
        gz.extend_from_slice(&gzip_bytes(&r1));
        gz.extend_from_slice(&gzip_bytes(&r2));
        std::fs::write(&path, &gz).unwrap();

        let idx = open(&path).unwrap();
        assert_eq!(idx.len(), 2);
        assert_eq!(idx.get("https://example.com/one").unwrap().body, b"one");
        assert_eq!(idx.get("https://example.com/two").unwrap().body, b"two");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn reads_single_stream_gzip() {
        let path = tmp_path("single_stream.warc.gz");
        let mut raw = Vec::new();
        raw.extend_from_slice(&make_record(
            "WARC/1.0",
            "response",
            "https://example.com/first",
            "2024-04-01T00:00:00Z",
            "application/http; msgtype=response",
            &make_http_response(200, "OK", &[("Content-Type", "text/html")], b"first"),
        ));
        raw.extend_from_slice(&make_record(
            "WARC/1.0",
            "response",
            "https://example.com/second",
            "2024-04-01T00:01:00Z",
            "application/http; msgtype=response",
            &make_http_response(200, "OK", &[("Content-Type", "text/html")], b"second"),
        ));
        std::fs::write(&path, gzip_bytes(&raw)).unwrap();

        let idx = open(&path).unwrap();
        assert_eq!(idx.len(), 2);
        assert_eq!(idx.get("https://example.com/first").unwrap().body, b"first");
        assert_eq!(
            idx.get("https://example.com/second").unwrap().body,
            b"second"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn chunked_body_is_decoded() {
        let chunked = b"5\r\nHello\r\n7;ext=1\r\n, world\r\n0\r\n\r\n";
        let payload = make_http_response(
            200,
            "OK",
            &[
                ("Content-Type", "text/html"),
                ("Transfer-Encoding", "chunked"),
            ],
            chunked,
        );
        let rec_bytes = make_record(
            "WARC/1.0",
            "response",
            "https://example.com/chunked",
            "2024-05-01T12:00:00Z",
            "application/http; msgtype=response",
            &payload,
        );
        let rec = parse_record(&rec_bytes).unwrap();
        assert_eq!(rec.status, 200);
        assert_eq!(rec.body, b"Hello, world");
    }

    #[test]
    fn last_capture_wins() {
        let path = tmp_path("dups.warc");
        let mut data = Vec::new();
        // Put newer date first and older date second, plus an even newer third capture,
        // to prove selection uses WARC-Date rather than raw file order.
        data.extend_from_slice(&make_record(
            "WARC/1.0",
            "response",
            "https://example.com/page",
            "2024-06-01T00:00:00Z",
            "application/http; msgtype=response",
            &make_http_response(200, "OK", &[], b"middle"),
        ));
        data.extend_from_slice(&make_record(
            "WARC/1.0",
            "response",
            "https://example.com/other",
            "2024-01-01T00:00:00Z",
            "application/http; msgtype=response",
            &make_http_response(200, "OK", &[], b"other"),
        ));
        data.extend_from_slice(&make_record(
            "WARC/1.0",
            "response",
            "https://example.com/page",
            "2024-02-01T00:00:00Z",
            "application/http; msgtype=response",
            &make_http_response(200, "OK", &[], b"oldest"),
        ));
        data.extend_from_slice(&make_record(
            "WARC/1.0",
            "response",
            "https://example.com/page",
            "2024-09-01T00:00:00Z",
            "application/http; msgtype=response",
            &make_http_response(200, "OK", &[], b"newest"),
        ));
        std::fs::write(&path, &data).unwrap();

        let idx = open(&path).unwrap();
        assert_eq!(idx.len(), 2);
        assert_eq!(
            idx.urls(),
            vec!["https://example.com/page", "https://example.com/other"]
        );
        let got = idx.get("https://example.com/page").unwrap();
        assert_eq!(got.date, "2024-09-01T00:00:00Z");
        assert_eq!(got.body, b"newest");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn ignores_request_and_metadata() {
        let path = tmp_path("filter.warc");
        let mut data = Vec::new();
        data.extend_from_slice(&make_record(
            "WARC/1.0",
            "warcinfo",
            "https://example.com/",
            "2024-01-01T00:00:00Z",
            "application/warc-fields",
            b"software: test\r\n",
        ));
        data.extend_from_slice(&make_record(
            "WARC/1.0",
            "request",
            "https://example.com/req",
            "2024-01-01T00:00:01Z",
            "application/http; msgtype=request",
            b"GET /req HTTP/1.1\r\nHost: example.com\r\n\r\n",
        ));
        data.extend_from_slice(&make_record(
            "WARC/1.0",
            "metadata",
            "https://example.com/meta",
            "2024-01-01T00:00:02Z",
            "application/warc-fields",
            b"fetchTimeMs: 12\r\n",
        ));
        data.extend_from_slice(&make_record(
            "WARC/1.0",
            "response",
            "https://example.com/keep",
            "2024-01-01T00:00:03Z",
            "application/http; msgtype=response",
            &make_http_response(200, "OK", &[], b"kept"),
        ));
        std::fs::write(&path, &data).unwrap();

        let idx = open(&path).unwrap();
        assert_eq!(idx.len(), 1);
        assert_eq!(idx.urls(), vec!["https://example.com/keep"]);
        assert!(idx.get("https://example.com/req").is_none());
        assert!(idx.get("https://example.com/meta").is_none());
        assert_eq!(idx.skipped_malformed(), 0);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn bad_record_is_skipped_not_fatal() {
        let path = tmp_path("truncated.warc");
        let mut data = Vec::new();
        data.extend_from_slice(&make_record(
            "WARC/1.0",
            "response",
            "https://example.com/ok",
            "2024-01-01T00:00:00Z",
            "application/http; msgtype=response",
            &make_http_response(200, "OK", &[], b"good"),
        ));
        // Truncated final record: claims 500 bytes, only 10 bytes present.
        data.extend_from_slice(
            b"WARC/1.0\r\n\
              WARC-Type: response\r\n\
              WARC-Target-URI: https://example.com/trunc\r\n\
              WARC-Date: 2024-01-01T00:00:01Z\r\n\
              Content-Type: application/http; msgtype=response\r\n\
              Content-Length: 500\r\n\
              \r\n\
              HTTP/1.1 2",
        );
        std::fs::write(&path, &data).unwrap();

        let idx = open(&path).unwrap();
        assert_eq!(idx.len(), 1);
        assert_eq!(idx.urls(), vec!["https://example.com/ok"]);
        assert_eq!(idx.skipped_malformed(), 1);
        assert_eq!(idx.get("https://example.com/ok").unwrap().body, b"good");
        assert!(idx.get("https://example.com/trunc").is_none());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn gz_member_offsets_work() {
        let path = tmp_path("members.warc.gz");
        let m1 = gzip_bytes(&make_record(
            "WARC/1.0",
            "request",
            "https://example.com/a",
            "2024-07-01T00:00:00Z",
            "application/http; msgtype=request",
            b"GET /a HTTP/1.1\r\nHost: example.com\r\n\r\n",
        ));
        let m2 = gzip_bytes(&make_record(
            "WARC/1.0",
            "response",
            "https://example.com/a",
            "2024-07-01T00:00:01Z",
            "application/http; msgtype=response",
            &make_http_response(200, "OK", &[("Content-Type", "text/html")], b"alpha"),
        ));
        let m3 = gzip_bytes(&make_record(
            "WARC/1.0",
            "response",
            "https://example.com/b",
            "2024-07-01T00:00:02Z",
            "application/http; msgtype=response",
            &make_http_response(201, "Created", &[("Content-Type", "text/plain")], b"beta"),
        ));
        let m1_len = m1.len() as u64;
        let m2_len = m2.len() as u64;
        let mut combined = Vec::new();
        combined.extend_from_slice(&m1);
        combined.extend_from_slice(&m2);
        combined.extend_from_slice(&m3);
        std::fs::write(&path, &combined).unwrap();

        let idx = open(&path).unwrap();
        assert_eq!(idx.len(), 2);
        assert_eq!(idx.entries["https://example.com/a"][0].file_offset, m1_len);
        assert_eq!(idx.entries["https://example.com/a"][0].inner_offset, 0);
        assert_eq!(
            idx.entries["https://example.com/b"][0].file_offset,
            m1_len + m2_len
        );
        assert_eq!(idx.entries["https://example.com/b"][0].inner_offset, 0);

        let rb = idx.get("https://example.com/b").unwrap();
        assert_eq!(rb.status, 201);
        assert_eq!(rb.body, b"beta");
        let ra = idx.get("https://example.com/a").unwrap();
        assert_eq!(ra.status, 200);
        assert_eq!(ra.body, b"alpha");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn warc_backend_sets_synthetic_headers() {
        let path = tmp_path("backend.warc");
        let rec = make_record(
            "WARC/1.1",
            "response",
            "https://example.com/page",
            "2024-08-10T14:30:45+02:00",
            "application/http; msgtype=response",
            &make_http_response(200, "OK", &[("Content-Type", "text/html")], b"hi"),
        );
        std::fs::write(&path, &rec).unwrap();
        let backend = WarcBackend::new(open(&path).unwrap());
        assert_eq!(backend.name(), "warc");

        let resp = backend
            .fetch(&FetchRequest::get("https://example.com/page"))
            .unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.header(SOURCE_HEADER), Some("warc"));
        assert_eq!(
            resp.header(ARCHIVE_TIMESTAMP_HEADER),
            Some("20240810123045")
        );
        assert_eq!(resp.body, b"hi");

        let missing = backend
            .fetch(&FetchRequest::get("https://example.com/missing"))
            .unwrap();
        assert_eq!(missing.status, 404);
        assert_eq!(missing.reason, "Not in the saved pages");
        assert_eq!(missing.header(SOURCE_HEADER), Some("warc"));

        let _ = std::fs::remove_file(&path);
    }
}
