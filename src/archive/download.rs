//! Resumable Wayback Machine mirror download engine.

use crate::archive::cdx::{
    dedupe_by_digest, nearest_at, newest_per_url, Capture, CdxClient, CdxQuery, MatchType,
    StatusFilter,
};
use crate::archive::pace::ArchivePacers;
use crate::archive::paths::{conflict_path, local_path};
use crate::archive::wayback::fetch_capture;
use crate::archive::ArchiveError;
use crate::migrate::csv_records;
use crate::report::csv_row;
use regex::Regex;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const STATE_FILE: &str = ".wayback-state.json";
const DONE_FILE: &str = ".wayback-done.txt";
const CAPTURES_FILE: &str = "captures.csv";
const INDEX_FILE: &str = "index.csv";
const RUN_FILE: &str = "run.json";
const CAPTURE_LIMIT: usize = 100 * 1024 * 1024;
const CDX_PAGE_SIZE: usize = 5000;
const MISMATCH_MSG: &str =
    "This folder holds a download with other settings. Use --reset to start again, or choose another --dir.";

/// Options controlling a [`run`] of the Wayback download engine.
#[derive(Clone, Debug)]
pub struct DownloadOptions {
    /// Target URL, prefix, host or domain pattern.
    pub url: String,
    /// Output directory for the local mirror and metadata files.
    pub dir: PathBuf,
    /// CDX URL match scope (default: [`MatchType::Prefix`]).
    pub match_type: MatchType,
    /// Inclusive start timestamp (1 to 14 digits).
    pub from: Option<String>,
    /// Inclusive end timestamp (1 to 14 digits).
    pub to: Option<String>,
    /// Snapshot target timestamp (1 to 14 digits); picks the newest capture at or before `at`.
    pub at: Option<String>,
    /// Download every HTTP status (including redirects and errors) and keep 0-byte bodies.
    pub all_statuses: bool,
    /// Download every timestamp instead of one per URL, prefixed by `<timestamp>/`.
    pub all_timestamps: bool,
    /// Keep consecutive captures with identical content digests when `all_timestamps` is set.
    pub keep_duplicates: bool,
    /// Keep only captures whose `original` URL matches at least one of these regexes.
    pub only: Vec<Regex>,
    /// Drop any capture whose `original` URL matches any of these regexes.
    pub exclude: Vec<Regex>,
    /// Maximum number of selected captures to download.
    pub limit: Option<usize>,
    /// Fetch archive-rewritten files (`if_`) instead of raw originals (`id_`).
    pub rewritten: bool,
    /// Retries on transient 5xx or network errors (default: 3).
    pub retries: u32,
    /// Extra pause after each capture fetch (default: 0).
    pub delay: Duration,
    /// Concurrent capture readers (1 or 2; default: 1).
    pub readers: usize,
    /// Keep `.wayback-state.json` and `.wayback-done.txt` even after a clean run.
    pub keep_state: bool,
    /// Delete existing state files before starting.
    pub reset: bool,
    /// Query CDX and report counts without writing any files.
    pub dry_run: bool,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            url: String::new(),
            dir: PathBuf::from("wayback-download"),
            match_type: MatchType::Prefix,
            from: None,
            to: None,
            at: None,
            all_statuses: false,
            all_timestamps: false,
            keep_duplicates: false,
            only: Vec::new(),
            exclude: Vec::new(),
            limit: None,
            rewritten: false,
            retries: 3,
            delay: Duration::ZERO,
            readers: 1,
            keep_state: false,
            reset: false,
            dry_run: false,
        }
    }
}

/// Counts and byte total returned by [`run`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DownloadSummary {
    /// CDX capture rows matching `--only` and `--exclude`.
    pub listed: usize,
    /// Captures selected after newest/`--at`/dedupe/`--limit`.
    pub selected: usize,
    /// Captures fetched and saved during this run.
    pub downloaded: usize,
    /// Selected captures skipped because they were already in `.wayback-done.txt`.
    pub skipped_done: usize,
    /// Selected captures that failed during this run.
    pub failed: usize,
    /// Total decompressed bytes written during this run.
    pub bytes: u64,
}

/// Errors returned by [`run`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadError {
    /// Archive CDX or capture request failed (including rate limits and cancellation).
    Archive(ArchiveError),
    /// Local filesystem read or write error.
    Io(String),
    /// Existing download state does not match or could not be parsed.
    State(String),
    /// Invalid combination or format of [`DownloadOptions`].
    Options(String),
}

impl DownloadError {
    /// Process exit code corresponding to this error.
    pub fn exit_code(&self) -> i32 {
        match self {
            DownloadError::Archive(e) => e.exit_code(),
            DownloadError::Io(_) | DownloadError::State(_) | DownloadError::Options(_) => 1,
        }
    }
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DownloadError::Archive(e) => write!(f, "{e}"),
            DownloadError::Io(msg) => write!(f, "{msg}"),
            DownloadError::State(msg) => write!(f, "{msg}"),
            DownloadError::Options(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for DownloadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            DownloadError::Archive(e) => Some(e),
            _ => None,
        }
    }
}

impl From<ArchiveError> for DownloadError {
    fn from(e: ArchiveError) -> Self {
        DownloadError::Archive(e)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SelectionOptions {
    url: String,
    #[serde(rename = "match")]
    match_type: String,
    from: Option<String>,
    to: Option<String>,
    at: Option<String>,
    all_statuses: bool,
    all_timestamps: bool,
    keep_duplicates: bool,
    only: Vec<String>,
    exclude: Vec<String>,
    rewritten: bool,
}

impl SelectionOptions {
    fn from_opts(opts: &DownloadOptions) -> Self {
        Self {
            url: opts.url.clone(),
            match_type: opts.match_type.as_str().to_string(),
            from: opts.from.clone(),
            to: opts.to.clone(),
            at: opts.at.clone(),
            all_statuses: opts.all_statuses,
            all_timestamps: opts.all_timestamps,
            keep_duplicates: opts.keep_duplicates,
            only: opts.only.iter().map(|r| r.as_str().to_string()).collect(),
            exclude: opts
                .exclude
                .iter()
                .map(|r| r.as_str().to_string())
                .collect(),
            rewritten: opts.rewritten,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DownloadState {
    #[serde(flatten)]
    options: SelectionOptions,
    cdx_resume_key: Option<String>,
    listing_done: bool,
}

/// Download a site or URL prefix from the Wayback Machine into `opts.dir`.
///
/// Resumable via `.wayback-state.json`, `.wayback-done.txt` and `captures.csv`.
/// Writes an offline-store-compatible `index.csv` alongside the mirror files.
pub fn run(
    opts: &DownloadOptions,
    client: Client,
    pacers: Arc<ArchivePacers>,
    stop: Arc<AtomicBool>,
    base: &str,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<DownloadSummary, DownloadError> {
    validate_options(opts)?;
    let base = base.trim().trim_end_matches('/');

    if opts.dry_run {
        return run_dry(opts, client, pacers, stop, base, progress);
    }

    let started_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let state_path = opts.dir.join(STATE_FILE);
    let done_path = opts.dir.join(DONE_FILE);
    let captures_path = opts.dir.join(CAPTURES_FILE);
    let index_path = opts.dir.join(INDEX_FILE);

    if opts.reset {
        for p in [&state_path, &done_path, &captures_path] {
            remove_if_exists(p)?;
        }
    }

    fs::create_dir_all(&opts.dir)
        .map_err(|e| DownloadError::Io(format!("could not create {}: {e}", opts.dir.display())))?;

    let desired = SelectionOptions::from_opts(opts);
    let mut state = load_or_init_state(&state_path, &desired)?;

    if !state.listing_done {
        list_into_csv(
            opts,
            &client,
            &pacers,
            &stop,
            base,
            &captures_path,
            &state_path,
            &mut state,
            progress,
        )?;
    }

    let all_rows = read_captures_csv(&captures_path)?;
    let listed = all_rows.len();
    let selected = select_captures(opts, all_rows);
    let selected_count = selected.len();

    let done_set = read_done_set(&done_path)?;
    let mut to_fetch = Vec::with_capacity(selected.len());
    let mut skipped_done = 0usize;
    for cap in selected {
        if done_set.contains(&(cap.timestamp.clone(), cap.original.clone())) {
            skipped_done += 1;
        } else {
            to_fetch.push(cap);
        }
    }

    let done_file = open_append(&done_path)?;
    let index_file = open_index_append(&index_path)?;
    let records = Mutex::new(RecordWriters {
        done: BufWriter::new(done_file),
        index: BufWriter::new(index_file),
        last_progress: Instant::now() - Duration::from_secs(2),
    });

    let total_to_fetch = to_fetch.len();
    let cursor = AtomicUsize::new(0);
    let downloaded = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);
    let total_bytes = AtomicU64::new(0);
    let rate_limited = AtomicBool::new(false);
    let fatal_io: Mutex<Option<String>> = Mutex::new(None);

    if total_to_fetch > 0 {
        let workers = opts.readers.clamp(1, 2).min(total_to_fetch);
        let modifier = if opts.rewritten { "if_" } else { "id_" };
        let ts_prefix = opts.all_timestamps;

        thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| loop {
                    if stop.load(Ordering::Relaxed)
                        || rate_limited.load(Ordering::Relaxed)
                        || fatal_io.lock().unwrap_or_else(|e| e.into_inner()).is_some()
                    {
                        break;
                    }
                    let idx = cursor.fetch_add(1, Ordering::Relaxed);
                    if idx >= total_to_fetch {
                        break;
                    }
                    let cap = &to_fetch[idx];
                    let archive_url =
                        format!("{base}/web/{}{}/{}", cap.timestamp, modifier, cap.original);

                    let raw = match fetch_capture(
                        &client,
                        &pacers,
                        &stop,
                        base,
                        &archive_url,
                        CAPTURE_LIMIT,
                        opts.retries,
                    ) {
                        Ok(r) => r,
                        Err(ArchiveError::RateLimited) => {
                            rate_limited.store(true, Ordering::Relaxed);
                            break;
                        }
                        Err(ArchiveError::Stopped) => break,
                        Err(e) => {
                            failed.fetch_add(1, Ordering::Relaxed);
                            progress(&format!("failed {}: {e}", cap.original));
                            pause_after_capture(opts.delay, &stop, &rate_limited);
                            continue;
                        }
                    };

                    let acceptable = if opts.all_statuses {
                        true
                    } else {
                        raw.status == 200 && !raw.body.is_empty()
                    };
                    if !acceptable {
                        failed.fetch_add(1, Ordering::Relaxed);
                        let reason = if raw.status != 200 {
                            format!("HTTP {}", raw.status)
                        } else {
                            "empty body".to_string()
                        };
                        progress(&format!("failed {}: {reason}", cap.original));
                        pause_after_capture(opts.delay, &stop, &rate_limited);
                        continue;
                    }

                    let ts_arg = if ts_prefix {
                        Some(cap.timestamp.as_str())
                    } else {
                        None
                    };
                    let rel = local_path(&cap.original, ts_arg, &cap.mimetype);
                    let fallback =
                        conflict_path(&cap.original, &cap.timestamp, ts_prefix, &cap.mimetype);
                    let written_rel =
                        match write_capture_file(&opts.dir, &rel, &fallback, &raw.body) {
                            Ok(p) => p,
                            Err(e) => {
                                *fatal_io.lock().unwrap_or_else(|e| e.into_inner()) =
                                    Some(format!(
                                        "could not write {}: {e}",
                                        opts.dir.join(&rel).display()
                                    ));
                                break;
                            }
                        };

                    let rel_slash = written_rel.to_string_lossy().replace('\\', "/");
                    let content_type = raw
                        .headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                        .map(|(_, v)| v.as_str())
                        .filter(|v| !v.is_empty())
                        .unwrap_or_else(|| {
                            if cap.mimetype.is_empty() || cap.mimetype == "-" {
                                ""
                            } else {
                                cap.mimetype.as_str()
                            }
                        });
                    let fetched_at =
                        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                    let body_len = raw.body.len() as u64;
                    let body_sha = sha256_full(&raw.body);
                    let idx_line = csv_row(&[
                        &cap.original,
                        &cap.original,
                        &raw.status.to_string(),
                        content_type,
                        &fetched_at,
                        &body_len.to_string(),
                        &body_sha,
                        &rel_slash,
                        &cap.timestamp,
                    ]);
                    let done_line = format!("{} {}\n", cap.timestamp, cap.original);

                    {
                        let mut guard = records.lock().unwrap_or_else(|e| e.into_inner());
                        if let Err(e) = guard
                            .done
                            .write_all(done_line.as_bytes())
                            .and_then(|()| guard.done.flush())
                        {
                            *fatal_io.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(format!("could not write {}: {e}", done_path.display()));
                            break;
                        }
                        if let Err(e) = guard
                            .index
                            .write_all(idx_line.as_bytes())
                            .and_then(|()| guard.index.flush())
                        {
                            *fatal_io.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(format!("could not write {}: {e}", index_path.display()));
                            break;
                        }
                        let dl_now = downloaded.fetch_add(1, Ordering::Relaxed) + 1;
                        total_bytes.fetch_add(body_len, Ordering::Relaxed);
                        if guard.last_progress.elapsed() >= Duration::from_secs(1) {
                            let f_now = failed.load(Ordering::Relaxed);
                            progress(&format!(
                                "Downloaded {dl_now} of {total_to_fetch} ({f_now} failed)"
                            ));
                            guard.last_progress = Instant::now();
                        }
                    }

                    pause_after_capture(opts.delay, &stop, &rate_limited);
                });
            }
        });
    }

    {
        let mut guard = records.lock().unwrap_or_else(|e| e.into_inner());
        let _ = guard.done.flush();
        let _ = guard.index.flush();
    }

    if let Some(msg) = fatal_io.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(DownloadError::Io(msg));
    }
    if rate_limited.load(Ordering::Relaxed) {
        return Err(DownloadError::Archive(ArchiveError::RateLimited));
    }
    if stop.load(Ordering::Relaxed) {
        return Err(DownloadError::Archive(ArchiveError::Stopped));
    }

    let summary = DownloadSummary {
        listed,
        selected: selected_count,
        downloaded: downloaded.load(Ordering::Relaxed),
        skipped_done,
        failed: failed.load(Ordering::Relaxed),
        bytes: total_bytes.load(Ordering::Relaxed),
    };

    if total_to_fetch > 0 {
        progress(&format!(
            "Downloaded {} of {} ({} failed)",
            summary.downloaded, total_to_fetch, summary.failed
        ));
    }

    let finished_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    write_run_json(opts, &started_at, &finished_at, &summary)?;

    if summary.failed == 0 && !opts.keep_state {
        remove_if_exists(&state_path)?;
        remove_if_exists(&done_path)?;
    }

    Ok(summary)
}

fn validate_options(opts: &DownloadOptions) -> Result<(), DownloadError> {
    if opts.url.trim().is_empty() {
        return Err(DownloadError::Options("download requires a URL".into()));
    }
    if opts.at.is_some() && opts.all_timestamps {
        return Err(DownloadError::Options(
            "--at and --all-timestamps cannot be used together".into(),
        ));
    }
    for (flag, val) in [
        ("--from", &opts.from),
        ("--to", &opts.to),
        ("--at", &opts.at),
    ] {
        if let Some(ts) = val {
            let t = ts.trim();
            if t.is_empty() || t.len() > 14 || !t.bytes().all(|b| b.is_ascii_digit()) {
                return Err(DownloadError::Options(format!(
                    "{flag} must be 1 to 14 digits (got '{ts}')"
                )));
            }
        }
    }
    Ok(())
}

fn run_dry(
    opts: &DownloadOptions,
    client: Client,
    pacers: Arc<ArchivePacers>,
    stop: Arc<AtomicBool>,
    base: &str,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<DownloadSummary, DownloadError> {
    let cdx = CdxClient::new(client, pacers.cdx.clone(), stop).with_base(base);
    let q = build_query(opts, None);
    let mut rows = Vec::new();
    let mut page_num = 0usize;
    cdx.query(&q, &mut |page| {
        page_num += 1;
        for c in page {
            if matches_filters(opts, &c.original) {
                rows.push(c.clone());
            }
        }
        progress(&format!("CDX page {page_num}, {} rows matched", rows.len()));
        true
    })?;
    let listed = rows.len();
    let selected = select_captures(opts, rows);
    let selected_count = selected.len();
    let total_cdx_bytes: u64 = selected.iter().filter_map(|c| c.length).sum();
    progress(&format!(
        "Dry run: {listed} listed, {selected_count} selected ({total_cdx_bytes} bytes in CDX)"
    ));
    Ok(DownloadSummary {
        listed,
        selected: selected_count,
        downloaded: 0,
        skipped_done: 0,
        failed: 0,
        bytes: 0,
    })
}

fn pad9(ts: &str) -> String {
    let mut out = String::with_capacity(14);
    for ch in ts.trim().chars().take(14) {
        out.push(ch);
    }
    while out.len() < 14 {
        out.push('9');
    }
    out
}

fn build_query(opts: &DownloadOptions, resume_key: Option<String>) -> CdxQuery {
    let mut q = CdxQuery::new(opts.url.clone());
    q.match_type = opts.match_type;
    q.from = opts.from.clone();
    q.to = match (&opts.at, &opts.to) {
        (Some(at), Some(to)) => Some(pad9(at).min(pad9(to))),
        (Some(at), None) => Some(pad9(at)),
        (None, Some(to)) => Some(to.clone()),
        (None, None) => None,
    };
    q.statuses = if opts.all_statuses {
        StatusFilter::All
    } else {
        StatusFilter::Ok200
    };
    q.page_size = CDX_PAGE_SIZE;
    q.resume_key = resume_key;
    q
}

fn matches_filters(opts: &DownloadOptions, original: &str) -> bool {
    if !opts.only.is_empty() && !opts.only.iter().any(|re| re.is_match(original)) {
        return false;
    }
    if opts.exclude.iter().any(|re| re.is_match(original)) {
        return false;
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn list_into_csv(
    opts: &DownloadOptions,
    client: &Client,
    pacers: &Arc<ArchivePacers>,
    stop: &Arc<AtomicBool>,
    base: &str,
    captures_path: &Path,
    state_path: &Path,
    state: &mut DownloadState,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<(), DownloadError> {
    let cdx = CdxClient::new(client.clone(), pacers.cdx.clone(), stop.clone()).with_base(base);
    let q = build_query(opts, state.cdx_resume_key.clone());

    let mut file = open_append(captures_path)?;
    if file
        .metadata()
        .map_err(|e| DownloadError::Io(format!("could not stat {}: {e}", captures_path.display())))?
        .len()
        == 0
    {
        file.write_all(b"timestamp,original,mimetype,status,digest,length\n")
            .map_err(|e| {
                DownloadError::Io(format!("could not write {}: {e}", captures_path.display()))
            })?;
    }

    let mut page_num = 0usize;
    let mut kept = 0usize;
    let mut callback_err: Option<DownloadError> = None;

    let res = cdx.query(&q, &mut |page| {
        page_num += 1;
        for c in page {
            if !matches_filters(opts, &c.original) {
                continue;
            }
            kept += 1;
            let status = c.status.map(|s| s.to_string()).unwrap_or_default();
            let length = c.length.map(|n| n.to_string()).unwrap_or_default();
            let line = csv_row(&[
                &c.timestamp,
                &c.original,
                &c.mimetype,
                &status,
                &c.digest,
                &length,
            ]);
            if let Err(e) = file.write_all(line.as_bytes()) {
                callback_err = Some(DownloadError::Io(format!(
                    "could not write {}: {e}",
                    captures_path.display()
                )));
                return false;
            }
        }
        if let Err(e) = file.flush() {
            callback_err = Some(DownloadError::Io(format!(
                "could not write {}: {e}",
                captures_path.display()
            )));
            return false;
        }
        state.cdx_resume_key = cdx.last_resume_key();
        if let Err(e) = save_state(state_path, state) {
            callback_err = Some(e);
            return false;
        }
        progress(&format!("CDX page {page_num}, {kept} rows"));
        true
    });

    if let Some(e) = callback_err {
        return Err(e);
    }

    match res {
        Ok(_) => {
            state.cdx_resume_key = None;
            state.listing_done = true;
            save_state(state_path, state)?;
            Ok(())
        }
        Err(ArchiveError::RateLimited) => {
            state.cdx_resume_key = cdx.last_resume_key();
            save_state(state_path, state)?;
            Err(DownloadError::Archive(ArchiveError::RateLimited))
        }
        Err(e) => Err(DownloadError::Archive(e)),
    }
}

fn select_captures(opts: &DownloadOptions, rows: Vec<Capture>) -> Vec<Capture> {
    let mut selected = if opts.all_timestamps {
        if opts.keep_duplicates {
            rows
        } else {
            dedupe_by_digest(rows)
        }
    } else if let Some(at) = &opts.at {
        nearest_at(&rows, at)
    } else {
        newest_per_url(&rows)
    };
    selected.sort_by(|a, b| {
        a.original
            .cmp(&b.original)
            .then_with(|| a.timestamp.cmp(&b.timestamp))
    });
    if let Some(limit) = opts.limit {
        selected.truncate(limit);
    }
    selected
}

fn read_captures_csv(path: &Path) -> Result<Vec<Capture>, DownloadError> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(path)
        .map_err(|e| DownloadError::Io(format!("could not read {}: {e}", path.display())))?;
    let mut out = Vec::new();
    for (idx, r) in csv_records(text.trim_start_matches('\u{feff}'))
        .into_iter()
        .enumerate()
    {
        if idx == 0 && r.first().map(|s| s.trim()) == Some("timestamp") {
            continue;
        }
        if r.len() < 6 {
            continue;
        }
        let status = {
            let s = r[3].trim();
            if s.is_empty() || s == "-" {
                None
            } else {
                Some(s.parse::<u16>().map_err(|_| {
                    DownloadError::State(format!("invalid status '{s}' in {}", path.display()))
                })?)
            }
        };
        let length = {
            let l = r[5].trim();
            if l.is_empty() || l == "-" {
                None
            } else {
                Some(l.parse::<u64>().map_err(|_| {
                    DownloadError::State(format!("invalid length '{l}' in {}", path.display()))
                })?)
            }
        };
        let original = r[1].clone();
        out.push(Capture {
            urlkey: original.clone(),
            timestamp: r[0].clone(),
            original,
            mimetype: r[2].clone(),
            status,
            digest: r[4].clone(),
            length,
        });
    }
    Ok(out)
}

fn read_done_set(path: &Path) -> Result<HashSet<(String, String)>, DownloadError> {
    let text = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(e) => {
            return Err(DownloadError::Io(format!(
                "could not read {}: {e}",
                path.display()
            )))
        }
    };
    let mut set = HashSet::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((ts, orig)) = trimmed.split_once(' ') {
            set.insert((ts.to_string(), orig.to_string()));
        }
    }
    Ok(set)
}

fn load_or_init_state(
    path: &Path,
    desired: &SelectionOptions,
) -> Result<DownloadState, DownloadError> {
    if path.exists() {
        let raw = fs::read_to_string(path)
            .map_err(|e| DownloadError::Io(format!("could not read {}: {e}", path.display())))?;
        let state: DownloadState = serde_json::from_str(&raw)
            .map_err(|e| DownloadError::State(format!("invalid {}: {e}", path.display())))?;
        if &state.options != desired {
            return Err(DownloadError::State(MISMATCH_MSG.to_string()));
        }
        return Ok(state);
    }
    let state = DownloadState {
        options: desired.clone(),
        cdx_resume_key: None,
        listing_done: false,
    };
    save_state(path, &state)?;
    Ok(state)
}

fn save_state(path: &Path, state: &DownloadState) -> Result<(), DownloadError> {
    let json = serde_json::to_string_pretty(state)
        .map_err(|e| DownloadError::State(format!("could not serialize state: {e}")))?;
    write_atomic(path, json.as_bytes())
        .map_err(|e| DownloadError::Io(format!("could not write {}: {e}", path.display())))
}

fn open_append(path: &Path) -> Result<File, DownloadError> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| DownloadError::Io(format!("could not open {}: {e}", path.display())))
}

fn open_index_append(path: &Path) -> Result<File, DownloadError> {
    let mut f = open_append(path)?;
    if f.metadata()
        .map_err(|e| DownloadError::Io(format!("could not stat {}: {e}", path.display())))?
        .len()
        == 0
    {
        f.write_all(
            b"url,final_url,status,content_type,fetched_at,bytes,sha256,file,archive_timestamp\n",
        )
        .map_err(|e| DownloadError::Io(format!("could not write {}: {e}", path.display())))?;
    }
    Ok(f)
}

fn write_capture_file(
    dir: &Path,
    rel: &Path,
    fallback_rel: &Path,
    body: &[u8],
) -> io::Result<PathBuf> {
    let target = dir.join(rel);
    match write_atomic(&target, body) {
        Ok(()) => Ok(rel.to_path_buf()),
        Err(first_err) => {
            if rel == fallback_rel {
                return Err(first_err);
            }
            let fallback_target = dir.join(fallback_rel);
            write_atomic(&fallback_target, body)?;
            Ok(fallback_rel.to_path_buf())
        }
    }
}

fn write_atomic(target: &Path, data: &[u8]) -> io::Result<()> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    if target.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "destination is a directory",
        ));
    }
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("capture");
    let tid = format!("{:?}", thread::current().id()).replace(['(', ')'], "");
    let tmp = parent.join(format!("{name}.{tid}.tmp"));
    let write_res = (|| -> io::Result<()> {
        let mut f = BufWriter::new(File::create(&tmp)?);
        f.write_all(data)?;
        f.flush()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn remove_if_exists(path: &Path) -> Result<(), DownloadError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(DownloadError::Io(format!(
            "could not remove {}: {e}",
            path.display()
        ))),
    }
}

fn pause_after_capture(delay: Duration, stop: &AtomicBool, rate_limited: &AtomicBool) {
    if delay.is_zero() {
        return;
    }
    let deadline = Instant::now() + delay;
    loop {
        if stop.load(Ordering::Relaxed) || rate_limited.load(Ordering::Relaxed) {
            break;
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        thread::sleep((deadline - now).min(Duration::from_millis(200)));
    }
}

fn sha256_full(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest.iter() {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn write_run_json(
    opts: &DownloadOptions,
    started_at: &str,
    finished_at: &str,
    summary: &DownloadSummary,
) -> Result<(), DownloadError> {
    let command: Vec<String> = std::env::args().collect();
    let payload = serde_json::json!({
        "unit": "wayback download",
        "shoutingtoad": env!("CARGO_PKG_VERSION"),
        "command": command,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "options": {
            "url": opts.url,
            "dir": opts.dir.display().to_string(),
            "match": opts.match_type.as_str(),
            "from": opts.from,
            "to": opts.to,
            "at": opts.at,
            "all_statuses": opts.all_statuses,
            "all_timestamps": opts.all_timestamps,
            "keep_duplicates": opts.keep_duplicates,
            "only": opts.only.iter().map(|r| r.as_str()).collect::<Vec<_>>(),
            "exclude": opts.exclude.iter().map(|r| r.as_str()).collect::<Vec<_>>(),
            "limit": opts.limit,
            "rewritten": opts.rewritten,
            "retries": opts.retries,
            "delay_ms": opts.delay.as_millis() as u64,
            "readers": opts.readers,
            "keep_state": opts.keep_state,
            "reset": opts.reset,
            "dry_run": opts.dry_run,
        },
        "started": started_at,
        "finished": finished_at,
        "summary": summary,
    });
    let text = serde_json::to_string_pretty(&payload)
        .map_err(|e| DownloadError::Io(format!("could not serialize run.json: {e}")))?;
    let path = opts.dir.join(RUN_FILE);
    write_atomic(&path, text.as_bytes())
        .map_err(|e| DownloadError::Io(format!("could not write {}: {e}", path.display())))
}

struct RecordWriters {
    done: BufWriter<File>,
    index: BufWriter<File>,
    last_progress: Instant,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::archive_client;
    use crate::archive::pace::Pacer;
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    struct MockRoute {
        status: u16,
        headers: Vec<(&'static str, &'static str)>,
        body: String,
    }

    impl MockRoute {
        fn json(body: impl Into<String>) -> Self {
            Self {
                status: 200,
                headers: vec![("Content-Type", "application/json")],
                body: body.into(),
            }
        }

        fn html(body: impl Into<String>) -> Self {
            Self {
                status: 200,
                headers: vec![("X-Archive-Orig-Content-Type", "text/html; charset=utf-8")],
                body: body.into(),
            }
        }

        fn status(code: u16, body: impl Into<String>) -> Self {
            Self {
                status: code,
                headers: vec![("Content-Type", "text/plain")],
                body: body.into(),
            }
        }
    }

    fn start_mock(
        replies: Vec<MockRoute>,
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
        Arc::new(ArchivePacers {
            cdx: Arc::new(
                Pacer::new("cdx", 6000, 6000).with_pause_floor(Duration::from_millis(10)),
            ),
            captures: Arc::new(
                Pacer::new("captures", 6000, 6000).with_pause_floor(Duration::from_millis(10)),
            ),
        })
    }

    fn test_dir(name: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("st-wb-dl-{}-{n}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn base_opts(url: &str, dir: PathBuf) -> DownloadOptions {
        DownloadOptions {
            url: url.to_string(),
            dir,
            ..Default::default()
        }
    }

    #[test]
    fn downloads_newest_per_url() {
        let cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/about","20200101000000","https://example.com/about","text/html","200","D1","100"],
            ["com,example)/about","20230501000000","https://example.com/about","text/html","200","D2","120"]
        ]"#;
        let (base, reqs, handle) = start_mock(vec![
            MockRoute::json(cdx),
            MockRoute::html("<html>newest</html>"),
        ]);
        let dir = test_dir("newest");
        let opts = base_opts("https://example.com/", dir.clone());
        let summary = run(
            &opts,
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            Arc::new(AtomicBool::new(false)),
            &base,
            &|_| {},
        )
        .unwrap();

        assert_eq!(summary.listed, 2);
        assert_eq!(summary.selected, 1);
        assert_eq!(summary.downloaded, 1);
        assert_eq!(summary.failed, 0);
        assert_eq!(
            fs::read_to_string(dir.join("example.com/about/index.html")).unwrap(),
            "<html>newest</html>"
        );
        let idx = fs::read_to_string(dir.join("index.csv")).unwrap();
        assert!(idx.contains(",20230501000000\n"), "{idx}");
        assert!(idx.contains(",example.com/about/index.html,"), "{idx}");
        assert!(!dir.join(STATE_FILE).exists());
        assert!(!dir.join(DONE_FILE).exists());
        let log = reqs.lock().unwrap();
        assert_eq!(log.len(), 2);
        assert!(log[1].contains("/web/20230501000000id_/"), "{}", log[1]);
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_skips_done() {
        let cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/a","20230101000000","https://example.com/a","text/html","200","D1","10"]
        ]"#;
        let (base, reqs, handle) = start_mock(vec![
            MockRoute::json(cdx),
            MockRoute::html("<html>a</html>"),
        ]);
        let dir = test_dir("resume_done");
        let mut opts = base_opts("https://example.com/", dir.clone());
        opts.keep_state = true;
        let client = archive_client("ShoutingToad-Test/1.0", 5);
        let stop = Arc::new(AtomicBool::new(false));

        let s1 = run(
            &opts,
            client.clone(),
            fast_pacers(),
            stop.clone(),
            &base,
            &|_| {},
        )
        .unwrap();
        assert_eq!(s1.downloaded, 1);
        assert!(dir.join(STATE_FILE).is_file());
        assert!(dir.join(DONE_FILE).is_file());

        let s2 = run(&opts, client, fast_pacers(), stop, &base, &|_| {}).unwrap();
        assert_eq!(s2.downloaded, 0);
        assert_eq!(s2.skipped_done, 1);
        assert_eq!(reqs.lock().unwrap().len(), 2);
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn all_timestamps_puts_timestamp_first() {
        let cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/a","20210101000000","https://example.com/a","text/html","200","D1","10"],
            ["com,example)/a","20220101000000","https://example.com/a","text/html","200","D2","10"]
        ]"#;
        let (base, _, handle) = start_mock(vec![
            MockRoute::json(cdx),
            MockRoute::html("v1"),
            MockRoute::html("v2"),
        ]);
        let dir = test_dir("all_ts");
        let mut opts = base_opts("https://example.com/", dir.clone());
        opts.all_timestamps = true;
        let summary = run(
            &opts,
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            Arc::new(AtomicBool::new(false)),
            &base,
            &|_| {},
        )
        .unwrap();

        assert_eq!(summary.selected, 2);
        assert_eq!(summary.downloaded, 2);
        assert_eq!(
            fs::read_to_string(dir.join("20210101000000/example.com/a/index.html")).unwrap(),
            "v1"
        );
        assert_eq!(
            fs::read_to_string(dir.join("20220101000000/example.com/a/index.html")).unwrap(),
            "v2"
        );
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_and_exclude_filter() {
        let cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/blog/a","20230101000000","https://example.com/blog/a","text/html","200","D1","10"],
            ["com,example)/blog/private","20230101000000","https://example.com/blog/private","text/html","200","D2","10"],
            ["com,example)/shop/b","20230101000000","https://example.com/shop/b","text/html","200","D3","10"]
        ]"#;
        let (base, reqs, handle) =
            start_mock(vec![MockRoute::json(cdx), MockRoute::html("blog a")]);
        let dir = test_dir("only_excl");
        let mut opts = base_opts("https://example.com/", dir.clone());
        opts.only = vec![Regex::new("/blog/").unwrap()];
        opts.exclude = vec![Regex::new("private").unwrap()];

        let summary = run(
            &opts,
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            Arc::new(AtomicBool::new(false)),
            &base,
            &|_| {},
        )
        .unwrap();

        assert_eq!(summary.listed, 1);
        assert_eq!(summary.downloaded, 1);
        assert_eq!(reqs.lock().unwrap().len(), 2);
        assert!(dir.join("example.com/blog/a/index.html").is_file());
        assert!(!dir.join("example.com/blog/private/index.html").exists());
        assert!(!dir.join("example.com/shop/b/index.html").exists());
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dry_run_writes_no_files() {
        let cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/a","20230101000000","https://example.com/a","text/html","200","D1","123"],
            ["com,example)/b","20230101000000","https://example.com/b","text/html","200","D2","456"]
        ]"#;
        let (base, reqs, handle) = start_mock(vec![MockRoute::json(cdx)]);
        let dir = test_dir("dry_run");
        let mut opts = base_opts("https://example.com/", dir.clone());
        opts.dry_run = true;

        let msgs = Mutex::new(Vec::new());
        let summary = run(
            &opts,
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            Arc::new(AtomicBool::new(false)),
            &base,
            &|m| msgs.lock().unwrap().push(m.to_string()),
        )
        .unwrap();

        assert_eq!(summary.listed, 2);
        assert_eq!(summary.selected, 2);
        assert_eq!(summary.downloaded, 0);
        assert!(!dir.exists(), "dry_run must not create output directory");
        assert_eq!(reqs.lock().unwrap().len(), 1);
        let joined = msgs.lock().unwrap().join("\n");
        assert!(
            joined.contains("2 listed, 2 selected (579 bytes"),
            "{joined}"
        );
        handle.join().unwrap();
    }

    #[test]
    fn state_mismatch_is_refused() {
        let cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/a","20230101000000","https://example.com/a","text/html","200","D1","10"]
        ]"#;
        let (base, _, handle) = start_mock(vec![MockRoute::json(cdx), MockRoute::html("a")]);
        let dir = test_dir("mismatch");
        let mut opts = base_opts("https://example.com/", dir.clone());
        opts.keep_state = true;
        let client = archive_client("ShoutingToad-Test/1.0", 5);
        let stop = Arc::new(AtomicBool::new(false));
        run(
            &opts,
            client.clone(),
            fast_pacers(),
            stop.clone(),
            &base,
            &|_| {},
        )
        .unwrap();

        opts.all_statuses = true;
        let err = run(&opts, client, fast_pacers(), stop, &base, &|_| {}).unwrap_err();
        assert_eq!(err, DownloadError::State(MISMATCH_MSG.to_string()));
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_starts_over() {
        let cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/a","20230101000000","https://example.com/a","text/html","200","D1","10"]
        ]"#;
        let (base, _, handle) = start_mock(vec![
            MockRoute::json(cdx),
            MockRoute::html("first"),
            MockRoute::json(cdx),
            MockRoute::html("second"),
        ]);
        let dir = test_dir("reset");
        let mut opts = base_opts("https://example.com/", dir.clone());
        opts.keep_state = true;
        let client = archive_client("ShoutingToad-Test/1.0", 5);
        let stop = Arc::new(AtomicBool::new(false));
        run(
            &opts,
            client.clone(),
            fast_pacers(),
            stop.clone(),
            &base,
            &|_| {},
        )
        .unwrap();

        opts.all_statuses = true;
        opts.reset = true;
        let s2 = run(&opts, client, fast_pacers(), stop, &base, &|_| {}).unwrap();
        assert_eq!(s2.downloaded, 1);
        assert_eq!(
            fs::read_to_string(dir.join("example.com/a/index.html")).unwrap(),
            "second"
        );
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_capture_is_not_marked_done() {
        let cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/bad","20230101000000","https://example.com/bad","text/html","200","D1","10"]
        ]"#;
        let (base, reqs, handle) = start_mock(vec![
            MockRoute::json(cdx),
            MockRoute::status(500, "err1"),
            MockRoute::status(500, "err2"),
            MockRoute::status(500, "err3"),
            MockRoute::status(500, "err4"),
        ]);
        let dir = test_dir("failed_cap");
        let opts = base_opts("https://example.com/", dir.clone());
        let summary = run(
            &opts,
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            Arc::new(AtomicBool::new(false)),
            &base,
            &|_| {},
        )
        .unwrap();

        assert_eq!(summary.failed, 1);
        assert_eq!(summary.downloaded, 0);
        assert_eq!(reqs.lock().unwrap().len(), 5);
        assert!(dir.join(STATE_FILE).is_file());
        let done_txt = fs::read_to_string(dir.join(DONE_FILE)).unwrap_or_default();
        assert!(done_txt.trim().is_empty(), "{done_txt}");
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rate_limit_keeps_state() {
        let page1 = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/a","20230101000000","https://example.com/a","text/html","200","D1","10"],
            [],
            ["KEEP_KEY"]
        ]"#;
        let (base, _, handle) = start_mock(vec![
            MockRoute::json(page1),
            MockRoute::status(429, "slow1"),
            MockRoute::status(429, "slow2"),
            MockRoute::status(429, "slow3"),
        ]);
        let dir = test_dir("rate_limit");
        let opts = base_opts("https://example.com/", dir.clone());
        let err = run(
            &opts,
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            Arc::new(AtomicBool::new(false)),
            &base,
            &|_| {},
        )
        .unwrap_err();

        assert_eq!(err, DownloadError::Archive(ArchiveError::RateLimited));
        let state_raw = fs::read_to_string(dir.join(STATE_FILE)).unwrap();
        let state_json: serde_json::Value = serde_json::from_str(&state_raw).unwrap();
        assert_eq!(state_json["cdx_resume_key"], "KEEP_KEY");
        assert_eq!(state_json["listing_done"], false);
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
