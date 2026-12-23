//! `page-data`: join Search Console, GA4 and Bing CSV exports to the pages of a saved crawl.

use crate::audit::{self, Audit, Kind, Priority};
use crate::checks::catalogue;
use crate::model::Crawl;
use crate::sample::Table;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use url::Url;

const HEADER: [&str; 15] = [
    "URL",
    "In Crawl",
    "Status",
    "Indexability",
    "High",
    "Medium",
    "Low",
    "Top Issues",
    "Clicks",
    "Impressions",
    "CTR",
    "Position",
    "Sessions",
    "Bing Clicks",
    "Bing Impressions",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Gsc,
    Ga4,
    Bing,
}

impl Source {
    fn option(self) -> &'static str {
        match self {
            Source::Gsc => "--gsc",
            Source::Ga4 => "--ga4",
            Source::Bing => "--bing",
        }
    }
}

/// One usable line of an export. A metric the file does not have is `None`, never 0.
#[derive(Clone, Debug, Default, PartialEq)]
struct Entry {
    page: String,
    clicks: Option<f64>,
    impressions: Option<f64>,
    position: Option<f64>,
    sessions: Option<f64>,
}

/// Totals of one page over all files.
#[derive(Clone, Debug, Default, PartialEq)]
struct Metrics {
    clicks: Option<f64>,
    impressions: Option<f64>,
    /// Sum of position times weight, and the sum of the weights (the impressions).
    position: Option<(f64, f64)>,
    sessions: Option<f64>,
    bing_clicks: Option<f64>,
    bing_impressions: Option<f64>,
}

fn add(total: &mut Option<f64>, value: Option<f64>) {
    if let Some(v) = value {
        *total = Some(total.unwrap_or(0.0) + v);
    }
}

impl Metrics {
    fn add(&mut self, source: Source, e: &Entry) {
        match source {
            Source::Gsc => {
                add(&mut self.clicks, e.clicks);
                add(&mut self.impressions, e.impressions);
                if let Some(p) = e.position {
                    let weight = e.impressions.unwrap_or(1.0).max(1.0);
                    let (sum, weights) = self.position.unwrap_or_default();
                    self.position = Some((sum + p * weight, weights + weight));
                }
            }
            Source::Ga4 => add(&mut self.sessions, e.sessions),
            Source::Bing => {
                add(&mut self.bing_clicks, e.clicks);
                add(&mut self.bing_impressions, e.impressions);
            }
        }
    }

    fn cells(&self) -> [String; 7] {
        let ctr = match (self.clicks, self.impressions) {
            (Some(c), Some(i)) if i > 0.0 => Some(c / i * 100.0),
            _ => None,
        };
        [
            number(self.clicks, 0),
            number(self.impressions, 0),
            number(ctr, 2),
            number(self.position.map(|(sum, weights)| sum / weights), 1),
            number(self.sessions, 0),
            number(self.bing_clicks, 0),
            number(self.bing_impressions, 0),
        ]
    }

    fn sort_key(&self) -> [f64; 4] {
        [
            self.clicks,
            self.sessions,
            self.bing_clicks,
            self.impressions,
        ]
        .map(|v| v.unwrap_or(0.0))
    }
}

/// At most `decimals` decimals, without trailing zeros. Empty for a missing value.
fn number(v: Option<f64>, decimals: usize) -> String {
    let Some(v) = v else {
        return String::new();
    };
    let s = format!("{v:.decimals$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

/// `1,234`, `12.5`, `3,4` (decimal comma) and `<1` (as 1). `None` when it is not a number.
fn parse_number(cell: &str) -> Option<f64> {
    let s: String = cell.chars().filter(|c| !c.is_whitespace()).collect();
    let s = s.trim_start_matches('<');
    let thousands = s
        .split('.')
        .next()
        .is_some_and(|whole| whole.split(',').skip(1).all(|group| group.len() == 3));
    let s = if thousands {
        s.replace(',', "")
    } else {
        s.replace(',', ".")
    };
    s.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

/// The first table of an export: GA4 puts `#` comment lines above it and more tables below.
fn first_table(text: &str) -> Result<Table, String> {
    let skip = |l: &&str| l.trim().is_empty() || l.starts_with('#');
    let table: Vec<&str> = text
        .trim_start_matches('\u{feff}')
        .lines()
        .skip_while(skip)
        .take_while(|l| !skip(l))
        .collect();
    crate::sample::parse_csv_table(&table.join("\n"))
}

fn read_export(source: Source, name: &str, text: &str) -> Result<Vec<Entry>, String> {
    let table = first_table(text).map_err(|e| format!("{name}: {e}"))?;
    let headers: Vec<String> = table
        .headers
        .iter()
        .map(|h| h.trim().to_lowercase())
        .collect();
    let find = |test: &dyn Fn(&str) -> bool| headers.iter().position(|h| test(h));

    let page = find(&|h| ["page", "url", "address"].iter().any(|w| h.contains(w))).unwrap_or(0);
    let mut clicks = find(&|h| h.contains("click"));
    let mut impressions = find(&|h| h.contains("impression"));
    let mut position = find(&|h| h.contains("position"));
    let sessions = find(&|h| h == "sessions")
        .or_else(|| {
            find(&|h| h.contains("sessions") && !h.contains("per") && !h.contains("engaged"))
        })
        .or_else(|| find(&|h| h == "views"));

    // Search Console translates the headers but keeps the order.
    if source == Source::Gsc && headers.len() == 5 && (clicks.is_none() || impressions.is_none()) {
        (clicks, impressions, position) = (Some(1), Some(2), Some(4));
    }
    let missing = match source {
        Source::Ga4 if sessions.is_none() => Some("sessions"),
        Source::Gsc | Source::Bing if clicks.is_none() && impressions.is_none() => {
            Some("clicks or impressions")
        }
        _ => None,
    };
    if let Some(missing) = missing {
        return Err(format!(
            "{} {name}: no {missing} column (found: {})",
            source.option(),
            table.headers.join(", ")
        ));
    }

    let value = |row: &[String], col: Option<usize>| {
        col.and_then(|c| row.get(c)).and_then(|s| parse_number(s))
    };
    Ok(table
        .rows
        .iter()
        .filter_map(|row| {
            let url = row.get(page)?.trim();
            // GA4 has a total row without a page and a "(not set)" row
            if url.is_empty() || url == "(not set)" {
                return None;
            }
            Some(Entry {
                page: url.to_string(),
                clicks: value(row, clicks),
                impressions: value(row, impressions),
                position: value(row, position),
                sessions: value(row, sessions),
            })
        })
        .collect())
}

/// Full URL of a page as an export names it: a URL, a path (GA4) or a host plus path.
fn page_url(page: &str, origin: Option<&Url>) -> Option<Url> {
    if page.starts_with('/') {
        let mut u = origin?.join(page).ok()?;
        u.set_fragment(None);
        return Some(u);
    }
    let host = page.split('/').next().unwrap_or_default();
    if !page.contains("://") && (!host.contains('.') || host.contains(char::is_whitespace)) {
        return None;
    }
    crate::crawler::normalize_url(page).ok()
}

/// The URL without its scheme, `www.` and one trailing slash.
fn loose_key(u: &Url) -> String {
    let host = u.host_str().unwrap_or_default();
    let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
    let path = u.path().strip_suffix('/').unwrap_or(u.path());
    let query = u.query().map(|q| format!("?{q}")).unwrap_or_default();
    format!(
        "{}{port}{path}{query}",
        host.strip_prefix("www.").unwrap_or(host)
    )
}

/// Finds the crawled page for a URL: the exact one first, then a loose match.
struct PageIndex {
    exact: HashMap<String, usize>,
    loose: HashMap<String, usize>,
    origin: Option<Url>,
}

impl PageIndex {
    fn new(crawl: &Crawl) -> Self {
        let mut exact = HashMap::new();
        let mut loose: HashMap<String, usize> = HashMap::new();
        for (i, p) in crawl
            .pages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.is_internal)
        {
            let Ok(u) = crate::crawler::normalize_url(&p.url) else {
                continue;
            };
            loose
                .entry(loose_key(&u))
                .and_modify(|old| {
                    if p.status == 200 && crawl.pages[*old].status != 200 {
                        *old = i;
                    }
                })
                .or_insert(i);
            exact.entry(u.to_string()).or_insert(i);
        }
        // a list crawl has no start URL: use its first page
        let origin = std::iter::once(crawl.start_url.as_str())
            .chain(crawl.pages.iter().map(|p| p.url.as_str()))
            .find_map(|u| Url::parse(u).ok().filter(|u| u.has_host()));
        PageIndex {
            exact,
            loose,
            origin,
        }
    }

    fn find(&self, u: &Url) -> Option<usize> {
        self.exact
            .get(u.as_str())
            .or_else(|| self.loose.get(&loose_key(u)))
            .copied()
    }
}

struct Joined {
    csv: String,
    rows: usize,
    not_in_crawl: usize,
    skipped: usize,
}

fn join(crawl: &Crawl, audit: &Audit, files: &[(Source, Vec<Entry>)]) -> Joined {
    let index = PageIndex::new(crawl);
    let mut crawled: HashMap<usize, Metrics> = HashMap::new();
    let mut unknown: HashMap<String, Metrics> = HashMap::new();
    let mut skipped = 0;
    for (source, entries) in files {
        for e in entries {
            let Some(u) = page_url(&e.page, index.origin.as_ref()) else {
                skipped += 1;
                continue;
            };
            let metrics = match index.find(&u) {
                Some(i) => crawled.entry(i).or_default(),
                None => unknown.entry(u.to_string()).or_default(),
            };
            metrics.add(*source, e);
        }
    }
    // pages search engines may show, without any traffic
    for (i, p) in crawl.pages.iter().enumerate() {
        if audit::indexable(p) {
            crawled.entry(i).or_default();
        }
    }

    let not_in_crawl = unknown.len();
    let mut rows: Vec<(String, Option<usize>, Metrics)> = crawled
        .into_iter()
        .map(|(i, m)| (crawl.pages[i].url.clone(), Some(i), m))
        .chain(unknown.into_iter().map(|(u, m)| (u, None, m)))
        .collect();
    rows.sort_by(|a, b| {
        b.2.sort_key()
            .partial_cmp(&a.2.sort_key())
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut csv = crate::report::csv_row(&HEADER);
    for (url, page, metrics) in &rows {
        let mut cells = vec![url.clone()];
        cells.extend(match page {
            Some(i) => page_cells(crawl, audit, *i),
            None => ["no", "", "", "", "", "", ""].map(String::from),
        });
        cells.extend(metrics.cells());
        let cells: Vec<&str> = cells.iter().map(String::as_str).collect();
        csv.push_str(&crate::report::csv_row(&cells));
    }
    Joined {
        csv,
        rows: rows.len(),
        not_in_crawl,
        skipped,
    }
}

/// From "In Crawl" to "Top Issues" for a crawled page.
fn page_cells(crawl: &Crawl, audit: &Audit, i: usize) -> [String; 7] {
    let page = &crawl.pages[i];
    let cat = catalogue();
    let mut issues: Vec<usize> = audit
        .page_issues
        .get(i)
        .into_iter()
        .flatten()
        .copied()
        .filter(|&c| cat[c].kind == Kind::Issue)
        .collect();
    issues.sort_by_key(|&c| (cat[c].priority, c));
    let count = |p: Priority| {
        issues
            .iter()
            .filter(|&&c| cat[c].priority == p)
            .count()
            .to_string()
    };
    // many names only make sense with their category ("Page Titles: Duplicate")
    let top: Vec<String> = issues
        .iter()
        .take(3)
        .map(|&c| format!("{}: {}", cat[c].category, cat[c].name))
        .collect();
    [
        "yes".to_string(),
        page.status.to_string(),
        audit::indexability_label(page).to_string(),
        count(Priority::High),
        count(Priority::Medium),
        count(Priority::Low),
        top.join(" | "),
    ]
}

/// `shouting-toad page-data`: no network, only the saved crawl and the exports.
pub fn cli(args: &[String]) -> Result<i32, String> {
    let mut crawl_path: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut exports: Vec<(Source, PathBuf)> = Vec::new();

    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        let mut val = || {
            it.next()
                .map(PathBuf::from)
                .ok_or_else(|| format!("{a} needs a value"))
        };
        match a.as_str() {
            "--gsc" => exports.push((Source::Gsc, val()?)),
            "--ga4" => exports.push((Source::Ga4, val()?)),
            "--bing" => exports.push((Source::Bing, val()?)),
            "--out" => out = Some(val()?),
            s if s.starts_with('-') => return Err(format!("unknown option '{s}' for page-data")),
            s if crawl_path.is_none() => crawl_path = Some(PathBuf::from(s)),
            s => return Err(format!("unexpected argument '{s}'")),
        }
    }
    let crawl_path = crawl_path.ok_or("page-data needs a saved crawl (.shoutingtoad)")?;
    if exports.is_empty() {
        return Err("page-data needs at least one export: --gsc, --ga4 or --bing <CSV>".into());
    }

    let mut files = Vec::new();
    for (source, path) in &exports {
        files.push((*source, load_export(*source, path)?));
    }
    let crawl = Crawl::load(&crawl_path)?;
    let audit = audit::run(&crawl);
    let joined = join(&crawl, &audit, &files);

    let target = match &out {
        Some(path) => {
            std::fs::write(path, &joined.csv)
                .map_err(|e| format!("could not write {}: {e}", path.display()))?;
            path.display().to_string()
        }
        None => {
            std::io::stdout()
                .write_all(joined.csv.as_bytes())
                .map_err(|e| format!("could not write to stdout: {e}"))?;
            "stdout".to_string()
        }
    };
    eprintln!(
        "Wrote {} rows to {target} (in the exports but not in the crawl: {})",
        joined.rows, joined.not_in_crawl
    );
    if joined.skipped > 0 {
        eprintln!("skipped {} rows without a usable URL", joined.skipped);
    }
    Ok(0)
}

fn load_export(source: Source, path: &Path) -> Result<Vec<Entry>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    read_export(source, &path.display().to_string(), &text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Page;

    fn page(id: usize, url: &str, status: u16) -> Page {
        Page {
            id,
            url: url.into(),
            is_internal: true,
            status,
            ..Default::default()
        }
    }

    fn crawl(pages: Vec<Page>) -> Crawl {
        Crawl {
            start_url: "https://e.com/".into(),
            pages,
            ..Default::default()
        }
    }

    fn rows(crawl: &Crawl, files: &[(Source, &str)]) -> Vec<String> {
        let files: Vec<_> = files
            .iter()
            .map(|(s, text)| (*s, read_export(*s, "x.csv", text).unwrap()))
            .collect();
        let joined = join(crawl, &audit::run(crawl), &files);
        joined.csv.lines().skip(1).map(String::from).collect()
    }

    #[test]
    fn numbers() {
        for (cell, want) in [
            ("1234", Some(1234.0)),
            ("1,234", Some(1234.0)),
            ("1,234,567.5", Some(1234567.5)),
            ("12.5", Some(12.5)),
            ("3,4", Some(3.4)),
            ("<1", Some(1.0)),
            ("0", Some(0.0)),
            ("", None),
            ("n/a", None),
        ] {
            assert_eq!(parse_number(cell), want, "{cell:?}");
        }
        assert_eq!(number(Some(12.50), 2), "12.5");
        assert_eq!(number(Some(100.0), 0), "100");
        assert_eq!(number(Some(3.0), 1), "3");
        assert_eq!(number(None, 1), "");
    }

    #[test]
    fn search_console_headers_in_english_and_german() {
        let want = Entry {
            page: "https://e.com/a".into(),
            clicks: Some(7.0),
            impressions: Some(100.0),
            position: Some(3.4),
            sessions: None,
        };
        for header in [
            "Top pages,Clicks,Impressions,CTR,Position",
            "Die h\u{e4}ufigsten Seiten,Klicks,Impressionen,CTR,Position",
        ] {
            let text = format!("\u{feff}{header}\nhttps://e.com/a,7,100,7%,3.4\n");
            assert_eq!(
                read_export(Source::Gsc, "x.csv", &text).unwrap(),
                std::slice::from_ref(&want),
                "{header}"
            );
        }
    }

    #[test]
    fn ga4_comments_total_row_and_second_table() {
        let text = "# ----\n# Landing page\n# ----\n\nLanding page,Sessions,Sessions per user\n\
                    ,30,1\n/a?x=1,20,1\n(not set),10,1\n\n# Next\nDate,Sessions\n0001,5\n";
        let got = read_export(Source::Ga4, "x.csv", text).unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(
            (got[0].page.as_str(), got[0].sessions),
            ("/a?x=1", Some(20.0))
        );
    }

    #[test]
    fn a_missing_column_names_the_file_and_its_headers() {
        let err = read_export(Source::Ga4, "ga.csv", "Page,Users\n/a,1\n").unwrap_err();
        assert_eq!(err, "--ga4 ga.csv: no sessions column (found: Page, Users)");
    }

    #[test]
    fn exact_match_wins_over_the_loose_one() {
        let c = crawl(vec![
            page(0, "http://e.com/a", 301),
            page(1, "https://www.e.com/a/", 200),
        ]);
        let gsc = "Page,Clicks,Impressions,CTR,Position\n\
                   http://e.com/a,1,10,10%,1\nhttps://e.com/a,2,10,20%,1\n";
        let got = rows(&c, &[(Source::Gsc, gsc)]);
        assert_eq!(got.len(), 2, "{got:?}");
        // no exact page: the 200 one of the two loose matches
        assert!(
            got[0].starts_with("https://www.e.com/a/,yes,200,"),
            "{got:?}"
        );
        assert!(got[0].contains(",2,10,20,1,"), "{got:?}");
        assert!(
            got[1].starts_with("http://e.com/a,yes,301,Redirected,"),
            "{got:?}"
        );
    }

    #[test]
    fn duplicates_add_up_and_position_is_weighted() {
        let c = crawl(vec![page(0, "https://e.com/a", 200)]);
        let gsc = "Page,Clicks,Impressions,CTR,Position\n\
                   https://e.com/a#x,1,100,1%,2\nhttps://e.com/a,2,300,0.67%,6\n";
        let got = rows(
            &c,
            &[
                (Source::Gsc, gsc),
                (Source::Ga4, "Page path,Views\n/a,\"1,200\"\n"),
            ],
        );
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].ends_with(",3,400,0.75,5,1200,,"), "{got:?}");
    }

    #[test]
    fn sorted_by_clicks_with_uncrawled_pages_kept_and_junk_skipped() {
        let c = crawl(vec![
            page(0, "https://e.com/a", 200),
            page(1, "https://e.com/b", 404),
        ]);
        let bing = "Page,Impressions,Clicks\nhttps://e.com/b,5,9\n";
        let gsc = "Page,Clicks,Impressions,CTR,Position\n\
                   https://e.com/a,1,1,,1\nhttps://e.com/gone,8,9,,1\nHome page,3,3,,1\n";
        let files = [
            (Source::Gsc, read_export(Source::Gsc, "g", gsc).unwrap()),
            (Source::Bing, read_export(Source::Bing, "b", bing).unwrap()),
        ];
        let joined = join(&c, &audit::run(&c), &files);
        let urls: Vec<&str> = joined
            .csv
            .lines()
            .skip(1)
            .map(|l| l.split(',').next().unwrap())
            .collect();
        assert_eq!(
            urls,
            ["https://e.com/gone", "https://e.com/a", "https://e.com/b"]
        );
        assert!(joined
            .csv
            .contains("https://e.com/gone,no,,,,,,,8,9,88.89,1,,,"));
        assert_eq!(
            (joined.rows, joined.not_in_crawl, joined.skipped),
            (3, 1, 1)
        );
    }
}
