//! Sample rows from a saved crawl or CSV file, with optional live rechecking.

use crate::audit;
use crate::crawler::{self, Config, Event};
use crate::model::Crawl;
use crate::report;
use regex::{Regex, RegexBuilder};
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

/// Deterministic SplitMix64 pseudo-random number generator.
#[derive(Clone, Copy, Debug)]
pub struct SplitMix64(u64);

impl SplitMix64 {
    /// Creates a new SplitMix64 generator from `seed`.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// Advances the generator and returns the next 64-bit output.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// Comparison operator for a `--where` filter clause.
#[derive(Clone, Debug)]
pub enum WhereOp {
    /// Case-insensitive equality after trimming surrounding whitespace.
    Eq(String),
    /// Case-insensitive inequality after trimming surrounding whitespace.
    Ne(String),
    /// Case-insensitive regular expression match.
    Regex(Regex),
    /// Numeric strictly-greater-than comparison.
    Gt(f64),
    /// Numeric strictly-less-than comparison.
    Lt(f64),
}

/// A parsed `--where` filter bound to a specific column index.
#[derive(Clone, Debug)]
pub struct WhereClause {
    /// Zero-based index of the target column.
    pub col: usize,
    /// Operator and operand to evaluate against the cell value.
    pub op: WhereOp,
}

#[derive(Clone, Copy)]
enum OpKind {
    Eq,
    Ne,
    Regex,
    Gt,
    Lt,
}

fn split_where(expr: &str) -> Result<(&str, OpKind, &str), String> {
    let mut best: Option<(usize, usize, OpKind)> = None;
    let mut consider = |pat: &str, kind: OpKind| {
        if let Some(pos) = expr.find(pat) {
            let replace = match best {
                None => true,
                Some((bpos, blen, _)) => pos < bpos || (pos == bpos && pat.len() > blen),
            };
            if replace {
                best = Some((pos, pat.len(), kind));
            }
        }
    };
    consider("!=", OpKind::Ne);
    consider("=", OpKind::Eq);
    consider("~", OpKind::Regex);
    consider(">", OpKind::Gt);
    consider("<", OpKind::Lt);

    let Some((pos, len, kind)) = best else {
        return Err(format!(
            "invalid --where '{expr}': expected COL=VALUE, COL!=VALUE, COL~REGEX, COL>NUM or COL<NUM"
        ));
    };
    let col = expr[..pos].trim();
    if col.is_empty() {
        return Err(format!("invalid --where '{expr}': missing column name"));
    }
    let rhs = &expr[pos + len..];
    Ok((col, kind, rhs))
}

fn find_column(headers: &[String], name: &str) -> Option<usize> {
    headers.iter().position(|h| h.trim() == name).or_else(|| {
        headers
            .iter()
            .position(|h| h.trim().eq_ignore_ascii_case(name))
    })
}

fn find_first_column(headers: &[String], exact: &[&str], fallback_lower: &[&str]) -> Option<usize> {
    exact
        .iter()
        .find_map(|name| headers.iter().position(|h| h.trim() == *name))
        .or_else(|| {
            fallback_lower.iter().find_map(|name| {
                headers
                    .iter()
                    .position(|h| h.trim().eq_ignore_ascii_case(name))
            })
        })
}

impl WhereClause {
    /// Parses a `--where` expression against `headers`.
    ///
    /// Column names match ignoring case. Returns an error listing available columns
    /// when the column is unknown.
    pub fn parse(expr: &str, headers: &[String]) -> Result<Self, String> {
        let (col_name, kind, rhs) = split_where(expr)?;
        let col = find_column(headers, col_name).ok_or_else(|| {
            format!(
                "unknown column '{col_name}' (available: {})",
                headers.join(", ")
            )
        })?;
        let op = match kind {
            OpKind::Eq => WhereOp::Eq(rhs.trim().to_lowercase()),
            OpKind::Ne => WhereOp::Ne(rhs.trim().to_lowercase()),
            OpKind::Regex => {
                let re = RegexBuilder::new(rhs.trim())
                    .case_insensitive(true)
                    .build()
                    .map_err(|e| format!("invalid regex in --where '{expr}': {e}"))?;
                WhereOp::Regex(re)
            }
            OpKind::Gt => {
                let n = rhs
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| {
                        format!("invalid number '{}' in --where '{expr}'", rhs.trim())
                    })?;
                WhereOp::Gt(n)
            }
            OpKind::Lt => {
                let n = rhs
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| {
                        format!("invalid number '{}' in --where '{expr}'", rhs.trim())
                    })?;
                WhereOp::Lt(n)
            }
        };
        Ok(Self { col, op })
    }

    /// Returns `true` when `row` satisfies this filter clause.
    pub fn matches(&self, row: &[String]) -> bool {
        let cell = row.get(self.col).map(|s| s.as_str()).unwrap_or("");
        match &self.op {
            WhereOp::Eq(v) => cell.trim().to_lowercase() == *v,
            WhereOp::Ne(v) => cell.trim().to_lowercase() != *v,
            WhereOp::Regex(re) => re.is_match(cell),
            WhereOp::Gt(limit) => cell
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .is_some_and(|v| v > *limit),
            WhereOp::Lt(limit) => cell
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .is_some_and(|v| v < *limit),
        }
    }
}

/// Tabular CSV data with a header row and data rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    /// Column names from the header row.
    pub headers: Vec<String>,
    /// Data rows in file order.
    pub rows: Vec<Vec<String>>,
}

/// Parses CSV text using the repository's shared quoting rules into a [`Table`].
pub fn parse_csv_table(text: &str) -> Result<Table, String> {
    let trimmed = text.trim_start_matches('\u{feff}');
    let mut records = crate::migrate::csv_records(trimmed).into_iter();
    let Some(headers) = records.next() else {
        return Err("CSV input is empty (no header row)".into());
    };
    if headers.is_empty() || (headers.len() == 1 && headers[0].trim().is_empty()) {
        return Err("CSV input is empty (no header row)".into());
    }
    let rows = records
        .filter(|r| !(r.is_empty() || (r.len() == 1 && r[0].is_empty())))
        .collect();
    Ok(Table { headers, rows })
}

/// Loads either a saved crawl (`*.shoutingtoad`) or a CSV file into a [`Table`].
pub fn load_table(path: &Path) -> Result<Table, String> {
    let is_crawl = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("shoutingtoad"));
    if is_crawl {
        let crawl = Crawl::load(path)?;
        let audit = audit::run(&crawl);
        let bytes = report::internal_csv_to(Vec::new(), &crawl, &audit)
            .map_err(|e| format!("could not format crawl rows: {e}"))?;
        let text =
            String::from_utf8(bytes).map_err(|e| format!("crawl CSV is not valid UTF-8: {e}"))?;
        parse_csv_table(&text)
    } else {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        parse_csv_table(&text)
    }
}

/// Selects up to `n` indices from `matched` using Fisher-Yates driven by SplitMix64,
/// returning the chosen indices sorted in their original file order.
pub fn sample_indices(matched: &[usize], n: usize, seed: u64) -> Vec<usize> {
    let mut pool = matched.to_vec();
    let mut rng = SplitMix64::new(seed);
    for i in (1..pool.len()).rev() {
        let j = (rng.next_u64() % (i as u64 + 1)) as usize;
        pool.swap(i, j);
    }
    pool.truncate(n);
    pool.sort_unstable();
    pool
}

/// Options for running the `sample` command.
#[derive(Clone, Debug)]
pub struct SampleOptions {
    /// Path to a saved crawl (`.shoutingtoad`) or CSV file.
    pub input: PathBuf,
    /// Filter expressions (`COL=VALUE`, `COL!=VALUE`, `COL~REGEX`, `COL>NUM`, `COL<NUM`).
    pub wheres: Vec<String>,
    /// Maximum number of rows to sample.
    pub n: usize,
    /// Seed for the deterministic SplitMix64 sampler.
    pub seed: u64,
    /// Whether to re-fetch each sampled URL live and append comparison columns.
    pub recheck: bool,
    /// Optional output CSV file path (writes to stdout when `None`).
    pub out: Option<PathBuf>,
    /// Optional column name holding the URL (defaults to `Address`, `url`, or `URL`).
    pub url_column: Option<String>,
    /// Custom user agent used with `--recheck`.
    pub user_agent: Option<String>,
    /// Request timeout in seconds used with `--recheck`.
    pub timeout_secs: Option<u64>,
    /// Per-host delay in milliseconds used with `--recheck`.
    pub delay_ms: Option<u64>,
}

impl Default for SampleOptions {
    fn default() -> Self {
        Self {
            input: PathBuf::new(),
            wheres: Vec::new(),
            n: 20,
            seed: 1,
            recheck: false,
            out: None,
            url_column: None,
            user_agent: None,
            timeout_secs: None,
            delay_ms: None,
        }
    }
}

/// Summary counts produced by [`run_sample`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SampleSummary {
    /// Number of rows matching `--where`.
    pub matched: usize,
    /// Number of rows selected in the sample.
    pub sampled: usize,
    /// Number of sampled rows where status or title changed during `--recheck`, if enabled.
    pub changed: Option<usize>,
}

const RECHECK_HEADERS: [&str; 8] = [
    "new_status",
    "new_final_url",
    "new_title",
    "new_h1",
    "new_canonical",
    "new_word_count",
    "new_error_class",
    "changed",
];

fn final_url_for(ctx: &audit::Ctx<'_>, page: &crate::model::Page) -> String {
    if !page.is_redirect() {
        return page.url.clone();
    }
    match ctx.follow(&page.url) {
        (Some(f), _, false) => f.url.clone(),
        (None, _, false) => {
            let mut cur = page;
            while let Some(next) = cur.redirect_to.as_deref() {
                match ctx.page(next) {
                    Some(n) if n.is_redirect() => cur = n,
                    _ => return next.to_string(),
                }
            }
            cur.url.clone()
        }
        (_, _, true) => String::new(),
    }
}

fn recheck_urls(urls: &[String], opts: &SampleOptions) -> Result<Crawl, String> {
    let mut fetch_urls = Vec::new();
    for raw in urls {
        if let Ok(u) = crawler::normalize_url(raw) {
            fetch_urls.push(u.to_string());
        }
    }
    let mut crawl = Crawl::default();
    if fetch_urls.is_empty() {
        return Ok(crawl);
    }
    let mut cfg = Config {
        threads: 4,
        check_external: false,
        check_resources: false,
        ai_bots: false,
        crawl_sitemaps: false,
        tech: false,
        ..Default::default()
    };
    if let Some(ua) = &opts.user_agent {
        cfg.user_agent = ua.clone();
    }
    if let Some(t) = opts.timeout_secs {
        cfg.timeout_secs = t;
    }
    if let Some(d) = opts.delay_ms {
        cfg.delay_ms = d;
    }
    let handle = crawler::start(fetch_urls, true, cfg)?;
    for ev in handle.rx.iter() {
        match ev {
            Event::Page(p) => crawl.pages.push(*p),
            Event::Finished => break,
            _ => {}
        }
    }
    Ok(crawl)
}

fn recheck_cells(
    ctx: &audit::Ctx<'_>,
    raw_url: &str,
    old_row: &[String],
    status_col: Option<usize>,
    title_col: Option<usize>,
) -> [String; 8] {
    let norm = crawler::normalize_url(raw_url).ok().map(|u| u.to_string());
    let page = norm.as_deref().and_then(|u| ctx.page(u));

    let (
        new_status,
        new_final_url,
        new_title,
        new_h1,
        new_canonical,
        new_word_count,
        new_error_class,
    ) = match page {
        None => (
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            if raw_url.trim().is_empty() {
                String::new()
            } else {
                "other".to_string()
            },
        ),
        Some(p) if p.status == 0 => {
            let err = p
                .error_class
                .map(|c| c.label().to_string())
                .unwrap_or_else(|| {
                    if p.blocked_by_robots {
                        "blocked_by_robots".to_string()
                    } else {
                        "other".to_string()
                    }
                });
            (
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                err,
            )
        }
        Some(p) => (
            p.status.to_string(),
            final_url_for(ctx, p),
            p.title().to_string(),
            p.h1().to_string(),
            p.canonical().to_string(),
            p.word_count().to_string(),
            p.error_class
                .map(|c| c.label().to_string())
                .unwrap_or_default(),
        ),
    };

    let status_diff = status_col.map(|idx| {
        let old = old_row.get(idx).map(|s| s.trim()).unwrap_or("");
        let old_cmp = if old == "0" { "" } else { old };
        old_cmp != new_status
    });
    let title_diff = title_col.map(|idx| {
        let old = old_row.get(idx).map(|s| s.trim()).unwrap_or("");
        old != new_title.trim()
    });
    let changed = match (status_diff, title_diff) {
        (None, None) => String::new(),
        (s, t) => {
            if s.unwrap_or(false) || t.unwrap_or(false) {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
    };

    [
        new_status,
        new_final_url,
        new_title,
        new_h1,
        new_canonical,
        new_word_count,
        new_error_class,
        changed,
    ]
}

/// Runs filtering, sampling and optional rechecking, writing CSV output to `writer`.
pub fn run_sample(opts: &SampleOptions, writer: &mut dyn Write) -> Result<SampleSummary, String> {
    let table = load_table(&opts.input)?;
    let clauses: Vec<WhereClause> = opts
        .wheres
        .iter()
        .map(|expr| WhereClause::parse(expr, &table.headers))
        .collect::<Result<Vec<_>, _>>()?;

    let url_col = match &opts.url_column {
        Some(name) => Some(find_column(&table.headers, name).ok_or_else(|| {
            format!(
                "unknown URL column '{name}' (available: {})",
                table.headers.join(", ")
            )
        })?),
        None if opts.recheck => Some(
            find_first_column(
                &table.headers,
                &["Address", "url", "URL"],
                &["address", "url"],
            )
            .ok_or_else(|| {
                format!(
                    "could not find a URL column (tried Address, url, URL; available: {})",
                    table.headers.join(", ")
                )
            })?,
        ),
        None => None,
    };

    let matched: Vec<usize> = table
        .rows
        .iter()
        .enumerate()
        .filter(|(_, row)| clauses.iter().all(|c| c.matches(row)))
        .map(|(i, _)| i)
        .collect();
    let chosen = sample_indices(&matched, opts.n, opts.seed);

    let mut out_headers: Vec<&str> = table.headers.iter().map(|s| s.as_str()).collect();
    if opts.recheck {
        out_headers.extend(RECHECK_HEADERS);
    }
    writer
        .write_all(report::csv_row(&out_headers).as_bytes())
        .map_err(|e| format!("could not write output: {e}"))?;

    let (recheck_crawl, status_col, title_col) = if opts.recheck {
        let col = url_col.expect("url_col resolved when recheck is true");
        let urls: Vec<String> = chosen
            .iter()
            .map(|&idx| {
                table.rows[idx]
                    .get(col)
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default()
            })
            .collect();
        let crawl = recheck_urls(&urls, opts)?;
        let status_col = find_first_column(
            &table.headers,
            &["Status Code", "status", "Status"],
            &["status code", "status"],
        );
        let title_col = find_first_column(
            &table.headers,
            &["Title 1", "title", "Title"],
            &["title 1", "title"],
        );
        (Some(crawl), status_col, title_col)
    } else {
        (None, None, None)
    };

    let ctx = recheck_crawl.as_ref().map(audit::Ctx::urls_only);
    let mut changed_count = 0usize;
    let col_count = table.headers.len();

    for &idx in &chosen {
        let row = &table.rows[idx];
        let mut cells: Vec<&str> = Vec::with_capacity(col_count + if opts.recheck { 8 } else { 0 });
        for c in 0..col_count {
            cells.push(row.get(c).map(|s| s.as_str()).unwrap_or(""));
        }
        let extra = if let Some(ctx) = &ctx {
            let col = url_col.expect("url_col resolved when recheck is true");
            let raw_url = row.get(col).map(|s| s.as_str()).unwrap_or("");
            let extra = recheck_cells(ctx, raw_url, row, status_col, title_col);
            if extra[7] == "true" {
                changed_count += 1;
            }
            Some(extra)
        } else {
            None
        };
        if let Some(extra) = &extra {
            for s in extra {
                cells.push(s.as_str());
            }
        }
        writer
            .write_all(report::csv_row(&cells).as_bytes())
            .map_err(|e| format!("could not write output: {e}"))?;
    }
    writer
        .flush()
        .map_err(|e| format!("could not flush output: {e}"))?;

    Ok(SampleSummary {
        matched: matched.len(),
        sampled: chosen.len(),
        changed: opts.recheck.then_some(changed_count),
    })
}

/// CLI entry point for `shouting-toad sample`.
pub fn cli(args: &[String]) -> Result<i32, String> {
    let mut opts = SampleOptions::default();
    let mut input: Option<PathBuf> = None;
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match a.as_str() {
            "--where" => opts.wheres.push(val("--where")?),
            "-n" => {
                opts.n = val("-n")?
                    .parse::<usize>()
                    .map_err(|_| "-n must be a number".to_string())?;
            }
            "--seed" => {
                opts.seed = val("--seed")?
                    .parse::<u64>()
                    .map_err(|_| "--seed must be a number".to_string())?;
            }
            "--recheck" => opts.recheck = true,
            "--out" => opts.out = Some(PathBuf::from(val("--out")?)),
            "--url-column" => opts.url_column = Some(val("--url-column")?),
            "--user-agent" => opts.user_agent = Some(val("--user-agent")?),
            "--timeout" => {
                opts.timeout_secs = Some(
                    val("--timeout")?
                        .parse::<u64>()
                        .map_err(|_| "--timeout must be a number".to_string())?,
                );
            }
            "--delay" => {
                opts.delay_ms = Some(
                    val("--delay")?
                        .parse::<u64>()
                        .map_err(|_| "--delay must be a number".to_string())?,
                );
            }
            s if s.starts_with('-') => return Err(format!("unknown option '{s}' for sample")),
            s if input.is_none() => input = Some(PathBuf::from(s)),
            s => return Err(format!("unexpected argument '{s}'")),
        }
    }
    opts.input = input.ok_or("sample needs a saved crawl (.shoutingtoad) or CSV file")?;

    let summary = if let Some(out_path) = &opts.out {
        if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = File::create(out_path)
            .map_err(|e| format!("could not create {}: {e}", out_path.display()))?;
        let mut w = BufWriter::new(file);
        run_sample(&opts, &mut w)?
    } else {
        let stdout = io::stdout();
        let mut w = BufWriter::new(stdout.lock());
        run_sample(&opts, &mut w)?
    };

    eprintln!(
        "Matched {} rows, sampled {} (seed {})",
        summary.matched, summary.sampled, opts.seed
    );
    if let Some(changed) = summary.changed {
        eprintln!("Rechecked {}: {changed} changed", summary.sampled);
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn splitmix_step(state: &mut u64) -> u64 {
        *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[test]
    fn splitmix_is_deterministic() {
        let mut rng = SplitMix64::new(1);
        let mut state = 1u64;
        let expected_first = splitmix_step(&mut state);
        let expected_second = splitmix_step(&mut state);
        let expected_third = splitmix_step(&mut state);
        assert_eq!(rng.next_u64(), expected_first);
        assert_eq!(rng.next_u64(), expected_second);
        assert_eq!(rng.next_u64(), expected_third);
        // Reference first output for seed 1 from the SplitMix64 formula.
        assert_eq!(expected_first, 0x910A_2DEC_8902_5CC1);
    }

    #[test]
    fn same_seed_same_sample() {
        let matched: Vec<usize> = (0..100).collect();
        let a = sample_indices(&matched, 20, 7);
        let b = sample_indices(&matched, 20, 7);
        assert_eq!(a, b);
        assert_eq!(a.len(), 20);
    }

    #[test]
    fn different_seed_differs() {
        let matched: Vec<usize> = (0..100).collect();
        let a = sample_indices(&matched, 20, 1);
        let b = sample_indices(&matched, 20, 2);
        assert_ne!(a, b);
    }

    #[test]
    fn output_keeps_file_order() {
        let matched: Vec<usize> = (0..100).collect();
        let chosen = sample_indices(&matched, 20, 42);
        assert!(chosen.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn where_operators() {
        let headers = vec![
            "Address".to_string(),
            "Status Code".to_string(),
            "Word Count".to_string(),
            "Title 1".to_string(),
        ];
        let rows = [
            vec![
                "https://example.com/a".into(),
                "200".into(),
                "150".into(),
                "Home Page".into(),
            ],
            vec![
                "https://example.com/b".into(),
                "404".into(),
                "20".into(),
                "Not Found".into(),
            ],
            vec![
                "https://example.com/c".into(),
                "200".into(),
                "N/A".into(),
                "Landing Page".into(),
            ],
        ];

        let eq = WhereClause::parse("status code = 200", &headers).unwrap();
        assert!(eq.matches(&rows[0]));
        assert!(!eq.matches(&rows[1]));

        let ne = WhereClause::parse("Title 1 != not found", &headers).unwrap();
        assert!(ne.matches(&rows[0]));
        assert!(!ne.matches(&rows[1]));

        let re = WhereClause::parse("Title 1~landing", &headers).unwrap();
        assert!(!re.matches(&rows[0]));
        assert!(re.matches(&rows[2]));

        let gt = WhereClause::parse("Word Count>100", &headers).unwrap();
        assert!(gt.matches(&rows[0]));
        assert!(!gt.matches(&rows[1]));
        assert!(!gt.matches(&rows[2])); // non-numbers never match

        let lt = WhereClause::parse("Word Count<50", &headers).unwrap();
        assert!(!lt.matches(&rows[0]));
        assert!(lt.matches(&rows[1]));
        assert!(!lt.matches(&rows[2])); // non-numbers never match

        // Repeated clauses: all must match.
        let clauses = [eq, gt];
        let matched: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| clauses.iter().all(|c| c.matches(r)))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(matched, vec![0]);
    }

    #[test]
    fn unknown_column_lists_columns() {
        let headers = vec!["Address".to_string(), "Status Code".to_string()];
        let err = WhereClause::parse("Bogus=1", &headers).unwrap_err();
        assert!(err.contains("Address"), "{err}");
        assert!(err.contains("Status Code"), "{err}");
    }

    #[test]
    fn n_larger_than_matches_returns_all() {
        let matched = vec![1, 4, 9];
        let chosen = sample_indices(&matched, 20, 1);
        assert_eq!(chosen, vec![1, 4, 9]);
    }

    #[test]
    fn quoted_fields_round_trip() {
        let csv_in = "Address,Title 1\n\"https://example.com/a\",\"Hello, \"\"World\"\"\"\n";
        let table = parse_csv_table(csv_in).unwrap();
        assert_eq!(table.rows.len(), 1);
        assert_eq!(table.rows[0][1], "Hello, \"World\"");

        let dir = std::env::temp_dir().join(format!("st-sample-rt-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("in.csv");
        std::fs::write(&path, csv_in).unwrap();
        let mut out = Vec::new();
        let opts = SampleOptions {
            input: path.clone(),
            n: 10,
            seed: 1,
            ..Default::default()
        };
        let summary = run_sample(&opts, &mut out).unwrap();
        assert_eq!(summary.matched, 1);
        assert_eq!(summary.sampled, 1);
        let out_text = String::from_utf8(out).unwrap();
        let round = parse_csv_table(&out_text).unwrap();
        assert_eq!(round.rows[0][1], "Hello, \"World\"");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
