//! Command-line parser and runner for `shouting-toad wayback download`.

use crate::archive::cdx::{CdxClient, CdxQuery, MatchType, StatusFilter};
use crate::archive::download::{run, DownloadError, DownloadOptions};
use crate::archive::history::{summarise, HistoryRow};
use crate::archive::pace::ArchivePacers;
use crate::archive::paths::host_dir;
use crate::archive::relink::relink_dir;
use crate::archive::{archive_client, base_url, ArchiveError};
use crate::crawler::DEFAULT_UA;
use crate::report::csv_row;
use regex::Regex;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

const DOWNLOAD_HELP: &str = "\
USAGE:
    shouting-toad wayback download <URL> [OPTIONS]

OPTIONS:
    --dir <DIR>             Output folder (default: wayback-<host> in the current folder)
    --exact                 Only this page: its newest capture, saved under http, https or www
                            (same as --match exact)
    --subdomains            Same as --match domain (include subdomains; conflicts with --exact)
    --match <MODE>          exact, prefix (default), host or domain
    --from <TS>             Start timestamp (1 to 14 digits, inclusive)
    --to <TS>               End timestamp (1 to 14 digits, inclusive)
    --at <TS>               Download the newest capture at or before TS per URL
    --all                   Include redirects and error responses; keep 0-byte files
    --all-timestamps        Keep every timestamp under <timestamp>/<host>/...
    --keep-duplicates       With --all-timestamps, keep captures with the same digest
    --only <REGEX>          Keep only URLs matching REGEX (repeatable; /regex/ allowed)
    --exclude <REGEX>       Skip URLs matching REGEX (repeatable; /regex/ allowed)
    --limit <N>             Download at most N selected captures
    --rewritten             Fetch archive-rewritten files (if_) instead of originals (id_)
    --page-requisites       Download same-site CSS, JS, images and icons linked by saved pages
    --requisites-max <N>    Maximum page requisites to download (default: 5000)
    --local                 Rewrite links in saved HTML and CSS for offline browsing
    --retries <N>           Retries on 5xx or network errors (default: 3, range: 0 to 10)
    --delay <MS>            Extra pause after each capture, in milliseconds (default: 0)
    --readers <N>           Concurrent readers: 1 (default) or 2
    --cdx-rate <N>          CDX requests per minute (default: 20, ceiling: 40)
    --capture-rate <N>      Capture requests per minute (default: 60, ceiling: 240)
    --keep                  Keep .wayback-state.json and .wayback-done.txt after success
    --reset                 Delete existing state files and start again
    --dry-run               Query CDX and print counts without writing any files
    --quiet, -q             Do not print progress lines to stderr

OUTPUT:
    Mirror files under <DIR>/<host>/... (or <DIR>/<timestamp>/<host>/... with
    --all-timestamps). Also writes captures.csv, index.csv (usable with
    --from-store and reextract) and run.json. The files are the archive's copy
    of the original bytes.

PACING AND RESUME:
    Uses one reader and slow rates by default (20 CDX requests a minute and
    60 capture requests a minute). Big sites take hours.
    Ctrl+C is safe and the same command resumes where it left off.
    Downloading a site is only for sites you may ask about.

EXIT CODES:
    0 all done, 1 failed capture or error, 4 stopped by archive.org rate limits,
    130 stopped";

/// Help text for `shouting-toad wayback download --help`.
pub fn download_help() -> &'static str {
    DOWNLOAD_HELP
}

/// Run `shouting-toad wayback download` with the arguments after `download`.
pub fn download_cli(args: &[String]) -> i32 {
    let mut quiet = false;
    let parsed = match parse_download_args(args, &mut quiet) {
        Ok(p) => p,
        Err(msg) => {
            eprintln!("error: {msg}");
            return 1;
        }
    };

    if parsed.opts.readers == 2 {
        eprintln!(
            "Two readers at once raise the risk of an archive.org block. One is the polite default."
        );
    }

    let pacers = Arc::new(
        ArchivePacers::with_rates(parsed.cdx_rate, parsed.capture_rate)
            .with_capture_readers(parsed.opts.readers),
    );
    let client = archive_client(DEFAULT_UA, 30);
    let stop = Arc::new(AtomicBool::new(false));
    let base = base_url();

    let progress = |msg: &str| {
        if !quiet {
            eprintln!("{msg}");
        }
    };

    match run(&parsed.opts, client, pacers, stop, &base, &progress) {
        Ok(summary) => {
            if parsed.opts.dry_run {
                if quiet {
                    println!(
                        "Dry run: {} listed, {} selected",
                        summary.listed, summary.selected
                    );
                }
                return 0;
            }
            if parsed.opts.local && summary.failed > 0 && quiet {
                eprintln!(
                    "Not rewriting links: some captures failed. Run the same command again, then use wayback relink."
                );
            }
            if !quiet {
                eprintln!(
                    "Done: {} downloaded, {} skipped, {} failed ({} bytes) in {}",
                    summary.downloaded,
                    summary.skipped_done,
                    summary.failed,
                    summary.bytes,
                    parsed.opts.dir.display()
                );
            }
            if summary.failed > 0 {
                1
            } else {
                0
            }
        }
        Err(DownloadError::Archive(ArchiveError::RateLimited)) => {
            eprintln!(
                "Stopped by archive.org rate limits. Run the same command again later to resume."
            );
            4
        }
        Err(DownloadError::Archive(ArchiveError::Stopped)) => {
            eprintln!("error: stopped");
            130
        }
        Err(e) => {
            eprintln!("error: {e}");
            e.exit_code()
        }
    }
}

struct ParsedDownloadArgs {
    opts: DownloadOptions,
    cdx_rate: u32,
    capture_rate: u32,
}

fn parse_download_args(args: &[String], quiet: &mut bool) -> Result<ParsedDownloadArgs, String> {
    let mut target: Option<String> = None;
    let mut dir: Option<PathBuf> = None;
    let mut opts = DownloadOptions::default();
    let mut cdx_rate: u32 = 20;
    let mut capture_rate: u32 = 60;
    let mut saw_exact = false;
    let mut saw_subdomains = false;

    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        let num = |s: String, name: &str| {
            s.parse::<usize>()
                .map_err(|_| format!("{name} must be a number"))
        };
        match a.as_str() {
            "--dir" => dir = Some(PathBuf::from(val("--dir")?)),
            "--exact" => {
                saw_exact = true;
                opts.match_type = MatchType::Exact;
            }
            "--subdomains" => {
                saw_subdomains = true;
                opts.match_type = MatchType::Domain;
            }
            "--match" => opts.match_type = MatchType::from_str(&val("--match")?)?,
            "--from" => opts.from = Some(validate_ts(&val("--from")?, "--from")?),
            "--to" => opts.to = Some(validate_ts(&val("--to")?, "--to")?),
            "--at" => opts.at = Some(validate_ts(&val("--at")?, "--at")?),
            "--all" => opts.all_statuses = true,
            "--all-timestamps" => opts.all_timestamps = true,
            "--keep-duplicates" => opts.keep_duplicates = true,
            "--only" => opts.only.push(compile_regex(&val("--only")?, "--only")?),
            "--exclude" => opts
                .exclude
                .push(compile_regex(&val("--exclude")?, "--exclude")?),
            "--limit" => opts.limit = Some(num(val("--limit")?, "--limit")?),
            "--rewritten" => opts.rewritten = true,
            "--page-requisites" => opts.page_requisites = true,
            "--requisites-max" => {
                opts.requisites_max = num(val("--requisites-max")?, "--requisites-max")?
            }
            "--local" => opts.local = true,
            "--retries" => {
                let n = num(val("--retries")?, "--retries")?;
                if n > 10 {
                    return Err("--retries must be between 0 and 10".into());
                }
                opts.retries = n as u32;
            }
            "--delay" => {
                let ms = num(val("--delay")?, "--delay")?;
                opts.delay = Duration::from_millis(ms as u64);
            }
            "--readers" => {
                let n = num(val("--readers")?, "--readers")?;
                if n != 1 && n != 2 {
                    return Err("--readers must be 1 or 2".into());
                }
                opts.readers = n;
            }
            "--cdx-rate" => {
                let n = num(val("--cdx-rate")?, "--cdx-rate")?;
                if n == 0 {
                    return Err("--cdx-rate must be at least 1".into());
                }
                cdx_rate = n.min(u32::MAX as usize) as u32;
            }
            "--capture-rate" => {
                let n = num(val("--capture-rate")?, "--capture-rate")?;
                if n == 0 {
                    return Err("--capture-rate must be at least 1".into());
                }
                capture_rate = n.min(u32::MAX as usize) as u32;
            }
            "--keep" => opts.keep_state = true,
            "--reset" => opts.reset = true,
            "--dry-run" => opts.dry_run = true,
            "--quiet" | "-q" => *quiet = true,
            s if s.starts_with('-') => return Err(format!("unknown option '{s}'")),
            s => {
                if target.is_some() {
                    return Err(format!("unexpected argument '{s}'"));
                }
                target = Some(s.to_string());
            }
        }
    }

    if saw_exact && saw_subdomains {
        return Err("--exact and --subdomains cannot be used together".into());
    }
    if opts.at.is_some() && opts.all_timestamps {
        return Err("--at and --all-timestamps cannot be used together".into());
    }

    let url = target.ok_or("wayback download needs a URL")?;
    let out_dir = dir.unwrap_or_else(|| PathBuf::from(format!("wayback-{}", host_dir(&url))));
    opts.url = url;
    opts.dir = out_dir;

    Ok(ParsedDownloadArgs {
        opts,
        cdx_rate,
        capture_rate,
    })
}

fn validate_ts(s: &str, flag: &str) -> Result<String, String> {
    let t = s.trim();
    if t.is_empty() || t.len() > 14 || !t.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{flag} must be 1 to 14 digits (got '{s}')"));
    }
    Ok(t.to_string())
}

fn compile_regex(raw: &str, flag: &str) -> Result<Regex, String> {
    let trimmed = if raw.len() >= 2 && raw.starts_with('/') && raw.ends_with('/') {
        &raw[1..raw.len() - 1]
    } else {
        raw
    };
    Regex::new(trimmed).map_err(|e| format!("{flag} is not a valid regex: {e}"))
}

const DEFAULT_HISTORY_LIMIT: usize = 200_000;

const HISTORY_HELP: &str = "\
USAGE:
    shouting-toad wayback history <URL> [OPTIONS]

OPTIONS:
    --match <MODE>          exact (default), prefix, host or domain
    --from <TS>             Start year or timestamp (1 to 14 digits, inclusive)
    --to <TS>               End year or timestamp (1 to 14 digits, inclusive)
    --limit <N>             Stop after N CDX rows (default: 200000)
    --json                  Write JSON lines instead of CSV
    --out <FILE>            Output file (default: stdout)
    --cdx-rate <N>          CDX requests per minute (default: 20, ceiling: 40)
    --quiet, -q             Do not print progress lines to stderr

OUTPUT:
    CSV columns (default): url,year,captures,first,last,statuses,changes,nearest_timestamp,nearest_status,nearest_digest,archive_url
    --json: one JSON object per line with the same field names (nearest_status is null when none)

PACING:
    Reads only the archive index (no captures are downloaded), one request at
    a time, at 20 CDX requests per minute by default (ceiling 40). Pauses on
    HTTP 429 and stops with exit code 4 after 3 consecutive 429s.
    A whole-site history is only for sites you may ask about.

EXIT CODES:
    0 ok, 1 error, 4 stopped by archive.org rate limits, 130 stopped";

/// Help text for `shouting-toad wayback history --help`.
pub fn history_help() -> &'static str {
    HISTORY_HELP
}

/// Run `shouting-toad wayback history` with the arguments after `history`.
pub fn history_cli(args: &[String]) -> i32 {
    let parsed = match parse_history_args(args) {
        Ok(p) => p,
        Err(msg) => {
            eprintln!("error: {msg}");
            return 1;
        }
    };

    let mut query = CdxQuery::new(parsed.url);
    query.match_type = parsed.match_type;
    query.from = parsed.from;
    query.to = parsed.to;
    query.statuses = StatusFilter::All;
    query.page_size = 5000;
    query.max_rows = Some(parsed.limit);

    let pacers = match parsed.cdx_rate {
        Some(rate) => ArchivePacers::with_rates(rate, 60),
        None => ArchivePacers::default(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let client = CdxClient::new(archive_client(DEFAULT_UA, 30), pacers.cdx, stop);

    let mut collected = Vec::new();
    let mut page_num = 0usize;
    let mut total_rows = 0usize;
    let outcome = match client.query(&query, &mut |page| {
        page_num += 1;
        total_rows += page.len();
        if !parsed.quiet {
            eprintln!("CDX page {page_num}, {total_rows} rows");
        }
        collected.extend_from_slice(page);
        true
    }) {
        Ok(outcome) => outcome,
        Err(ArchiveError::RateLimited) => {
            eprintln!("Stopped by archive.org rate limits. Run the same command again later.");
            return 4;
        }
        Err(ArchiveError::Stopped) => {
            eprintln!("error: stopped");
            return 130;
        }
        Err(e) => {
            eprintln!("error: {e}");
            return e.exit_code();
        }
    };

    if !outcome.complete {
        eprintln!(
            "Note: stopped at --limit {} CDX rows; results may be incomplete.",
            parsed.limit
        );
    }

    let rows = summarise(&collected);
    drop(collected);

    if let Err(msg) = write_history_output(parsed.out_file.as_deref(), &rows, parsed.json_lines) {
        eprintln!("error: {msg}");
        return 1;
    }
    0
}

struct ParsedHistoryArgs {
    url: String,
    match_type: MatchType,
    from: Option<String>,
    to: Option<String>,
    limit: usize,
    json_lines: bool,
    out_file: Option<PathBuf>,
    cdx_rate: Option<u32>,
    quiet: bool,
}

fn parse_history_args(args: &[String]) -> Result<ParsedHistoryArgs, String> {
    let mut target: Option<String> = None;
    let mut match_type = MatchType::Exact;
    let mut from: Option<String> = None;
    let mut to: Option<String> = None;
    let mut limit = DEFAULT_HISTORY_LIMIT;
    let mut json_lines = false;
    let mut out_file: Option<PathBuf> = None;
    let mut cdx_rate: Option<u32> = None;
    let mut quiet = false;

    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        let num = |s: String, name: &str| {
            s.parse::<usize>()
                .map_err(|_| format!("{name} must be a number"))
        };
        match a.as_str() {
            "--match" => match_type = MatchType::from_str(&val("--match")?)?,
            "--from" => from = Some(validate_ts(&val("--from")?, "--from")?),
            "--to" => to = Some(validate_ts(&val("--to")?, "--to")?),
            "--limit" => limit = num(val("--limit")?, "--limit")?,
            "--json" => json_lines = true,
            "--out" => out_file = Some(PathBuf::from(val("--out")?)),
            "--cdx-rate" => {
                let n = num(val("--cdx-rate")?, "--cdx-rate")?;
                if n == 0 {
                    return Err("--cdx-rate must be at least 1".into());
                }
                cdx_rate = Some(n.min(u32::MAX as usize) as u32);
            }
            "--quiet" | "-q" => quiet = true,
            s if s.starts_with('-') => return Err(format!("unknown option '{s}'")),
            s => {
                if target.is_some() {
                    return Err(format!("unexpected argument '{s}'"));
                }
                target = Some(s.to_string());
            }
        }
    }

    let url = target.ok_or("wayback history needs a URL")?;
    Ok(ParsedHistoryArgs {
        url,
        match_type,
        from,
        to,
        limit,
        json_lines,
        out_file,
        cdx_rate,
        quiet,
    })
}

fn write_history_output(
    out_file: Option<&std::path::Path>,
    rows: &[HistoryRow],
    json_lines: bool,
) -> Result<(), String> {
    let mut w: Box<dyn Write> = match out_file {
        Some(p) => {
            let f =
                File::create(p).map_err(|e| format!("could not create {}: {e}", p.display()))?;
            Box::new(BufWriter::new(f))
        }
        None => Box::new(BufWriter::new(std::io::stdout())),
    };

    if !json_lines {
        w.write_all(
            b"url,year,captures,first,last,statuses,changes,nearest_timestamp,nearest_status,nearest_digest,archive_url\n",
        )
        .map_err(|e| format!("write error: {e}"))?;
    }
    for row in rows {
        write_history_row(&mut *w, row, json_lines).map_err(|e| format!("write error: {e}"))?;
    }
    w.flush().map_err(|e| format!("write error: {e}"))
}

fn write_history_row(w: &mut dyn Write, row: &HistoryRow, json_lines: bool) -> std::io::Result<()> {
    if json_lines {
        let obj = serde_json::json!({
            "url": row.original,
            "year": row.year,
            "captures": row.captures,
            "first": row.first,
            "last": row.last,
            "statuses": row.statuses,
            "changes": row.changes,
            "nearest_timestamp": row.nearest_timestamp,
            "nearest_status": row.nearest_status,
            "nearest_digest": row.nearest_digest,
            "archive_url": row.archive_url,
        });
        serde_json::to_writer(&mut *w, &obj).map_err(std::io::Error::other)?;
        w.write_all(b"\n")
    } else {
        let year = row.year.to_string();
        let captures = row.captures.to_string();
        let changes = row.changes.to_string();
        let nearest_status = row
            .nearest_status
            .map(|s| s.to_string())
            .unwrap_or_default();
        let line = csv_row(&[
            &row.original,
            &year,
            &captures,
            &row.first,
            &row.last,
            &row.statuses,
            &changes,
            &row.nearest_timestamp,
            &nearest_status,
            &row.nearest_digest,
            &row.archive_url,
        ]);
        w.write_all(line.as_bytes())
    }
}

const RELINK_HELP: &str = "\
USAGE:
    shouting-toad wayback relink <DIR>

DESCRIPTION:
    Rewrite links in HTML and CSS files listed in <DIR>/index.csv for
    offline browsing.

NOTES:
    Link rewriting is heuristic: links that JavaScript builds are not found.
    Pages are changed in place, so keep a copy if you want the originals.

EXIT CODES:
    0 ok, 1 error or missing index.csv";

/// Help text for `shouting-toad wayback relink --help`.
pub fn relink_help() -> &'static str {
    RELINK_HELP
}

/// Run `shouting-toad wayback relink` with the arguments after `relink`.
pub fn relink_cli(args: &[String]) -> i32 {
    let mut dir: Option<PathBuf> = None;
    for a in args {
        if a.starts_with('-') {
            eprintln!("error: unknown option '{a}'");
            return 1;
        }
        if dir.is_some() {
            eprintln!("error: unexpected argument '{a}'");
            return 1;
        }
        dir = Some(PathBuf::from(a));
    }
    let Some(dir) = dir else {
        eprintln!("error: wayback relink needs a folder");
        return 1;
    };
    if !dir.join("index.csv").is_file() {
        eprintln!("error: {} has no index.csv", dir.display());
        return 1;
    }
    match relink_dir(&dir) {
        Ok(summary) => {
            println!(
                "Rewrote {} links in {} files.",
                summary.links_changed, summary.rewritten
            );
            0
        }
        Err(msg) => {
            eprintln!("error: {msg}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subdomains_means_domain_match() {
        let mut quiet = false;
        let args = vec![
            "https://example.com/".to_string(),
            "--subdomains".to_string(),
        ];
        let parsed = parse_download_args(&args, &mut quiet).unwrap();
        assert_eq!(parsed.opts.match_type, MatchType::Domain);

        let conflict1 = vec![
            "https://example.com/".to_string(),
            "--exact".to_string(),
            "--subdomains".to_string(),
        ];
        assert!(parse_download_args(&conflict1, &mut quiet).is_err());

        let conflict2 = vec![
            "https://example.com/".to_string(),
            "--subdomains".to_string(),
            "--exact".to_string(),
        ];
        assert!(parse_download_args(&conflict2, &mut quiet).is_err());
    }
}
