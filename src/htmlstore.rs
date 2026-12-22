//! `--save-html`: keeps each fetched HTML page's body (decompressed, as fetched, never rendered),
//! gzip-compressed, one file per page, so a crawl can be re-analysed offline with `reextract`.
//!
//! Layout: `DIR/ab/<sha256 of the final URL>.html.gz` plus `DIR/index.csv`, one row per saved page:
//! url (first URL of the redirect chain), final_url, status, content_type, fetched_at (UTC), bytes,
//! sha256 (of the body), file (relative to DIR).

use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const INDEX: &str = "index.csv";
const HEADER: &str = "url,final_url,status,content_type,fetched_at,bytes,sha256,file\n";
/// Matches kept per page, as in the crawler's custom extraction.
pub const MAX_MATCHES: usize = 50;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Each match of `re` (its first group, if any), trimmed, up to `max`.
pub fn extract(re: &Regex, text: &str, max: usize) -> Vec<String> {
    re.captures_iter(text)
        .filter_map(|c| c.get(1).or(c.get(0)).map(|m| m.as_str().trim().to_string()))
        .take(max)
        .collect()
}

pub struct Store {
    dir: PathBuf,
    max_bytes: usize,
    index: Mutex<fs::File>,
}

impl Store {
    /// Opens (or creates) DIR and appends to its index, so a second crawl into the same folder adds to it.
    pub fn open(dir: &str, max_kb: usize) -> io::Result<Store> {
        let dir = PathBuf::from(dir);
        fs::create_dir_all(&dir)?;
        let mut index = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(INDEX))?;
        if index.metadata()?.len() == 0 {
            index.write_all(HEADER.as_bytes())?;
        }
        Ok(Store {
            dir,
            max_bytes: max_kb.saturating_mul(1024),
            index: Mutex::new(index),
        })
    }

    /// Writes the page and then its index row; a page over the size cap is skipped.
    pub fn save(
        &self,
        url: &str,
        final_url: &str,
        status: u16,
        content_type: &str,
        body: &[u8],
    ) -> io::Result<()> {
        if body.len() > self.max_bytes {
            return Ok(());
        }
        let name = hex(&Sha256::digest(final_url.as_bytes()));
        let rel = format!("{}/{name}.html.gz", &name[..2]);
        let path = self.dir.join(&rel);
        fs::create_dir_all(path.parent().unwrap_or(&self.dir))?;
        // Write beside it and rename, so a crash never leaves a half file under an indexed name.
        let tmp = path.with_extension(
            format!("gz.{:?}.tmp", std::thread::current().id()).replace(['(', ')'], ""),
        );
        let mut gz = GzEncoder::new(
            BufWriter::new(fs::File::create(&tmp)?),
            Compression::default(),
        );
        gz.write_all(body)?;
        gz.finish()?.flush()?;
        fs::rename(&tmp, &path)?;
        let row = crate::report::csv_row(&[
            url,
            final_url,
            &status.to_string(),
            content_type,
            &chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            &body.len().to_string(),
            &hex(&Sha256::digest(body)),
            &rel,
        ]);
        // One write per row on an append-mode file, under the lock: rows never interleave.
        self.index
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .write_all(row.as_bytes())
    }
}

/// Reads a saved page back (decompressed when gzipped, or as-is otherwise).
pub fn load(dir: &Path, file: &str) -> io::Result<Vec<u8>> {
    let path = dir.join(file);
    if file.ends_with(".gz") {
        let mut out = Vec::new();
        GzDecoder::new(fs::File::open(path)?).read_to_end(&mut out)?;
        Ok(out)
    } else {
        fs::read(path)
    }
}

/// `shouting-toad reextract <DIR> --extract <REGEX> [--search <REGEX>] [--extract-max <N>] --out <FILE.csv>`
pub fn reextract_cli(args: &[String]) -> Result<i32, String> {
    let (mut dir, mut out, mut extract_re, mut search_re, mut extract_max) =
        (None, None, None, None, MAX_MATCHES);
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match a.as_str() {
            "--out" => out = Some(PathBuf::from(val("--out")?)),
            "--extract" => extract_re = Some(val("--extract")?),
            "--search" => search_re = Some(val("--search")?),
            "--extract-max" => {
                extract_max = val("--extract-max")?
                    .parse::<usize>()
                    .map_err(|_| "--extract-max must be a number".to_string())?;
            }
            s if s.starts_with("--") => return Err(format!("unknown option '{s}' for reextract")),
            s if dir.is_none() => dir = Some(PathBuf::from(s)),
            s => return Err(format!("unexpected argument '{s}'")),
        }
    }
    let dir = dir.ok_or("reextract needs the folder written by --save-html")?;
    let out = out.ok_or("reextract needs --out <FILE.csv>")?;
    if extract_re.is_none() && search_re.is_none() {
        return Err("reextract needs --extract <REGEX> (and/or --search <REGEX>)".into());
    }
    let compile = |p: Option<String>, what: &str| {
        p.map(|p| Regex::new(&p).map_err(|e| format!("{what} is not a valid regex: {e}")))
            .transpose()
    };
    let extract_re = compile(extract_re, "--extract")?;
    let search_re = compile(search_re, "--search")?;

    let index = dir.join(INDEX);
    let text = fs::read_to_string(&index)
        .map_err(|e| format!("could not read {}: {e}", index.display()))?;
    let rows: Vec<Vec<String>> = crate::migrate::csv_records(&text)
        .into_iter()
        .skip(1)
        .filter(|r| r.len() >= 8)
        .collect();
    // A page crawled twice into the same folder has one file: report it once, with its latest row.
    let last: HashMap<&str, usize> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| (r[7].as_str(), i))
        .collect();
    let rows: Vec<&Vec<String>> = rows
        .iter()
        .enumerate()
        .filter(|(i, r)| last[r[7].as_str()] == *i)
        .map(|(_, r)| r)
        .collect();

    let work = |r: &Vec<String>| -> Result<String, String> {
        let body = load(&dir, &r[7]).map_err(|e| format!("{}: {e}", r[7]))?;
        let text = crate::parse::decode_body(&body, &r[3]);
        let hits = search_re
            .as_ref()
            .map(|re| re.find_iter(&text).count().to_string())
            .unwrap_or_default();
        let found = extract_re
            .as_ref()
            .map(|re| extract(re, &text, extract_max))
            .unwrap_or_default();
        Ok(crate::report::csv_row(&[
            &r[0],
            &r[1],
            &r[2],
            &r[4],
            &hits,
            &found.len().to_string(),
            &found.join(" | "),
        ]))
    };
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let chunk = rows.len().div_ceil(threads).max(1);
    let results: Vec<Result<String, String>> = std::thread::scope(|s| {
        let handles: Vec<_> = rows
            .chunks(chunk)
            .map(|c| s.spawn(move || c.iter().map(|r| work(r)).collect::<Vec<_>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    });

    let file =
        fs::File::create(&out).map_err(|e| format!("could not create {}: {e}", out.display()))?;
    let mut w = BufWriter::new(file);
    let werr = |e: io::Error| format!("could not write {}: {e}", out.display());
    w.write_all(b"url,final_url,status,fetched_at,search_hits,extract_count,extract\n")
        .map_err(werr)?;
    let mut missing = 0;
    for r in &results {
        match r {
            Ok(line) => w.write_all(line.as_bytes()).map_err(werr)?,
            Err(e) => {
                missing += 1;
                eprintln!("skipped {e}");
            }
        }
    }
    w.flush().map_err(werr)?;
    println!(
        "{} pages re-extracted to {}{}",
        results.len() - missing,
        out.display(),
        if missing > 0 {
            format!(" ({missing} unreadable, skipped)")
        } else {
            String::new()
        }
    );
    Ok(0)
}
