//! Command-line parser and runner for `shouting-toad wayback download`.

use crate::archive::cdx::MatchType;
use crate::archive::download::{run, DownloadError, DownloadOptions};
use crate::archive::pace::ArchivePacers;
use crate::archive::paths::host_dir;
use crate::archive::{archive_client, base_url, ArchiveError};
use crate::crawler::DEFAULT_UA;
use regex::Regex;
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
    --exact                 Same as --match exact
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
            "--exact" => opts.match_type = MatchType::Exact,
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
