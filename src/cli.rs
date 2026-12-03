//! Headless command-line interface: `shouting-toad crawl <url> …`.

use crate::audit::{self, Kind, Priority};
use crate::checks::{catalogue, find};
use crate::compare::{self, Gate};
use crate::crawler::{self, Config, Event};
use crate::model::Crawl;
use crate::report;
use crate::rules;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::Instant;

const HEADER: &str =
    "ShoutingToad SEO Spider: crawls a website and audits it for over 300 SEO and UX issues.";

const USAGE_DESKTOP: &str = "    shouting-toad                         Open the desktop app";
const USAGE_CRAWL: &str =
    "    shouting-toad crawl <URL> [OPTIONS]   Crawl a site and write reports";
const USAGE_LIST: &str =
    "    shouting-toad list <FILE> [OPTIONS]   Audit only the URLs in FILE (one per line)";
const USAGE_COMPARE: &str = "    shouting-toad compare <BEFORE> <AFTER> [--out DIR]
                                          Compare two saved crawls (.shoutingtoad)";
const USAGE_MIGRATE: &str = "    shouting-toad migrate <OLD> <NEW> [--out DIR]
                                          Propose a redirect map from an old site's
                                          crawl to the new site's crawl";
const USAGE_VALIDATE: &str =
    "    shouting-toad validate-redirects <MAP.csv> [--out DIR] [--crawl FILE] [OPTIONS]
                                          Check that every old URL in MAP (old,new)
                                          301-redirects straight to its new URL;
                                          crawls the old URLs unless --crawl is given";
const USAGE_REEXTRACT: &str =
    "    shouting-toad reextract <DIR> --extract <REGEX> [--search <REGEX>] [--extract-max <N>] --out <FILE.csv>
                                          Re-run --extract and --search over the pages a
                                          crawl kept with --save-html, offline";
const USAGE_CHECKS: &str = "    shouting-toad checks                  Print every check as CSV";
const USAGE_RULES: &str =
    "    shouting-toad rules validate <PATH>…  Check rule pack files (or folders of them)
    shouting-toad rules list <PATH>…      List the rules in rule packs";
const USAGE_META: &str = "    shouting-toad --version | --help";

const OPT_OUT: &str = "    --out <DIR>             Output folder (default: shoutingtoad-report)";
const OPT_SEARCH_EXTRACT: &str =
    "    --search <REGEX>        Count matches of REGEX in each page's HTML source
    --extract <REGEX>       Save each match of REGEX (its first group, if any) from
                            each page's HTML source, up to 50 a page
    --extract-max <N>       Keep up to N --extract matches a page (default 50)";
const OPT_CRAWL_BODY: &str =
    "    --max-urls <N>          Stop after discovering N URLs (default 100000)
    --max-depth <N>         Maximum link depth (default 10)
    --threads <N>           Concurrent requests (default 6)
    --delay <MS>            Minimum delay between requests to the same host, in milliseconds
    --timeout <SECS>        Request timeout (default 20)
    --user-agent <UA>       Custom user agent
    --include <REGEX>       Only crawl internal URLs matching REGEX
    --exclude <REGEX>       Skip internal URLs matching REGEX";
const OPT_CRAWL_TAIL: &str =
    "    --save-html <DIR>       Keep each fetched HTML page (raw, gzip) in DIR, one file per
                            page, listed in DIR/index.csv; reuse with `reextract`
    --save-html-max-kb <N>  Do not keep pages larger than N KB (default 5120)
    --subdomains            Treat subdomains as internal
    --ignore-robots         Do not obey robots.txt
    --no-external           Do not check external links
    --no-resources          Do not check images, CSS and JavaScript
    --no-sitemaps           Do not crawl URLs found only in XML sitemaps
    --no-ai-bots            Skip the AI crawler access test after the crawl
    --max-retry-after <SECS>  Longest Retry-After to wait for on a 429 (default 300)
    --no-retry-pass         Do not retry rate-limited and local failures at the end of the crawl
    --max-local-errors <PCT>  Exit with code 3 when more than PCT percent of URLs failed on our side (local network or DNS) after the retry pass (default 3)
    --render                Render pages with the Chrome/Edge installed on this computer
                            (compares raw and rendered HTML; adds contrast and focus checks)
    --chrome <PATH>         Browser to render with (default: detect Chrome, Chromium, Edge)
    --render-tabs <N>       Browser tabs rendering at once (default 4)
    --crux-key <KEY>        Google API key for Chrome UX Report field data (Core Web
                            Vitals); or set CRUX_API_KEY. Never written to disk
    --crux-max-urls <N>     Indexable URLs to query in CrUX besides the origin (default 500)
    --fail-on <LEVEL>       Exit with code 2 if any Issue of this priority or higher
                            is found: high, medium or low
    --fail-on-check <ID>    Exit with code 2 if this check is triggered (repeatable;
                            run `shouting-toad checks` for IDs)
    --baseline <FILE|last>  Compare with a previous crawl (.shoutingtoad) and write
                            comparison.html and CSVs; \"last\" means this site's
                            previous crawl; a missing file is a first run
    --fail-on-new <LEVEL>   With --baseline: exit with code 2 only for Issues of this
                            priority or higher that are new since the baseline
    --summary-md <FILE>     Write a Markdown summary (PR comment, $GITHUB_STEP_SUMMARY)
    --badge <FILE>          Write an SEO health score badge (SVG)
    --rules <PATH>          Add the checks in a rule pack file, or in every .toml pack
                            in a folder (repeatable; see docs/rule-packs.md)
    --fingerprints <FILE>  Extra technology fingerprints (TOML, see rules/fingerprints.toml); an entry with a built-in id replaces it
    --no-tech  Skip technology detection
    --format <csv|ndjson|both>  csv (default) writes the CSV and HTML reports; ndjson writes pages.ndjson, one JSON object per URL (see docs/ndjson.md); both writes all
    --exports <LIST>  Files to write, comma-separated: report, issues, issue_urls, internal, inlinks, outlinks, images, redirects, ai_bots, accessibility, crawl, retry_pass, robots, hosts, tech, schema, or all (default all; list mode over 5,000 URLs leaves out inlinks, outlinks and images)
    --timings  Print how long each report file took to write
    --resume                Continue a run that stopped, in the same --out folder: list mode skips URLs already in pages.ndjson; a site crawl continues from checkpoint.json
    --quiet                 Only print the summary";
const OPT_COMPARE: &str =
    "    --fail-on-new <LEVEL>   Exit with code 2 if any new Issue of this priority or higher
                            is found: high, medium or low
    --summary-md <FILE>     Write a Markdown summary (PR comment, $GITHUB_STEP_SUMMARY)
    --badge <FILE>          Write an SEO health score badge (SVG)";
const OPT_COMPARE_NOTE: &str = "    compare also takes --fail-on-new, --summary-md and --badge.";
const OPT_VALIDATE_CRAWL: &str =
    "    --crawl <FILE>          Use a saved crawl (.shoutingtoad) instead of crawling";
const OPT_LIST: &str =
    "    --per-site-pages <N>    Also fetch up to N key pages of each listed site (price, contact, booking...), found from its homepage links
    --page-match <REGEX>    Link text or path words that pick the key pages, most wanted first (default: prices, booking, contact, about, team, services, menu words in several languages)";

const OUT_CRAWL: &str =
    "    crawl, list: report.html, issues.csv, issue_urls.csv, internal.csv, inlinks.csv,
        outlinks.csv, images.csv, redirects.csv, ai_bots.csv, robots.csv, hosts.csv,
        tech.csv, schema.csv, retry_pass.csv, accessibility.html, accessibility.csv, crawl.shoutingtoad (open in the app)
    robots.csv: every host's robots.txt (status, rules for our user agent, sitemaps, AI bots blocked)
    hosts.csv: one row per host: pages tried and OK, the main error class and first error, rate limits, bot checks and the TLS certificate
    run.json: the version, the command, every setting, timings and error class counts
    internal.csv ends with Error Class, Final URL and Final Status (empty when the final URL was never fetched or gave no response)
    --save-html: DIR/index.csv (url,final_url,status,content_type,fetched_at,bytes,
        sha256,file) and DIR/ab/<sha256 of final_url>.html.gz";
const OUT_COMPARE: &str = "    compare, --baseline: comparison.html, comparison.csv (per check),
        comparison_issue_urls.csv (new and fixed URLs), url_changes.csv";
const OUT_MIGRATE: &str =
    "    migrate: redirect_map.csv (old,new,confidence,reason), redirects.htaccess,
        redirects.nginx.conf, _redirects (Netlify), cloudflare_bulk_redirects.csv";
const OUT_VALIDATE: &str = "    validate-redirects: redirect_validation.csv";
const OUT_REEXTRACT: &str =
    "    reextract: one row per page (url,final_url,status,fetched_at,search_hits,
        extract_count,extract)";

const EXIT_CODES: &str = "EXIT CODES:
    0 success, 1 error, 2 --fail-on / --fail-on-new threshold reached, or
    validate-redirects found a wrong redirect,
    3 too many local network or DNS failures (--max-local-errors)";

const EXAMPLES: &str = "EXAMPLES:
    Count pages that load Google Tag Manager:
        shouting-toad list urls.txt --search \"googletagmanager\\.com/gtm\\.js\"
    Save every GTM container ID on each page:
        shouting-toad list urls.txt --extract \"(GTM-[A-Z0-9]{4,9})\"
    Keep the pages and extract again later without crawling:
        shouting-toad list urls.txt --save-html pages/
        shouting-toad reextract pages/ --extract \"(G-[A-Z0-9]{6,12})\" --out ga4.csv
    Polite list run over many sites, with the report files you need:
        shouting-toad list urls.txt --threads 16 --delay 1000 --no-external --no-resources";

fn crawl_options() -> String {
    format!("{OPT_OUT}\n{OPT_CRAWL_BODY}\n{OPT_SEARCH_EXTRACT}\n{OPT_CRAWL_TAIL}")
}

fn help_text(cmd: Option<&str>) -> String {
    let opts = crawl_options();
    match cmd {
        Some("crawl") => format!(
            "USAGE:\n{USAGE_CRAWL}\n\nOPTIONS:\n{opts}\n\nOUTPUT FILES:\n{OUT_CRAWL}\n{OUT_COMPARE}\n\n{EXIT_CODES}\n\n{EXAMPLES}"
        ),
        Some("list") => format!(
            "USAGE:\n{USAGE_LIST}\n\nOPTIONS:\n{opts}\n{OPT_LIST}\n\nOUTPUT FILES:\n{OUT_CRAWL}\n{OUT_COMPARE}\n\n{EXIT_CODES}\n\n{EXAMPLES}"
        ),
        Some("compare") => format!(
            "USAGE:\n{USAGE_COMPARE}\n\nOPTIONS:\n{OPT_OUT}\n{OPT_COMPARE}\n\nOUTPUT FILES:\n{OUT_COMPARE}\n\n{EXIT_CODES}"
        ),
        Some("migrate") => format!(
            "USAGE:\n{USAGE_MIGRATE}\n\nOPTIONS:\n{OPT_OUT}\n\nOUTPUT FILES:\n{OUT_MIGRATE}\n\n{EXIT_CODES}"
        ),
        Some("validate-redirects") => format!(
            "USAGE:\n{USAGE_VALIDATE}\n\nOPTIONS:\n{OPT_OUT}\n{OPT_VALIDATE_CRAWL}\n{OPT_CRAWL_BODY}\n{OPT_SEARCH_EXTRACT}\n{OPT_CRAWL_TAIL}\n\nOUTPUT FILES:\n{OUT_VALIDATE}\n\n{EXIT_CODES}"
        ),
        Some("reextract") => format!(
            "USAGE:\n{USAGE_REEXTRACT}\n\nOPTIONS:\n{OPT_OUT}\n{OPT_SEARCH_EXTRACT}\n\nOUTPUT FILES:\n{OUT_REEXTRACT}\n\n{EXIT_CODES}"
        ),
        Some("checks") => format!("USAGE:\n{USAGE_CHECKS}\n\n{EXIT_CODES}"),
        Some("rules") => format!("USAGE:\n{USAGE_RULES}\n\n{EXIT_CODES}"),
        _ => format!(
            "{HEADER}\n\nUSAGE:\n{USAGE_DESKTOP}\n{USAGE_CRAWL}\n{USAGE_LIST}\n{USAGE_COMPARE}\n{USAGE_MIGRATE}\n{USAGE_VALIDATE}\n{USAGE_REEXTRACT}\n{USAGE_CHECKS}\n{USAGE_RULES}\n{USAGE_META}\n\nOPTIONS:\n{opts}\n{OPT_LIST}\n\n{OPT_COMPARE_NOTE}\n\nOUTPUT FILES:\n{OUT_CRAWL}\n{OUT_COMPARE}\n{OUT_MIGRATE}\n{OUT_VALIDATE}\n{OUT_REEXTRACT}\n\n{EXIT_CODES}\n\n{EXAMPLES}"
        ),
    }
}

pub fn run(args: Vec<String>) -> i32 {
    let rest: Vec<String> = args.into_iter().skip(1).collect();
    match rest.first().map(|s| s.as_str()) {
        Some("--version") | Some("-V") => {
            println!("shouting-toad {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some("--help") | Some("-h") | Some("help") => {
            println!("{}", help_text(None));
            0
        }
        Some(
            cmd @ ("crawl" | "list" | "compare" | "migrate" | "validate-redirects" | "reextract"
            | "checks" | "rules"),
        ) if rest[1..].iter().any(|a| a == "--help" || a == "-h") => {
            println!("{}", help_text(Some(cmd)));
            0
        }
        Some("checks") => {
            // `checks | head` closes the pipe early: not an error.
            use std::io::Write;
            let _ = std::io::stdout().write_all(report::checks_csv().as_bytes());
            0
        }
        Some("rules") => rules_cmd(&rest[1..]),
        Some(
            cmd @ ("crawl" | "list" | "compare" | "migrate" | "validate-redirects" | "reextract"),
        ) => {
            let result = match cmd {
                "compare" => compare::cli(&rest),
                "migrate" => crate::migrate::cli(&rest),
                "validate-redirects" => crate::migrate::validate_cli(&rest),
                "reextract" => crate::htmlstore::reextract_cli(&rest),
                _ => crawl_cmd(&rest),
            };
            result.unwrap_or_else(|e| {
                eprintln!("error: {e}");
                1
            })
        }
        Some(other) => {
            eprintln!("error: unknown command '{other}'\n\n{}", help_text(None));
            1
        }
        None => 0,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Csv,
    Ndjson,
    Both,
}

impl Format {
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "csv" => Ok(Format::Csv),
            "ndjson" => Ok(Format::Ndjson),
            "both" => Ok(Format::Both),
            _ => Err(format!("--format must be csv, ndjson or both (got '{s}')")),
        }
    }

    fn writes_ndjson(self) -> bool {
        matches!(self, Format::Ndjson | Format::Both)
    }
}

const VALID_EXPORTS: [&str; 16] = [
    "report",
    "issues",
    "issue_urls",
    "internal",
    "inlinks",
    "outlinks",
    "images",
    "redirects",
    "ai_bots",
    "accessibility",
    "crawl",
    "retry_pass",
    "robots",
    "hosts",
    "tech",
    "schema",
];

fn parse_exports(raw: &str) -> Result<std::collections::HashSet<String>, String> {
    if raw.trim().is_empty() {
        return Err(format!(
            "--exports needs at least one name (valid: {}, all)",
            VALID_EXPORTS.join(", ")
        ));
    }
    let mut set = std::collections::HashSet::new();
    for part in raw.split(',') {
        let name = part.trim();
        if name == "all" {
            set.extend(VALID_EXPORTS.iter().map(|s| (*s).to_string()));
        } else if VALID_EXPORTS.contains(&name) {
            set.insert(name.to_string());
        } else {
            return Err(format!(
                "unknown export '{name}' (valid: {}, all)",
                VALID_EXPORTS.join(", ")
            ));
        }
    }
    Ok(set)
}

fn export_key(filename: &str) -> &'static str {
    match filename {
        "report.html" => "report",
        "issues.csv" => "issues",
        "issue_urls.csv" => "issue_urls",
        "internal.csv" => "internal",
        "inlinks.csv" => "inlinks",
        "outlinks.csv" => "outlinks",
        "images.csv" => "images",
        "redirects.csv" => "redirects",
        "ai_bots.csv" => "ai_bots",
        "accessibility.html" | "accessibility.csv" => "accessibility",
        "crawl.shoutingtoad" => "crawl",
        "retry_pass.csv" => "retry_pass",
        "robots.csv" => "robots",
        "hosts.csv" => "hosts",
        "tech.csv" => "tech",
        "schema.csv" => "schema",
        _ => unreachable!("unknown export file {filename}"),
    }
}

pub(crate) fn crawl_cmd(args: &[String]) -> Result<i32, String> {
    let list_mode = args[0] == "list";
    let mut cfg = Config::default();
    let mut out = PathBuf::from("shoutingtoad-report");
    let mut fail_on: Option<Priority> = None;
    let mut fail_check_ids: Vec<String> = Vec::new();
    let mut rule_paths: Vec<PathBuf> = Vec::new();
    let mut gate = Gate::default();
    let mut quiet = false;
    let mut format: Option<Format> = None;
    let mut exports_filter: Option<std::collections::HashSet<String>> = None;
    let mut timings = false;
    let mut resume = false;
    let mut target: Option<String> = None;
    let mut crux = crate::cwv::CruxConfig::default();
    let mut max_local_errors: f64 = 3.0;
    let mut page_match_set = false;

    let mut it = args[1..].iter();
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
            "--out" => out = PathBuf::from(val("--out")?),
            "--max-urls" => cfg.max_urls = num(val("--max-urls")?, "--max-urls")?,
            "--max-depth" => cfg.max_depth = num(val("--max-depth")?, "--max-depth")?,
            "--threads" => cfg.threads = num(val("--threads")?, "--threads")?.clamp(1, 64),
            "--delay" => cfg.delay_ms = num(val("--delay")?, "--delay")? as u64,
            "--timeout" => cfg.timeout_secs = num(val("--timeout")?, "--timeout")? as u64,
            "--user-agent" => cfg.user_agent = val("--user-agent")?,
            "--include" => cfg.include = val("--include")?,
            "--exclude" => cfg.exclude = val("--exclude")?,
            "--search" => cfg.custom_search = val("--search")?,
            "--extract" => cfg.custom_extract = val("--extract")?,
            "--extract-max" => cfg.extract_max = num(val("--extract-max")?, "--extract-max")?,
            "--save-html" => cfg.save_html = val("--save-html")?,
            "--save-html-max-kb" => {
                cfg.save_html_max_kb = num(val("--save-html-max-kb")?, "--save-html-max-kb")?
            }
            "--subdomains" => cfg.crawl_subdomains = true,
            "--ignore-robots" => cfg.respect_robots = false,
            "--no-external" => cfg.check_external = false,
            "--no-resources" => cfg.check_resources = false,
            "--no-sitemaps" => cfg.crawl_sitemaps = false,
            "--no-ai-bots" => cfg.ai_bots = false,
            "--max-retry-after" => {
                cfg.max_retry_after_secs =
                    num(val("--max-retry-after")?, "--max-retry-after")? as u64
            }
            "--no-retry-pass" => cfg.retry_pass = false,
            "--max-local-errors" => {
                let raw = val("--max-local-errors")?;
                let v: f64 = raw
                    .parse()
                    .map_err(|_| "--max-local-errors must be a number from 0 to 100".to_string())?;
                if !v.is_finite() || !(0.0..=100.0).contains(&v) {
                    return Err("--max-local-errors must be a number from 0 to 100".into());
                }
                max_local_errors = v;
            }
            "--render" => cfg.render = true,
            "--chrome" => {
                cfg.browser_path = val("--chrome")?;
                cfg.render = true;
            }
            "--render-tabs" => {
                cfg.render_tabs = num(val("--render-tabs")?, "--render-tabs")?.clamp(1, 16)
            }
            "--crux-key" => crux.api_key = val("--crux-key")?,
            "--crux-max-urls" => crux.max_urls = num(val("--crux-max-urls")?, "--crux-max-urls")?,
            "--quiet" | "-q" => quiet = true,
            "--format" => format = Some(Format::parse(&val("--format")?)?),
            "--exports" => exports_filter = Some(parse_exports(&val("--exports")?)?),
            "--timings" => timings = true,
            "--resume" => resume = true,
            "--per-site-pages" => {
                cfg.per_site_pages = num(val("--per-site-pages")?, "--per-site-pages")?
            }
            "--page-match" => {
                cfg.page_match = val("--page-match")?;
                page_match_set = true;
            }
            "--fail-on" => fail_on = Some(compare::parse_level(&val("--fail-on")?)?),
            "--fail-on-check" => fail_check_ids.push(val("--fail-on-check")?),
            "--rules" => rule_paths.push(PathBuf::from(val("--rules")?)),
            "--fingerprints" => cfg.fingerprints = val("--fingerprints")?,
            "--no-tech" => cfg.tech = false,
            s if gate.option(s, &mut val)? => {}
            s if s.starts_with("--") => return Err(format!("unknown option '{s}'")),
            s => target = Some(s.to_string()),
        }
    }
    gate.check()?;
    if !list_mode && (cfg.per_site_pages > 0 || page_match_set) {
        return Err("--per-site-pages works with list only".into());
    }
    if page_match_set && cfg.per_site_pages == 0 {
        return Err("--page-match needs --per-site-pages".into());
    }
    if resume && !list_mode {
        if !out.join("checkpoint.json").is_file() {
            return Err(format!(
                "nothing to resume in {}: no checkpoint.json",
                out.display()
            ));
        }
    } else if resume && !out.is_dir() {
        return Err(format!(
            "--resume needs an existing --out folder ({})",
            out.display()
        ));
    }
    let format = match (resume, format) {
        (true, Some(Format::Csv)) => {
            return Err("--resume cannot be used with --format csv".into());
        }
        (true, Some(f)) => f,
        (true, None) => Format::Ndjson,
        (false, f) => f.unwrap_or(Format::Csv),
    };
    if !list_mode && format.writes_ndjson() {
        cfg.checkpoint = out.join("checkpoint.json").display().to_string();
    }
    if !rule_paths.is_empty() {
        let (packs, problems) = rules::load_paths(&rule_paths);
        if !problems.is_empty() {
            let list: Vec<String> = problems.iter().map(|p| format!("  {p}")).collect();
            return Err(format!(
                "invalid rule pack:
{}",
                list.join(
                    "
"
                )
            ));
        }
        rules::install(&packs);
        if !quiet {
            let n: usize = packs.iter().map(|p| p.rules.len()).sum();
            eprintln!("Loaded {n} rules from {} rule pack(s)", packs.len());
        }
    }
    let fail_checks = fail_check_ids
        .iter()
        .map(|id| {
            find(id).ok_or_else(|| {
                format!("unknown check id '{id}' (run `shouting-toad checks` or `shouting-toad rules list`)")
            })
        })
        .collect::<Result<Vec<usize>, String>>()?;
    let target = target.ok_or(if list_mode {
        "list needs a file of URLs"
    } else {
        "crawl needs a URL"
    })?;
    let mut seeds: Vec<String> = if list_mode {
        std::fs::read_to_string(&target)
            .map_err(|e| format!("could not read {target}: {e}"))?
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter(|l| match crawler::normalize_url(l) {
                Ok(_) => true,
                Err(e) => {
                    eprintln!("warning: skipping {e}");
                    false
                }
            })
            .collect()
    } else {
        vec![target.clone()]
    };

    let start_url = seeds
        .first()
        .and_then(|s| crawler::normalize_url(s).ok())
        .map(|u| u.to_string())
        .unwrap_or_default();
    let mut spooled_pages = Vec::new();
    let mut done_urls = std::collections::HashSet::new();
    if resume {
        if !list_mode {
            let cp_path = out.join("checkpoint.json");
            let raw = std::fs::read_to_string(&cp_path)
                .map_err(|e| format!("could not read {}: {e}", cp_path.display()))?;
            let cp: crawler::Checkpoint = serde_json::from_str(&raw)
                .map_err(|e| format!("could not parse {}: {e}", cp_path.display()))?;
            cfg.resume_from = Some(std::sync::Arc::new(cp));
        }
        spooled_pages = read_spool(&out.join("pages.ndjson"))?;
        for p in &spooled_pages {
            done_urls.insert(p.url.clone());
        }
        let max_id = spooled_pages.iter().map(|p| p.id).max().unwrap_or(0);
        cfg.first_id = max_id + 1;
        let left = if list_mode {
            seeds.retain(|s| {
                crawler::normalize_url(s)
                    .map(|u| !done_urls.contains(u.as_str()))
                    .unwrap_or(false)
            });
            seeds.len()
        } else {
            cfg.resume_from.as_ref().map_or(0, |cp| cp.queue.len())
        };
        eprintln!(
            "Resuming: {} pages already done, {} URLs left",
            spooled_pages.len(),
            left
        );
    }
    if seeds.is_empty() && spooled_pages.is_empty() {
        return Err("Enter at least one URL to crawl".into());
    }

    if cfg.render {
        if let Err(e) = crate::render::find_browser(&cfg.browser_path) {
            eprintln!("warning: {e}");
        }
    }
    if gate.baseline.as_deref() == Some(std::path::Path::new("last")) {
        if let Some(last_file) = last_crawl_file(&start_url) {
            let resolved = std::fs::read_to_string(&last_file)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            // No record yet: keep "last", which reads as a first run.
            if let Some(p) = resolved {
                gate.baseline = Some(p);
            }
        }
    }
    let command = redacted_command(std::env::args());
    let mut settings =
        serde_json::to_value(&cfg).map_err(|e| format!("could not serialize settings: {e}"))?;
    if let Some(obj) = settings.as_object_mut() {
        obj.insert(
            "save_html".to_string(),
            serde_json::Value::String(cfg.save_html.clone()),
        );
    }
    let started_at = chrono::Local::now().to_rfc3339();
    let version = env!("CARGO_PKG_VERSION");
    let fp_version = if !cfg.tech {
        "off".to_string()
    } else if cfg.fingerprints.trim().is_empty() {
        crate::fingerprints::Fingerprints::builtin()
            .version()
            .to_string()
    } else {
        crate::fingerprints::Fingerprints::with_file(cfg.fingerprints.trim())?
            .version()
            .to_string()
    };
    if !quiet {
        let compact_settings = serde_json::to_string(&settings)
            .map_err(|e| format!("could not serialize settings: {e}"))?;
        eprintln!(
            "ShoutingToad {version} | {} | settings: {compact_settings}",
            command.join(" ")
        );
    }
    let mut run_json = serde_json::json!({
        "shoutingtoad": version,
        "fingerprints": fp_version,
        "command": command,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "mode": if list_mode { "list" } else { "crawl" },
        "target": target,
        "seeds": seeds.len(),
        "settings": settings,
        "out": out.display().to_string(),
        "started": started_at,
    });
    let mut ndjson_writer: Option<BufWriter<File>> = if format.writes_ndjson() {
        std::fs::create_dir_all(&out)
            .map_err(|e| format!("could not create {}: {e}", out.display()))?;
        let spool_path = out.join("pages.ndjson");
        let file = if resume {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&spool_path)
        } else {
            File::create(&spool_path)
        }
        .map_err(|e| format!("could not open {}: {e}", spool_path.display()))?;
        Some(BufWriter::new(file))
    } else {
        None
    };
    let started = Instant::now();
    let mut crawl = Crawl {
        start_url,
        started: started_at,
        ..Default::default()
    };
    if !seeds.is_empty() {
        let handle = crawler::start(seeds, list_mode, cfg)?;
        if !quiet {
            eprintln!("Crawling {} …", crawl.start_url);
        }
        for ev in handle.rx.iter() {
            match ev {
                Event::Page(p) => {
                    if done_urls.contains(&p.url) {
                        continue;
                    }
                    if let Some(w) = ndjson_writer.as_mut() {
                        serde_json::to_writer(&mut *w, &*p)
                            .map_err(std::io::Error::other)
                            .and_then(|()| w.write_all(b"\n"))
                            .and_then(|()| w.flush())
                            .map_err(|e| format!("could not write pages.ndjson: {e}"))?;
                    }
                    crawl.pages.push(*p);
                }
                Event::Site(s) => crawl.site = *s,
                Event::Progress {
                    crawled, queued, ..
                } => {
                    if !quiet && crawled % 50 == 0 {
                        eprintln!("  {crawled} crawled, {queued} queued");
                    }
                }
                Event::Log(m) => {
                    if !quiet {
                        eprintln!("  note: {m}");
                    }
                }
                Event::Finished => break,
            }
        }
    }
    drop(ndjson_writer);
    if resume {
        let mut seen_urls =
            std::collections::HashSet::with_capacity(spooled_pages.len() + crawl.pages.len());
        let mut merged = Vec::with_capacity(spooled_pages.len() + crawl.pages.len());
        for p in spooled_pages.into_iter().chain(crawl.pages) {
            if seen_urls.insert(p.url.clone()) {
                merged.push(p);
            }
        }
        crawl.pages = merged;
    } else {
        crawl.pages.extend(spooled_pages);
    }
    crawl.finished = chrono::Local::now().to_rfc3339();
    crawl.pages.sort_by_key(|p| p.id);
    let crawl_secs = started.elapsed().as_secs_f32();
    if !crux.api_key.is_empty() {
        let (origin, urls) = crate::cwv::targets(&crawl, crux.max_urls);
        if !quiet {
            eprintln!(
                "Querying Chrome UX Report for {origin} and {} URLs …",
                urls.len()
            );
        }
        let never = std::sync::atomic::AtomicBool::new(false);
        let r = crate::cwv::fetch(&crux, &origin, &urls, &never, |done, total| {
            if !quiet && done % 25 == 0 {
                eprintln!("  CrUX {done}/{total}");
            }
        });
        crate::cwv::apply(&mut crawl, &r);
        let with = r.urls.iter().filter(|(_, c)| c.has_data()).count();
        if let Some(e) = r.error.as_ref().filter(|_| r.origin.is_none() && with == 0) {
            eprintln!("warning: Core Web Vitals skipped: {e}");
        } else {
            eprintln!(
                "CrUX: origin {}, {with} of {} URLs with field data ({} queries)",
                if r.origin.as_ref().is_some_and(|o| o.has_data()) {
                    "has data"
                } else {
                    "has no data"
                },
                r.urls.len(),
                r.queries
            );
            if let Some(e) = &r.error {
                eprintln!("warning: {e}");
            }
        }
    }

    let t_audit = Instant::now();
    let audit = audit::run(&crawl);
    let audit_secs = t_audit.elapsed().as_secs_f32();
    let t_write = Instant::now();
    let project = out.join("crawl.shoutingtoad");
    if let Some(b) = &gate.baseline {
        if b.exists() && project.exists() {
            if let (Ok(cb), Ok(cp)) = (std::fs::canonicalize(b), std::fs::canonicalize(&project)) {
                if cb == cp {
                    gate.preloaded = Some(Crawl::load(b)?);
                }
            }
        }
    }
    std::fs::create_dir_all(&out)
        .map_err(|e| format!("could not create {}: {e}", out.display()))?;
    // The exports are independent and the per-link ones reach hundreds of MB at 50k+ URLs:
    // write them in parallel, streaming straight to disk.
    let file =
        |name: &str| File::create(out.join(name)).map(|f| BufWriter::with_capacity(1 << 20, f));
    let file = &file;
    let (c, a) = (&crawl, &audit);
    type Export<'a> = (
        &'static str,
        Box<dyn FnOnce() -> std::io::Result<()> + Send + 'a>,
    );
    let mut exports: Vec<Export> = vec![
        (
            "report.html",
            Box::new(move || {
                file("report.html")?.write_all(report::html_report(c, a, "", "").as_bytes())
            }),
        ),
        (
            "issues.csv",
            Box::new(move || file("issues.csv")?.write_all(report::issues_csv(c, a).as_bytes())),
        ),
        (
            "issue_urls.csv",
            Box::new(move || report::issue_urls_csv_to(file("issue_urls.csv")?, c, a).map(drop)),
        ),
        (
            "internal.csv",
            Box::new(move || report::internal_csv_to(file("internal.csv")?, c, a).map(drop)),
        ),
        (
            "inlinks.csv",
            Box::new(move || report::inlinks_csv_to(file("inlinks.csv")?, c, a).map(drop)),
        ),
        (
            "outlinks.csv",
            Box::new(move || report::outlinks_csv_to(file("outlinks.csv")?, c).map(drop)),
        ),
        (
            "images.csv",
            Box::new(move || report::images_csv_to(file("images.csv")?, c).map(drop)),
        ),
        (
            "redirects.csv",
            Box::new(move || report::redirects_csv_to(file("redirects.csv")?, c).map(drop)),
        ),
        (
            "ai_bots.csv",
            Box::new(move || file("ai_bots.csv")?.write_all(report::ai_bots_csv(c).as_bytes())),
        ),
        (
            "accessibility.html",
            Box::new(move || {
                file("accessibility.html")?.write_all(crate::wcag::html(c, a).as_bytes())
            }),
        ),
        (
            "accessibility.csv",
            Box::new(move || {
                file("accessibility.csv")?.write_all(crate::wcag::csv(c, a).as_bytes())
            }),
        ),
        (
            "crawl.shoutingtoad",
            Box::new(move || c.save(&project).map_err(std::io::Error::other)),
        ),
    ];
    if let Some(csv) = report::retry_pass_csv(c) {
        exports.push((
            "retry_pass.csv",
            Box::new(move || file("retry_pass.csv")?.write_all(csv.as_bytes())),
        ));
    }
    if !c.site.robots_files.is_empty() {
        exports.push((
            "robots.csv",
            Box::new(move || report::robots_csv_to(file("robots.csv")?, c).map(drop)),
        ));
    }
    let write_hosts = list_mode || {
        let mut hosts = std::collections::HashSet::new();
        c.pages.iter().any(|p| {
            !matches!(
                p.source,
                Some(crate::model::Source::Robots | crate::model::Source::Sitemap)
            ) && {
                let h = crate::hosts::host_key(&p.url);
                !h.is_empty() && hosts.insert(h) && hosts.len() > 1
            }
        })
    };
    if write_hosts {
        exports.push((
            "hosts.csv",
            Box::new(move || report::hosts_csv_to(file("hosts.csv")?, c).map(drop)),
        ));
    }
    if c.pages.iter().any(|p| !p.tech.is_empty()) {
        exports.push((
            "tech.csv",
            Box::new(move || report::tech_csv_to(file("tech.csv")?, c).map(drop)),
        ));
    }
    if c.pages.iter().any(|p| !p.schema.is_empty()) {
        exports.push((
            "schema.csv",
            Box::new(move || report::schema_csv_to(file("schema.csv")?, c).map(drop)),
        ));
    }
    let exports_filter = match exports_filter {
        Some(set) => Some(set),
        None if list_mode && crawl.pages.len() > 5_000 && format != Format::Ndjson => {
            if !quiet {
                eprintln!(
                    "Note: list mode over 5,000 URLs leaves out inlinks, outlinks and images by default; pass --exports all to include them."
                );
            }
            let mut set: std::collections::HashSet<String> =
                VALID_EXPORTS.iter().map(|s| (*s).to_string()).collect();
            set.remove("inlinks");
            set.remove("outlinks");
            set.remove("images");
            Some(set)
        }
        None => None,
    };
    let keep_export = |name: &str| {
        let fmt_ok = match format {
            Format::Csv | Format::Both => true,
            Format::Ndjson => name == "crawl.shoutingtoad",
        };
        fmt_ok
            && exports_filter
                .as_ref()
                .is_none_or(|set| set.contains(export_key(name)))
    };
    exports.retain(|(name, _)| keep_export(name));
    let export_timings = std::thread::scope(|s| {
        let running: Vec<_> = exports
            .into_iter()
            .map(|(name, f)| {
                (
                    name,
                    s.spawn(move || {
                        let t = Instant::now();
                        f().map(|()| t.elapsed())
                    }),
                )
            })
            .collect();
        let mut times = Vec::with_capacity(running.len());
        for (name, h) in running {
            match h.join() {
                Ok(Ok(dur)) => times.push((name, dur)),
                Ok(Err(e)) => return Err(format!("could not write {name}: {e}")),
                Err(_) => return Err(format!("could not write {name}: the export crashed")),
            }
        }
        Ok(times)
    })?;
    let write_secs = t_write.elapsed().as_secs_f32();
    if !list_mode {
        if let Some(last_file) = last_crawl_file(&crawl.start_url) {
            let abs = std::path::absolute(out.join("crawl.shoutingtoad"));
            let res = abs.and_then(|p| {
                if let Some(parent) = last_file.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&last_file, p.to_string_lossy().as_bytes())
            });
            if let Err(e) = res {
                eprintln!("warning: could not record last crawl: {e}");
            }
        }
    }

    let cat = catalogue();
    let count = |k: Kind| audit.triggered().filter(|(i, _)| cat[*i].kind == k).count();
    println!(
        "\nCrawled {} URLs in {:.1}s ({:.0} URLs/s). Health score: {}/100",
        crawl.pages.len(),
        crawl_secs,
        crawl.pages.len() as f32 / crawl_secs.max(0.001),
        audit.health_score(&crawl)
    );
    println!("Audit took {audit_secs:.1}s, writing reports took {write_secs:.1}s");
    if timings {
        for (name, dur) in &export_timings {
            println!("  {name} {:.2}s", dur.as_secs_f64());
        }
    }
    println!(
        "{} issues, {} warnings, {} opportunities ({} checks run)",
        count(Kind::Issue),
        count(Kind::Warning),
        count(Kind::Opportunity),
        cat.len()
    );
    let mut top: Vec<(usize, &Vec<usize>)> = audit.triggered().collect();
    top.sort_by_key(|(i, h)| (cat[*i].kind, cat[*i].priority, std::cmp::Reverse(h.len())));
    for (i, hits) in top.iter().take(15) {
        let c = &cat[*i];
        println!(
            "  [{:<11} {:<6}] {:<55} {:>6} URLs",
            c.kind.label(),
            c.priority.label(),
            format!("{}: {}", c.category, c.name),
            hits.len()
        );
    }
    if let Some(r) = &crawl.site.ai_bots {
        println!("{}", crate::ai_search::summary(r));
    }
    println!("Reports written to {}", out.display());
    let failed_new = gate.run(&crawl, &audit, &out)?;

    let failed_level = fail_on.is_some_and(|lvl| {
        audit
            .triggered()
            .any(|(i, _)| cat[i].kind == Kind::Issue && cat[i].priority <= lvl)
    });
    let (local_errors, local_total, local_pct) = local_error_share(&crawl.pages);
    let failed_check = fail_checks.iter().any(|&i| !audit.hits[i].is_empty());
    let pages = crawl.pages.len();
    let mut error_classes: std::collections::BTreeMap<&'static str, usize> =
        std::collections::BTreeMap::new();
    for p in &crawl.pages {
        if let Some(cls) = p.error_class {
            *error_classes.entry(cls.label()).or_insert(0) += 1;
        }
    }
    let finished_at = crawl.finished.clone();
    // ponytail: the process exits right after this; freeing millions of small allocations one
    // by one takes ~10s at 50k URLs, so leave it to the OS.
    std::mem::forget((crawl, audit));
    let exit_code = if local_pct > max_local_errors {
        eprintln!(
            "Failing: {local_errors} of {local_total} URLs ({local_pct:.1}%) failed on our side (local network or DNS), above --max-local-errors {max_local_errors}%. Check the connection and run again."
        );
        3
    } else if failed_level {
        eprintln!("Failing: issues at or above the --fail-on threshold were found.");
        2
    } else if failed_check {
        eprintln!("Failing: a check named with --fail-on-check was triggered.");
        2
    } else if failed_new {
        eprintln!("Failing: new issues at or above the --fail-on-new threshold were found.");
        2
    } else {
        0
    };
    if let Some(obj) = run_json.as_object_mut() {
        obj.insert("finished".to_string(), serde_json::json!(finished_at));
        obj.insert("pages".to_string(), serde_json::json!(pages));
        obj.insert("crawl_secs".to_string(), serde_json::json!(crawl_secs));
        obj.insert("audit_secs".to_string(), serde_json::json!(audit_secs));
        obj.insert("write_secs".to_string(), serde_json::json!(write_secs));
        obj.insert("exit_code".to_string(), serde_json::json!(exit_code));
        obj.insert(
            "error_classes".to_string(),
            serde_json::json!(error_classes),
        );
    }
    let run_json_bytes = serde_json::to_string_pretty(&run_json)
        .map_err(|e| format!("could not serialize run.json: {e}"))?;
    std::fs::write(out.join("run.json"), run_json_bytes)
        .map_err(|e| format!("could not write run.json: {e}"))?;
    Ok(exit_code)
}

fn read_spool(path: &std::path::Path) -> Result<Vec<crate::model::Page>, String> {
    use std::io::{BufRead, BufReader};
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("could not read {}: {e}", path.display())),
    };
    let file_len = file
        .metadata()
        .map_err(|e| format!("could not stat {}: {e}", path.display()))?
        .len();
    let mut reader = BufReader::new(file);
    let mut pages = Vec::new();
    let mut buf = Vec::new();
    let mut offset: u64 = 0;
    let mut last_good_end: u64 = 0;
    loop {
        buf.clear();
        let n = reader
            .read_until(b'\n', &mut buf)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        offset += n as u64;
        let line = buf.trim_ascii();
        if line.is_empty() {
            if offset == file_len {
                break;
            }
            continue;
        }
        match serde_json::from_slice::<crate::model::Page>(line) {
            Ok(page) => {
                pages.push(page);
                last_good_end = offset;
            }
            Err(e) => {
                if offset == file_len {
                    break;
                }
                return Err(format!("corrupt line in {}: {e}", path.display()));
            }
        }
    }
    drop(reader);
    if last_good_end < file_len {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .map_err(|e| format!("could not truncate {}: {e}", path.display()))?;
        file.set_len(last_good_end)
            .map_err(|e| format!("could not truncate {}: {e}", path.display()))?;
    }
    Ok(pages)
}

fn redacted_command<I, S>(args: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut hide_next = false;
    args.into_iter()
        .map(|a| {
            let s = a.into();
            if hide_next {
                hide_next = false;
                "<hidden>".to_string()
            } else {
                hide_next = s == "--crux-key";
                s
            }
        })
        .collect()
}

fn state_dir() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("SHOUTINGTOAD_STATE_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(v));
    }
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(|v| PathBuf::from(v).join("ShoutingToad"))
    }
    #[cfg(not(windows))]
    {
        if let Some(v) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(v).join("shoutingtoad"));
        }
        std::env::var_os("HOME").filter(|v| !v.is_empty()).map(|v| {
            PathBuf::from(v)
                .join(".local")
                .join("share")
                .join("shoutingtoad")
        })
    }
}

fn last_crawl_file(start_url: &str) -> Option<PathBuf> {
    let parsed = url::Url::parse(start_url).ok()?;
    let host = parsed.host_str().filter(|h| !h.is_empty())?;
    let safe_host: String = host
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    Some(state_dir()?.join("last").join(format!("{safe_host}.txt")))
}

/// `rules validate <PATH>…` and `rules list <PATH>…`.
fn rules_cmd(args: &[String]) -> i32 {
    let (cmd, paths) = match args.split_first() {
        Some((c, p)) if (c == "validate" || c == "list") && !p.is_empty() => {
            (c.as_str(), p.iter().map(PathBuf::from).collect::<Vec<_>>())
        }
        _ => {
            eprintln!(
                "usage: shouting-toad rules validate <PATH>…
       shouting-toad rules list <PATH>…"
            );
            return 1;
        }
    };
    let (packs, problems) = rules::load_paths(&paths);
    for p in &packs {
        let n = p.rules.len();
        let by = if p.author.is_empty() {
            String::new()
        } else {
            format!(" by {}", p.author)
        };
        println!(
            "{} ({}) {}{by}: {n} rule{} in {}",
            p.name,
            p.id,
            p.version,
            if n == 1 { "" } else { "s" },
            p.path.display()
        );
        if cmd == "list" {
            for r in &p.rules {
                println!(
                    "  {:<44} {:<11} {:<6} {}: {}",
                    r.id,
                    r.kind.label(),
                    r.priority.label(),
                    r.category,
                    r.name
                );
            }
        }
    }
    for p in &problems {
        eprintln!("error: {p}");
    }
    if !problems.is_empty() {
        eprintln!("{} problem(s) found", problems.len());
        return 1;
    }
    if packs.is_empty() {
        eprintln!("error: no rule packs found");
        return 1;
    }
    if cmd == "validate" {
        println!("All rule packs are valid.");
    }
    0
}

/// `(local_errors, total_non_meta, pct)` for pages excluding robots.txt and sitemap pages.
fn local_error_share(pages: &[crate::model::Page]) -> (usize, usize, f64) {
    let mut total = 0usize;
    let mut local = 0usize;
    for p in pages {
        if matches!(
            p.source,
            Some(crate::model::Source::Robots | crate::model::Source::Sitemap)
        ) {
            continue;
        }
        total += 1;
        if p.error_class.is_some_and(|c| c.is_local()) {
            local += 1;
        }
    }
    let pct = if total == 0 {
        0.0
    } else {
        (local as f64) * 100.0 / (total as f64)
    };
    (local, total, pct)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Page, Source};
    use crate::net::ErrorClass;

    fn page(source: Option<Source>, error_class: Option<ErrorClass>) -> Page {
        Page {
            source,
            error_class,
            ..Default::default()
        }
    }

    #[test]
    fn local_error_share_counts_only_non_meta_pages() {
        let mut pages: Vec<Page> = (0..96).map(|_| page(Some(Source::Link), None)).collect();
        pages.extend((0..4).map(|_| page(Some(Source::Link), Some(ErrorClass::LocalIo))));
        pages.push(page(Some(Source::Robots), Some(ErrorClass::DnsTemporary)));
        pages.push(page(Some(Source::Sitemap), Some(ErrorClass::LocalIo)));

        let (local, total, pct) = local_error_share(&pages);
        assert_eq!((local, total), (4, 100));
        assert!(pct > 3.0);

        let mut at_limit: Vec<Page> = (0..97).map(|_| page(Some(Source::Link), None)).collect();
        at_limit.extend((0..3).map(|_| page(Some(Source::Link), Some(ErrorClass::DnsTemporary))));
        at_limit.push(page(Some(Source::Robots), Some(ErrorClass::LocalIo)));
        at_limit.push(page(Some(Source::Sitemap), Some(ErrorClass::LocalIo)));

        let (local, total, pct) = local_error_share(&at_limit);
        assert_eq!((local, total), (3, 100));
        assert!(pct <= 3.0);
    }

    #[test]
    fn crux_key_is_hidden() {
        let cmd = redacted_command(["shouting-toad", "crawl", "x", "--crux-key", "SECRET123"]);
        let joined = cmd.join(" ");
        assert!(!joined.contains("SECRET123"), "{joined}");
        assert!(joined.contains("<hidden>"), "{joined}");
    }
}
