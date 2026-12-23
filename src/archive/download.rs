//! Resumable Wayback Machine mirror download engine.

use crate::archive::cdx::{
    dedupe_by_digest, nearest_at, newest_per_url, Capture, CdxClient, CdxQuery, MatchType,
    StatusFilter,
};
use crate::archive::pace::ArchivePacers;
use crate::archive::paths::{conflict_path, host_dir, local_path};
use crate::archive::relink::{
    extract_css_urls, is_safe_rel_path, normalize_key, read_index_rows, relink_dir,
    resolve_candidate, srcset_url_spans,
};
use crate::archive::wayback::{fetch_capture, RawCapture};
use crate::archive::ArchiveError;
use crate::migrate::csv_records;
use crate::report::csv_row;
use regex::Regex;
use reqwest::blocking::Client;
use scraper::{ElementRef, Html};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use url::Url;

const STATE_FILE: &str = ".wayback-state.json";
const DONE_FILE: &str = ".wayback-done.txt";
const CAPTURES_FILE: &str = "captures.csv";
const INDEX_FILE: &str = "index.csv";
const RUN_FILE: &str = "run.json";
const CAPTURE_LIMIT: usize = 100 * 1024 * 1024;
const CDX_PAGE_SIZE: usize = 5000;
/// Rows read first when only one page's newest capture is wanted.
const NEWEST_ROWS: usize = 500;
const DEFAULT_REQUISITES_MAX: usize = 5000;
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
    /// Download same-site CSS, JS, images and icons linked by saved HTML and CSS files.
    pub page_requisites: bool,
    /// Maximum number of page requisites to download (default: 5000).
    pub requisites_max: usize,
    /// Rewrite links in saved HTML and CSS files for offline browsing when no captures failed.
    pub local: bool,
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
            page_requisites: false,
            requisites_max: DEFAULT_REQUISITES_MAX,
            local: false,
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
    /// Same-site page requisites fetched and saved during this run.
    pub requisites: usize,
    /// Page requisites skipped because no status-200 capture was found.
    pub requisites_missing: usize,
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
    let captures_by_url = if opts.page_requisites {
        index_200_captures(&all_rows)
    } else {
        HashMap::new()
    };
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
    let modifier = if opts.rewritten { "if_" } else { "id_" };
    let ts_prefix = opts.all_timestamps;

    if total_to_fetch > 0 {
        let workers = opts.readers.clamp(1, 2).min(total_to_fetch);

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

                    let (_, body_len) = match save_captured_file(
                        &opts.dir,
                        cap,
                        &raw,
                        ts_prefix,
                        &records,
                        &done_path,
                        &index_path,
                    ) {
                        Ok(res) => res,
                        Err(msg) => {
                            *fatal_io.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                            break;
                        }
                    };

                    let dl_now = downloaded.fetch_add(1, Ordering::Relaxed) + 1;
                    total_bytes.fetch_add(body_len, Ordering::Relaxed);
                    let f_now = failed.load(Ordering::Relaxed);
                    records
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .maybe_progress(
                            || format!("Downloaded {dl_now} of {total_to_fetch} ({f_now} failed)"),
                            progress,
                        );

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

    let main_downloaded = downloaded.load(Ordering::Relaxed);
    let mut main_failed = failed.load(Ordering::Relaxed);
    if total_to_fetch > 0 {
        progress(&format!(
            "Downloaded {main_downloaded} of {total_to_fetch} ({main_failed} failed)"
        ));
    }

    let mut requisites = 0usize;
    let mut requisites_missing = 0usize;
    if opts.page_requisites {
        let req_stats = run_page_requisites(
            opts,
            &client,
            &pacers,
            &stop,
            base,
            modifier,
            &captures_by_url,
            &records,
            &done_path,
            &index_path,
            progress,
        )?;
        requisites = req_stats.saved;
        requisites_missing = req_stats.missing;
        main_failed += req_stats.failed;
        total_bytes.fetch_add(req_stats.bytes, Ordering::Relaxed);
    }

    let summary = DownloadSummary {
        listed,
        selected: selected_count,
        downloaded: main_downloaded,
        skipped_done,
        failed: main_failed,
        bytes: total_bytes.load(Ordering::Relaxed),
        requisites,
        requisites_missing,
    };

    if opts.local {
        if summary.failed == 0 {
            let rs = relink_dir(&opts.dir).map_err(DownloadError::Io)?;
            progress(&format!(
                "Rewrote {} links in {} files.",
                rs.links_changed, rs.rewritten
            ));
        } else {
            progress(
                "Not rewriting links: some captures failed. Run the same command again, then use wayback relink.",
            );
        }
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
    if let Some(newest) = newest_rows(opts, &cdx)? {
        rows = newest;
    } else {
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
    }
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
        requisites: 0,
        requisites_missing: 0,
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

/// `--exact` without `--all-timestamps` wants one capture of one page. The archive files http,
/// https, www, ports and logins (`user@host`) under that same page.
fn one_page(opts: &DownloadOptions) -> bool {
    opts.match_type == MatchType::Exact && !opts.all_timestamps
}

fn has_login(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| !u.username().is_empty() || u.password().is_some())
}

/// For one page, the newest rows are enough: a popular homepage has tens of thousands a year.
/// `None` when they do not settle it (every one filtered out) and the full listing is needed.
fn newest_rows(
    opts: &DownloadOptions,
    cdx: &CdxClient,
) -> Result<Option<Vec<Capture>>, DownloadError> {
    if !one_page(opts) {
        return Ok(None);
    }
    let mut q = build_query(opts, None);
    q.newest = true;
    q.page_size = NEWEST_ROWS;
    q.max_rows = Some(NEWEST_ROWS);
    let mut rows = cdx.captures(&q).map_err(DownloadError::Archive)?;
    let all = rows.len() < NEWEST_ROWS;
    rows.retain(|c| matches_filters(opts, &c.original));
    Ok((all || !rows.is_empty()).then_some(rows))
}

fn capture_line(c: &Capture) -> String {
    let status = c.status.map(|s| s.to_string()).unwrap_or_default();
    let length = c.length.map(|n| n.to_string()).unwrap_or_default();
    csv_row(&[
        &c.timestamp,
        &c.original,
        &c.mimetype,
        &status,
        &c.digest,
        &length,
    ])
}

fn matches_filters(opts: &DownloadOptions, original: &str) -> bool {
    if !opts.only.is_empty() && !opts.only.iter().any(|re| re.is_match(original)) {
        return false;
    }
    if opts.exclude.iter().any(|re| re.is_match(original)) {
        return false;
    }
    !one_page(opts) || !has_login(original) || has_login(&opts.url)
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

    if state.cdx_resume_key.is_none() {
        if let Some(rows) = newest_rows(opts, &cdx)? {
            let text: String = rows.iter().map(capture_line).collect();
            file.write_all(text.as_bytes()).map_err(|e| {
                DownloadError::Io(format!("could not write {}: {e}", captures_path.display()))
            })?;
            progress(&format!("CDX: newest {} rows", rows.len()));
            state.listing_done = true;
            return save_state(state_path, state);
        }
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
            if let Err(e) = file.write_all(capture_line(c).as_bytes()) {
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
    if one_page(opts) {
        let newest = selected
            .into_iter()
            .max_by(|a, b| a.timestamp.cmp(&b.timestamp));
        selected = newest.into_iter().collect();
    }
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

pub(crate) fn write_atomic(target: &Path, data: &[u8]) -> io::Result<()> {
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
            "page_requisites": opts.page_requisites,
            "requisites_max": opts.requisites_max,
            "local": opts.local,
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

impl RecordWriters {
    fn maybe_progress(&mut self, msg: impl FnOnce() -> String, progress: &(dyn Fn(&str) + Sync)) {
        if self.last_progress.elapsed() >= Duration::from_secs(1) {
            progress(&msg());
            self.last_progress = Instant::now();
        }
    }
}

fn content_type_of<'a>(headers: &'a [(String, String)], fallback_mime: &'a str) -> &'a str {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            if fallback_mime.is_empty() || fallback_mime == "-" {
                ""
            } else {
                fallback_mime
            }
        })
}

fn save_captured_file(
    dir: &Path,
    cap: &Capture,
    raw: &RawCapture,
    ts_prefix: bool,
    records: &Mutex<RecordWriters>,
    done_path: &Path,
    index_path: &Path,
) -> Result<(PathBuf, u64), String> {
    let ts_arg = if ts_prefix {
        Some(cap.timestamp.as_str())
    } else {
        None
    };
    let rel = local_path(&cap.original, ts_arg, &cap.mimetype);
    let fallback = conflict_path(&cap.original, &cap.timestamp, ts_prefix, &cap.mimetype);
    let written_rel = write_capture_file(dir, &rel, &fallback, &raw.body)
        .map_err(|e| format!("could not write {}: {e}", dir.join(&rel).display()))?;

    let rel_slash = written_rel.to_string_lossy().replace('\\', "/");
    let content_type = content_type_of(&raw.headers, &cap.mimetype);
    let fetched_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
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

    let mut guard = records.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .done
        .write_all(done_line.as_bytes())
        .and_then(|()| guard.done.flush())
        .map_err(|e| format!("could not write {}: {e}", done_path.display()))?;
    guard
        .index
        .write_all(idx_line.as_bytes())
        .and_then(|()| guard.index.flush())
        .map_err(|e| format!("could not write {}: {e}", index_path.display()))?;
    Ok((written_rel, body_len))
}

#[derive(Default)]
struct RequisiteStats {
    saved: usize,
    missing: usize,
    failed: usize,
    bytes: u64,
}

#[derive(Clone)]
struct ReqJob {
    url: String,
    page_ts: String,
    next_css_depth: usize,
}

struct SameSite {
    start_reg_host: String,
    mirror_hosts: HashSet<String>,
}

impl SameSite {
    fn from_download(
        start_url: &str,
        dir: &Path,
        all_timestamps: bool,
        index_rows: &[crate::archive::relink::IndexRow],
    ) -> Self {
        let start_reg_host = registrable_host_from_url(start_url);
        let mut mirror_hosts = HashSet::new();
        for row in index_rows {
            if let Ok(u) = Url::parse(row.url.trim()) {
                if let Some(h) = u.host_str().filter(|h| !h.is_empty()) {
                    mirror_hosts.insert(h.to_ascii_lowercase());
                    mirror_hosts.insert(host_dir(u.as_str()).to_ascii_lowercase());
                }
            }
        }
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !ft.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if name.starts_with('.') {
                    continue;
                }
                if all_timestamps && name.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(sub_entries) = fs::read_dir(entry.path()) {
                        for sub in sub_entries.flatten() {
                            if sub.file_type().is_ok_and(|t| t.is_dir()) {
                                let sub_name =
                                    sub.file_name().to_string_lossy().to_ascii_lowercase();
                                if !sub_name.starts_with('.') {
                                    mirror_hosts.insert(sub_name);
                                }
                            }
                        }
                    }
                } else {
                    mirror_hosts.insert(name);
                }
            }
        }
        SameSite {
            start_reg_host,
            mirror_hosts,
        }
    }

    fn contains(&self, u: &Url) -> bool {
        let Some(host) = u.host_str().filter(|h| !h.is_empty()) else {
            return false;
        };
        let lower = host.to_ascii_lowercase();
        if !self.start_reg_host.is_empty()
            && (lower == self.start_reg_host
                || lower.ends_with(&format!(".{}", self.start_reg_host)))
        {
            return true;
        }
        self.mirror_hosts.contains(&lower)
            || self
                .mirror_hosts
                .contains(&host_dir(u.as_str()).to_ascii_lowercase())
    }
}

fn registrable_host_from_url(raw: &str) -> String {
    let parsed = Url::parse(raw).ok().or_else(|| {
        if !raw.contains("://") {
            Url::parse(&format!("https://{raw}")).ok()
        } else {
            None
        }
    });
    let Some(host) = parsed.as_ref().and_then(|u| u.host_str()) else {
        return String::new();
    };
    registrable_host(host)
}

fn registrable_host(host: &str) -> String {
    let lower = host.trim().to_ascii_lowercase();
    let lower = lower.trim_end_matches('.');
    if lower.is_empty() || lower.starts_with('[') || lower.parse::<IpAddr>().is_ok() {
        return lower.to_string();
    }
    let labels: Vec<&str> = lower.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() <= 2 {
        return labels.join(".");
    }
    let last = labels[labels.len() - 1];
    let second_last = labels[labels.len() - 2];
    let two_part_cc = last.len() == 2
        && matches!(
            second_last,
            "co" | "com" | "org" | "net" | "edu" | "gov" | "ac" | "sch" | "nom" | "mil"
        );
    let take = if two_part_cc && labels.len() >= 3 {
        3
    } else {
        2
    };
    labels[labels.len() - take..].join(".")
}

fn index_200_captures(rows: &[Capture]) -> HashMap<String, Vec<Capture>> {
    let mut map: HashMap<String, Vec<Capture>> = HashMap::new();
    for c in rows {
        if c.status == Some(200) {
            map.entry(c.original.clone()).or_default().push(c.clone());
        }
    }
    map
}

fn lookup_capture_nearest<'a>(
    by_url: &'a HashMap<String, Vec<Capture>>,
    req_url: &str,
    page_ts: &str,
) -> Option<&'a Capture> {
    let list = by_url
        .get(req_url)
        .or_else(|| by_url.get(&normalize_key(req_url)))?;
    let mut best_le: Option<&Capture> = None;
    let mut best_gt: Option<&Capture> = None;
    for c in list {
        if c.timestamp.as_str() <= page_ts {
            if best_le.is_none_or(|b| c.timestamp > b.timestamp) {
                best_le = Some(c);
            }
        } else if best_gt.is_none_or(|b| c.timestamp < b.timestamp) {
            best_gt = Some(c);
        }
    }
    best_le.or(best_gt)
}

fn classify_html_or_css(file: &str, content_type: &str) -> Option<bool> {
    let f = file.to_ascii_lowercase();
    let ct = content_type.to_ascii_lowercase();
    if f.ends_with(".css") || ct.contains("text/css") {
        Some(true)
    } else if f.ends_with(".html")
        || f.ends_with(".htm")
        || f.ends_with(".xhtml")
        || ct.contains("text/html")
        || ct.contains("application/xhtml+xml")
    {
        Some(false)
    } else {
        None
    }
}

fn extract_html_requisite_urls(html: &str, base: &Url) -> Vec<String> {
    let doc = Html::parse_document(html);
    let mut out = Vec::new();

    for el in doc
        .root_element()
        .descendants()
        .filter_map(ElementRef::wrap)
    {
        let name = el.value().name();
        match name {
            "img" => {
                if let Some(src) = el.value().attr("src") {
                    if let Some((u, _)) = resolve_candidate(src, base) {
                        out.push(u);
                    }
                }
                if let Some(srcset) = el.value().attr("srcset") {
                    for (s, e) in srcset_url_spans(srcset) {
                        if let Some((u, _)) = resolve_candidate(&srcset[s..e], base) {
                            out.push(u);
                        }
                    }
                }
            }
            "link" => {
                let wants = el.value().attr("rel").is_some_and(|rel| {
                    rel.split_whitespace().any(|tok| {
                        let t = tok.to_ascii_lowercase();
                        t == "stylesheet" || t == "icon" || t == "apple-touch-icon"
                    })
                });
                if wants {
                    if let Some(href) = el.value().attr("href") {
                        if let Some((u, _)) = resolve_candidate(href, base) {
                            out.push(u);
                        }
                    }
                }
            }
            "script" => {
                if let Some(src) = el.value().attr("src") {
                    if let Some((u, _)) = resolve_candidate(src, base) {
                        out.push(u);
                    }
                }
            }
            "video" => {
                if let Some(poster) = el.value().attr("poster") {
                    if let Some((u, _)) = resolve_candidate(poster, base) {
                        out.push(u);
                    }
                }
            }
            "style" => {
                let css: String = el.text().collect();
                for (raw, _) in extract_css_urls(&css) {
                    if let Some((u, _)) = resolve_candidate(&raw, base) {
                        out.push(u);
                    }
                }
            }
            _ => {}
        }
        if let Some(style_attr) = el.value().attr("style") {
            for (raw, is_import) in extract_css_urls(style_attr) {
                if !is_import {
                    if let Some((u, _)) = resolve_candidate(&raw, base) {
                        out.push(u);
                    }
                }
            }
        }
    }
    out
}

fn extract_css_requisite_urls(css: &str, base: &Url, include_imports: bool) -> Vec<String> {
    let mut out = Vec::new();
    for (raw, is_import) in extract_css_urls(css) {
        if !include_imports && is_import {
            continue;
        }
        let Some((abs_url, _)) = resolve_candidate(&raw, base) else {
            continue;
        };
        if !include_imports && looks_like_css_url(&abs_url) {
            continue;
        }
        out.push(abs_url);
    }
    out
}

fn looks_like_css_url(abs_url: &str) -> bool {
    Url::parse(abs_url).is_ok_and(|u| u.path().to_ascii_lowercase().ends_with(".css"))
}

#[allow(clippy::too_many_arguments)]
fn run_page_requisites(
    opts: &DownloadOptions,
    client: &Client,
    pacers: &Arc<ArchivePacers>,
    stop: &Arc<AtomicBool>,
    base: &str,
    modifier: &str,
    captures_by_url: &HashMap<String, Vec<Capture>>,
    records: &Mutex<RecordWriters>,
    done_path: &Path,
    index_path: &Path,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<RequisiteStats, DownloadError> {
    if opts.requisites_max == 0 {
        return Ok(RequisiteStats::default());
    }

    let index_rows = read_index_rows(&opts.dir).map_err(DownloadError::Io)?;
    let same_site = SameSite::from_download(&opts.url, &opts.dir, opts.all_timestamps, &index_rows);

    let mut in_index: HashSet<String> = HashSet::new();
    let mut initial_by_file: HashMap<String, (String, String, bool)> = HashMap::new();
    let mut initial_order: Vec<String> = Vec::new();
    for row in &index_rows {
        let u_trim = row.url.trim();
        if !u_trim.is_empty() {
            in_index.insert(normalize_key(u_trim));
        }
        if row.status.trim() != "200" {
            continue;
        }
        let file = row.file.trim().replace('\\', "/");
        if file.is_empty() || !is_safe_rel_path(&file) {
            continue;
        }
        let Some(is_css) = classify_html_or_css(&file, &row.content_type) else {
            continue;
        };
        match initial_by_file.get(&file) {
            Some((_, prev_ts, _)) if row.archive_timestamp.as_str() < prev_ts.as_str() => {}
            Some(_) => {
                initial_by_file.insert(
                    file,
                    (u_trim.to_string(), row.archive_timestamp.clone(), is_css),
                );
            }
            None => {
                initial_by_file.insert(
                    file.clone(),
                    (u_trim.to_string(), row.archive_timestamp.clone(), is_css),
                );
                initial_order.push(file);
            }
        }
    }

    let mut queued: HashSet<String> = HashSet::new();
    let mut wave: Vec<ReqJob> = Vec::new();
    for file in initial_order {
        let Some((page_url, page_ts, is_css)) = initial_by_file.get(&file) else {
            continue;
        };
        let Ok(base_url) = Url::parse(page_url) else {
            continue;
        };
        let Ok(bytes) = fs::read(opts.dir.join(&file)) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let found = if *is_css {
            extract_css_requisite_urls(&text, &base_url, true)
        } else {
            extract_html_requisite_urls(&text, &base_url)
        };
        for req_url in found {
            let Ok(parsed) = Url::parse(&req_url) else {
                continue;
            };
            if !same_site.contains(&parsed) {
                continue;
            }
            let key = normalize_key(&req_url);
            if in_index.contains(&key) || !queued.insert(key) {
                continue;
            }
            wave.push(ReqJob {
                url: req_url,
                page_ts: page_ts.clone(),
                next_css_depth: 1,
            });
        }
    }

    if wave.is_empty() {
        return Ok(RequisiteStats::default());
    }

    let cdx = CdxClient::new(client.clone(), pacers.cdx.clone(), stop.clone()).with_base(base);
    let saved = AtomicUsize::new(0);
    let missing = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);
    let processed = AtomicUsize::new(0);
    let total_bytes = AtomicU64::new(0);
    let total_known = AtomicUsize::new(wave.len());
    let rate_limited = AtomicBool::new(false);
    let fatal_io: Mutex<Option<String>> = Mutex::new(None);
    let ts_prefix = opts.all_timestamps;

    while !wave.is_empty() {
        let remaining_budget = opts
            .requisites_max
            .saturating_sub(saved.load(Ordering::Relaxed));
        if remaining_budget == 0
            || stop.load(Ordering::Relaxed)
            || rate_limited.load(Ordering::Relaxed)
            || fatal_io.lock().unwrap_or_else(|e| e.into_inner()).is_some()
        {
            break;
        }

        let current_wave = std::mem::take(&mut wave);
        let wave_len = current_wave.len();
        let cursor = AtomicUsize::new(0);
        let next_wave_candidates: Mutex<Vec<(String, String, String, usize)>> =
            Mutex::new(Vec::new());
        let workers = opts.readers.clamp(1, 2).min(wave_len).min(remaining_budget);

        thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| loop {
                    if stop.load(Ordering::Relaxed)
                        || rate_limited.load(Ordering::Relaxed)
                        || fatal_io.lock().unwrap_or_else(|e| e.into_inner()).is_some()
                        || saved.load(Ordering::Relaxed) >= opts.requisites_max
                    {
                        break;
                    }
                    let idx = cursor.fetch_add(1, Ordering::Relaxed);
                    if idx >= wave_len {
                        break;
                    }
                    let job = &current_wave[idx];

                    let cap = if let Some(found) =
                        lookup_capture_nearest(captures_by_url, &job.url, &job.page_ts)
                    {
                        found.clone()
                    } else {
                        let mut q = CdxQuery::new(&job.url);
                        q.match_type = MatchType::Exact;
                        q.statuses = StatusFilter::Ok200;
                        q.closest = if job.page_ts.is_empty() {
                            None
                        } else {
                            Some(job.page_ts.clone())
                        };
                        q.sort = Some("closest".to_string());
                        q.page_size = 1;
                        q.max_rows = Some(1);
                        match cdx.captures(&q) {
                            Ok(rows) => match rows.into_iter().next() {
                                Some(c) => c,
                                None => {
                                    missing.fetch_add(1, Ordering::Relaxed);
                                    let done_now = processed.fetch_add(1, Ordering::Relaxed) + 1;
                                    let total_now = total_known.load(Ordering::Relaxed);
                                    records
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .maybe_progress(
                                            || format!("Page requisites: {done_now} of {total_now}"),
                                            progress,
                                        );
                                    continue;
                                }
                            },
                            Err(ArchiveError::RateLimited) => {
                                rate_limited.store(true, Ordering::Relaxed);
                                break;
                            }
                            Err(ArchiveError::Stopped) => break,
                            Err(e) => {
                                failed.fetch_add(1, Ordering::Relaxed);
                                processed.fetch_add(1, Ordering::Relaxed);
                                progress(&format!("failed {}: {e}", job.url));
                                continue;
                            }
                        }
                    };

                    if saved.load(Ordering::Relaxed) >= opts.requisites_max {
                        break;
                    }

                    let archive_url =
                        format!("{base}/web/{}{}/{}", cap.timestamp, modifier, cap.original);
                    let raw = match fetch_capture(
                        client,
                        pacers,
                        stop,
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
                            processed.fetch_add(1, Ordering::Relaxed);
                            progress(&format!("failed {}: {e}", cap.original));
                            pause_after_capture(opts.delay, stop, &rate_limited);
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
                        processed.fetch_add(1, Ordering::Relaxed);
                        let reason = if raw.status != 200 {
                            format!("HTTP {}", raw.status)
                        } else {
                            "empty body".to_string()
                        };
                        progress(&format!("failed {}: {reason}", cap.original));
                        pause_after_capture(opts.delay, stop, &rate_limited);
                        continue;
                    }

                    let (written_rel, body_len) = match save_captured_file(
                        &opts.dir,
                        &cap,
                        &raw,
                        ts_prefix,
                        records,
                        done_path,
                        index_path,
                    ) {
                        Ok(res) => res,
                        Err(msg) => {
                            *fatal_io.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                            break;
                        }
                    };

                    saved.fetch_add(1, Ordering::Relaxed);
                    total_bytes.fetch_add(body_len, Ordering::Relaxed);
                    let done_now = processed.fetch_add(1, Ordering::Relaxed) + 1;
                    let total_now = total_known.load(Ordering::Relaxed);
                    records
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .maybe_progress(
                            || format!("Page requisites: {done_now} of {total_now}"),
                            progress,
                        );

                    let ct = content_type_of(&raw.headers, &cap.mimetype);
                    let rel_str = written_rel.to_string_lossy();
                    if job.next_css_depth <= 2 && classify_html_or_css(&rel_str, ct) == Some(true)
                    {
                        let css_text = String::from_utf8_lossy(&raw.body).into_owned();
                        next_wave_candidates
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((
                                cap.original.clone(),
                                cap.timestamp.clone(),
                                css_text,
                                job.next_css_depth,
                            ));
                    }

                    pause_after_capture(opts.delay, stop, &rate_limited);
                });
            }
        });

        if let Some(msg) = fatal_io.lock().unwrap_or_else(|e| e.into_inner()).take() {
            return Err(DownloadError::Io(msg));
        }
        if rate_limited.load(Ordering::Relaxed) {
            return Err(DownloadError::Archive(ArchiveError::RateLimited));
        }
        if stop.load(Ordering::Relaxed) {
            return Err(DownloadError::Archive(ArchiveError::Stopped));
        }

        let candidates = next_wave_candidates
            .into_inner()
            .unwrap_or_else(|e| e.into_inner());
        for (css_url, css_ts, css_text, depth) in candidates {
            let Ok(css_base) = Url::parse(&css_url) else {
                continue;
            };
            let include_imports = depth < 2;
            for req_url in extract_css_requisite_urls(&css_text, &css_base, include_imports) {
                let Ok(parsed) = Url::parse(&req_url) else {
                    continue;
                };
                if !same_site.contains(&parsed) {
                    continue;
                }
                let key = normalize_key(&req_url);
                if in_index.contains(&key) || !queued.insert(key) {
                    continue;
                }
                wave.push(ReqJob {
                    url: req_url,
                    page_ts: css_ts.clone(),
                    next_css_depth: depth + 1,
                });
            }
        }
        total_known.fetch_add(wave.len(), Ordering::Relaxed);
    }

    let done_final = processed.load(Ordering::Relaxed);
    let total_final = total_known.load(Ordering::Relaxed);
    if total_final > 0 {
        progress(&format!("Page requisites: {done_final} of {total_final}"));
    }

    Ok(RequisiteStats {
        saved: saved.load(Ordering::Relaxed),
        missing: missing.load(Ordering::Relaxed),
        failed: failed.load(Ordering::Relaxed),
        bytes: total_bytes.load(Ordering::Relaxed),
    })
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

        fn css(body: impl Into<String>) -> Self {
            Self {
                status: 200,
                headers: vec![("X-Archive-Orig-Content-Type", "text/css")],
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
    fn exact_takes_one_capture_and_reads_only_the_newest_rows() {
        // The same page under four spellings; the login one is newest and must not win.
        let cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/","20230101000000","http://a.example.com/","text/html","200","D1","10"],
            ["com,example)/","20231230000000","https://example.com/","text/html","200","D2","10"],
            ["com,example)/","20231229000000","http://www.example.com/","text/html","200","D3","10"],
            ["com,example)/","20231231000000","http://me@example.com/","text/html","200","D4","10"],
            [],
            ["MORE"]
        ]"#;
        let (base, reqs, handle) = start_mock(vec![MockRoute::json(cdx), MockRoute::html("home")]);
        let dir = test_dir("exact_one");
        let mut opts = base_opts("https://example.com/", dir.clone());
        opts.match_type = MatchType::Exact;
        opts.from = Some("2023".into());
        opts.at = Some("2023".into());
        opts.limit = Some(1);
        let summary = run(
            &opts,
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            Arc::new(AtomicBool::new(false)),
            &base,
            &|_| {},
        )
        .unwrap();
        handle.join().unwrap();
        assert_eq!((summary.downloaded, summary.failed), (1, 0));
        let log = reqs.lock().unwrap();
        assert_eq!(log.len(), 2, "{log:?}");
        assert!(log[0].contains("limit=-500"), "{}", log[0]);
        assert!(
            log[1].contains("/web/20231230000000id_/https://example.com/"),
            "{}",
            log[1]
        );
        let _ = fs::remove_dir_all(&dir);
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

    #[test]
    fn requisite_is_fetched_from_captures_list() {
        let cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/","20230501000000","https://example.com/","text/html","200","D1","50"],
            ["com,example)/style.css","20220101000000","https://example.com/style.css","text/css","200","D2","20"],
            ["com,example)/style.css","20240101000000","https://example.com/style.css","text/css","200","D3","20"]
        ]"#;
        let (base, reqs, handle) = start_mock(vec![
            MockRoute::json(cdx),
            MockRoute::html(
                r#"<html><head><link rel="stylesheet" href="/style.css"></head></html>"#,
            ),
            MockRoute::css("body { color: #111; }"),
        ]);
        let dir = test_dir("req_captures");
        let mut opts = base_opts("https://example.com/", dir.clone());
        opts.limit = Some(1);
        opts.page_requisites = true;

        let summary = run(
            &opts,
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            Arc::new(AtomicBool::new(false)),
            &base,
            &|_| {},
        )
        .unwrap();

        assert_eq!(summary.downloaded, 1);
        assert_eq!(summary.requisites, 1);
        assert_eq!(summary.requisites_missing, 0);
        assert_eq!(
            fs::read_to_string(dir.join("example.com/style.css")).unwrap(),
            "body { color: #111; }"
        );
        let idx = fs::read_to_string(dir.join("index.csv")).unwrap();
        assert!(idx.contains("https://example.com/style.css"), "{idx}");
        let log = reqs.lock().unwrap();
        assert_eq!(log.len(), 3);
        // Nearest at or before page timestamp 20230501000000 is 20220101000000.
        assert!(
            log[2].contains("/web/20220101000000id_/https://example.com/style.css"),
            "{}",
            log[2]
        );
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn requisite_falls_back_to_cdx_lookup() {
        let main_cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/","20230501000000","https://example.com/","text/html","200","D1","50"]
        ]"#;
        let css_cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/app.css","20230401000000","https://example.com/app.css","text/css","200","D2","20"]
        ]"#;
        let (base, reqs, handle) = start_mock(vec![
            MockRoute::json(main_cdx),
            MockRoute::html(r#"<html><head><link rel="stylesheet" href="/app.css"></head></html>"#),
            MockRoute::json(css_cdx),
            MockRoute::css("h1 { margin: 0; }"),
        ]);
        let dir = test_dir("req_cdx");
        let mut opts = base_opts("https://example.com/", dir.clone());
        opts.page_requisites = true;

        let summary = run(
            &opts,
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            Arc::new(AtomicBool::new(false)),
            &base,
            &|_| {},
        )
        .unwrap();

        assert_eq!(summary.downloaded, 1);
        assert_eq!(summary.requisites, 1);
        assert_eq!(summary.requisites_missing, 0);
        assert_eq!(
            fs::read_to_string(dir.join("example.com/app.css")).unwrap(),
            "h1 { margin: 0; }"
        );
        let log = reqs.lock().unwrap();
        assert_eq!(log.len(), 4);
        assert!(log[2].contains("closest=20230501000000"), "{}", log[2]);
        assert!(log[2].contains("sort=closest"), "{}", log[2]);
        assert!(log[2].contains("limit=1"), "{}", log[2]);
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_requisite_is_counted() {
        let main_cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/","20230501000000","https://example.com/","text/html","200","D1","50"]
        ]"#;
        let (base, reqs, handle) = start_mock(vec![
            MockRoute::json(main_cdx),
            MockRoute::html(
                r#"<html><body><img src="/nope.png"><img src="https://other.org/ext.png"></body></html>"#,
            ),
            MockRoute::json("[]"),
        ]);
        let dir = test_dir("req_missing");
        let mut opts = base_opts("https://example.com/", dir.clone());
        opts.page_requisites = true;

        let summary = run(
            &opts,
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            Arc::new(AtomicBool::new(false)),
            &base,
            &|_| {},
        )
        .unwrap();

        assert_eq!(summary.downloaded, 1);
        assert_eq!(summary.requisites, 0);
        assert_eq!(summary.requisites_missing, 1);
        assert_eq!(summary.failed, 0);
        assert_eq!(reqs.lock().unwrap().len(), 3);
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn css_import_is_followed_two_levels() {
        let main_cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/","20230501000000","https://example.com/","text/html","200","D1","50"]
        ]"#;
        let a_cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/a.css","20230501000000","https://example.com/a.css","text/css","200","D2","20"]
        ]"#;
        let b_cdx = r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/b.css","20230501000000","https://example.com/b.css","text/css","200","D3","20"]
        ]"#;
        let (base, reqs, handle) = start_mock(vec![
            MockRoute::json(main_cdx),
            MockRoute::html(r#"<html><head><link rel="stylesheet" href="/a.css"></head></html>"#),
            MockRoute::json(a_cdx),
            MockRoute::css(r#"@import "/b.css"; body { color: black; }"#),
            MockRoute::json(b_cdx),
            MockRoute::css(r#"@import "/c.css"; p { margin: 0; }"#),
        ]);
        let dir = test_dir("req_css2");
        let mut opts = base_opts("https://example.com/", dir.clone());
        opts.page_requisites = true;

        let summary = run(
            &opts,
            archive_client("ShoutingToad-Test/1.0", 5),
            fast_pacers(),
            Arc::new(AtomicBool::new(false)),
            &base,
            &|_| {},
        )
        .unwrap();

        assert_eq!(summary.downloaded, 1);
        assert_eq!(summary.requisites, 2);
        assert_eq!(summary.requisites_missing, 0);
        assert!(dir.join("example.com/a.css").is_file());
        assert!(dir.join("example.com/b.css").is_file());
        assert!(!dir.join("example.com/c.css").exists());
        assert_eq!(reqs.lock().unwrap().len(), 6);
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
