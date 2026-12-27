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
    "    shouting-toad list <FILE> [OPTIONS]   Audit only the URLs in FILE (or --urls FILE, or URL...)";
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
const USAGE_SAMPLE: &str =
    "    shouting-toad sample <INPUT> [--where <EXPR>]... [-n 20] [--seed 1] [--recheck] [--out FILE] [--url-column NAME]
                                          Sample rows from a crawl or CSV and optionally recheck them live";
const USAGE_EXPORT_BUNDLES: &str =
    "    shouting-toad export-bundles <CRAWL> --out <DIR> [--max-text-chars N]
                                          Write one compact JSON bundle per HTML page from a saved crawl";
const USAGE_PAGE_DATA: &str =
    "    shouting-toad page-data <CRAWL> [--gsc CSV] [--ga4 CSV] [--bing CSV] [--out FILE]
                                          Join search and traffic exports to the pages of a saved crawl";
const USAGE_ALT_TEXT: &str =
    "    shouting-toad alt-text <CRAWL> --ai-url <URL> --model <NAME> [--max 50] [--out FILE]
    shouting-toad alt-text <CRAWL> --ai <openai|anthropic|gemini> [--model NAME] [--max 50] [--out FILE]
                                          Suggest descriptions for the pictures of a saved crawl that have none";
const USAGE_SOURCES: &str =
    "    shouting-toad check-sources <URL|FILE.html>... [--out FILE] [--timeout S]
                                          Look up a text's quotes and numbers on the pages it links to";
const USAGE_SCAN: &str =
    "    shouting-toad scan <URL> [--pages 3] [--json] [--timeout S] [--user-agent UA]
                                          Scan a homepage and up to 9 key pages without writing report files";
const USAGE_CHECKS: &str = "    shouting-toad checks                  Print every check as CSV";
const USAGE_RULES: &str =
    "    shouting-toad rules validate <PATH>…  Check rule pack files (or folders of them)
    shouting-toad rules list <PATH|NAME>… List the rules in rule packs";
const USAGE_WAYBACK: &str = "    shouting-toad wayback list <URL> [OPTIONS]
                                          List Wayback Machine captures for a URL or site
    shouting-toad wayback download <URL> [OPTIONS]
                                          Download archived files for a URL or site
    shouting-toad wayback history <URL> [OPTIONS]
                                          Summarise captures by URL and year from the index
    shouting-toad wayback relink <DIR>    Rewrite links in a mirror folder for offline browsing";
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
    --dns <IP[,IP]>         Custom DNS servers (IPv4, IPv6 or ip:port)
    --doh <URL>             DNS-over-HTTPS server URL (must start with https://)
    --dns-records           Look up A, AAAA, CNAME chain, NS, MX and hosting guess per host into hosts.csv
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
    --phone                 Render, and check each page on a phone screen: scrolls sideways, tap
                            targets too small, small text. Also checks what moves while the page
                            loads and its largest image (loads images, so it is slower)
    --axe                   Render, and run the WCAG A and AA rules of axe-core on every page
                            (up to 2 seconds more a page)
    --screenshots <DIR>     Like --phone, and save a full-page desktop and phone picture of every
                            page in DIR, with index.csv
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
    --rules <PATH|NAME>     Add the checks in a rule pack file, or in every .toml pack
                            in a folder (repeatable; see docs/rule-packs.md). Built in:
                            shopify, wordpress, local-seo and ecommerce
    --fingerprints <FILE>  Extra technology fingerprints (TOML, see rules/fingerprints.toml); an entry with a built-in id replaces it
    --no-tech  Skip technology detection
    --contacts              Extract published role email addresses, social profiles and company IDs (writes contacts.csv)
    --ai-labels             Download every picture and read whether it says it was made or edited with AI
                            (IPTC source type, C2PA content credentials); adds a column to images.csv
    --format <csv|ndjson|both>  csv (default) writes the CSV and HTML reports; ndjson writes pages.ndjson, one JSON object per URL (see docs/ndjson.md); both writes all
    --exports <LIST>  Files to write, comma-separated: report, issues, issue_urls, internal, inlinks, outlinks, images, redirects, ai_bots, accessibility, crawl, retry_pass, robots, hosts, tech, contacts, schema, hreflang, render_details, or all (default all; list mode over 5,000 URLs leaves out inlinks, outlinks and images)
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
    --page-match <REGEX>    Link text or path words that pick the key pages, most wanted first (default: prices, booking, contact, about, team, services, menu words in several languages)
    --follow-hreflang       Fetch hreflang alternates and check return links, writing hreflang.csv (crawl mode already queues internal alternates)
    --urls <FILE>           File of URLs to audit (alias for the positional list file)
    --from-store <DIR>      Audit pages saved with --save-html (or by `wayback download`) instead of fetching live; external links and resources are not checked
    --wayback <TS|YEAR>     Audit each URL's Wayback Machine capture nearest TS (1 to 14 digits, or a 4-digit year); one reader at a time; external links and resources are not checked
    --cc-index <CRAWL-ID>   Look up each URL in Common Crawl (e.g. CC-MAIN-2023-50) and audit its record; one reader at a time; external links and resources are not checked
    --warc <FILE>           Audit HTTP responses in a .warc or .warc.gz file instead of fetching live; external links and resources are not checked";

const OUT_CRAWL: &str =
    "    crawl, list: report.html, issues.csv, issue_urls.csv, internal.csv, inlinks.csv,
        outlinks.csv, images.csv, redirects.csv, ai_bots.csv, robots.csv, hosts.csv,
        tech.csv, contacts.csv, schema.csv, hreflang.csv, render_details.csv, retry_pass.csv, accessibility.html, accessibility.csv, crawl.shoutingtoad (open in the app)
    robots.csv: every host's robots.txt (status, rules for our user agent, sitemaps, AI bots blocked)
    hosts.csv: one row per host: pages tried and OK, the main error class and first error, rate limits, bot checks, the TLS certificate, and (with --dns-records) a, aaaa, cname_chain, ns, mx, hosting_guess and dns_error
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
const OPT_SAMPLE: &str =
    "    --where <EXPR>          Filter rows (repeatable): COL=VALUE, COL!=VALUE,
                            COL~REGEX (case-insensitive), COL>NUM, COL<NUM
    -n <N>                  Maximum rows to sample (default: 20)
    --seed <S>              Seed for deterministic SplitMix64 sampling (default: 1)
    --recheck               Re-fetch each sampled URL live and add new_* and changed columns
    --out <FILE>            Output CSV file (default: stdout)
    --url-column <NAME>     Column holding the URL (default: Address, url or URL)
    --user-agent <UA>       Custom user agent for --recheck
    --timeout <SECS>        Request timeout in seconds for --recheck (default: 20)
    --delay <MS>            Minimum delay between requests to the same host, in milliseconds";
const OUT_REEXTRACT: &str =
    "    reextract: one row per page (url,final_url,status,fetched_at,search_hits,
        extract_count,extract)";
const OUT_SAMPLE: &str =
    "    sample: the sampled rows (plus new_status, new_final_url, new_title, new_h1,
        new_canonical, new_word_count, new_error_class, changed with --recheck)";

const EXIT_CODES: &str = "EXIT CODES:
    0 success, 1 error, 2 --fail-on / --fail-on-new threshold reached, or
    validate-redirects found a wrong redirect,
    3 too many local network or DNS failures (--max-local-errors),
    4 stopped by archive.org rate limits (resumable with --resume-key)";

const EXAMPLES: &str = "EXAMPLES:
    Count pages that load Google Tag Manager:
        shouting-toad list urls.txt --search \"googletagmanager\\.com/gtm\\.js\"
    Save every GTM container ID on each page:
        shouting-toad list urls.txt --extract \"(GTM-[A-Z0-9]{4,9})\"
    Keep the pages and extract again later without crawling:
        shouting-toad list urls.txt --save-html pages/
        shouting-toad reextract pages/ --extract \"(G-[A-Z0-9]{6,12})\" --out ga4.csv
    Polite list run over many sites, with the report files you need:
        shouting-toad list urls.txt --threads 16 --delay 1000 --no-external --no-resources
    Sample 20 broken URLs from a crawl and recheck them live:
        shouting-toad sample crawl.shoutingtoad --where \"Status Code=404\" -n 20 --recheck --out sample.csv
    Audit every HTTP response in a WARC file offline:
        shouting-toad list --warc crawl.warc.gz --out report/";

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
        Some("sample") => format!(
            "USAGE:\n{USAGE_SAMPLE}\n\nOPTIONS:\n{OPT_SAMPLE}\n\nOUTPUT FILES:\n{OUT_SAMPLE}\n\n{EXIT_CODES}"
        ),
        Some("page-data") => format!(
            "USAGE:\n{USAGE_PAGE_DATA}\n\nOPTIONS:\n    --gsc <CSV>             Search Console export: Performance, Export, then Pages.csv\n    --ga4 <CSV>             GA4 export with a page or landing page column and sessions (or views)\n    --bing <CSV>            Bing Webmaster Tools page export with clicks and impressions\n    --out <FILE>            Output CSV file (default: stdout)\n\nOUTPUT:\n    One row per page, most clicks first: URL, status, indexability, number of high, medium\n    and low priority Issues, the top 3 issues, then clicks, impressions, CTR, position,\n    sessions, Bing clicks and Bing impressions. Pages in an export that the crawl did not\n    find say \"no\" under In Crawl; indexable pages without any data are listed too.\n    Nothing is sent anywhere: it only reads the files.\n\n{EXIT_CODES}\n\nEXAMPLES:\n    Which pages with traffic have problems:\n        shouting-toad page-data out/crawl.shoutingtoad --gsc Pages.csv --out page-data.csv"
        ),
        Some("export-bundles") => format!(
            "USAGE:\n{USAGE_EXPORT_BUNDLES}\n\nOPTIONS:\n    --out <DIR>             Output folder for bundle JSON files (required)\n    --max-text-chars <N>    Maximum characters of visible text per bundle (default: 20000)\n\nOUTPUT FILES:\n    DIR/<n>-<slug>.json     One compact JSON bundle per internal 200 HTML page\n    DIR/index.json          Summary array of {{ file, url, title, issues }}\n\n{EXIT_CODES}\n\nEXAMPLES:\n    Export bundles from a saved crawl:\n        shouting-toad export-bundles out/crawl.shoutingtoad --out bundles/"
        ),
        Some("alt-text") => format!(
            "USAGE:\n{USAGE_ALT_TEXT}\n\nOPTIONS:\n    --ai-url <URL>          Address of an OpenAI-compatible server, for example a vision model in Ollama or\n                            LM Studio on your computer (http://localhost:11434/v1). Free, and the pictures stay\n                            with you. If it needs a key, set SHOUTINGTOAD_AI_KEY\n    --ai <NAME>             openai, anthropic or gemini, with OPENAI_API_KEY, ANTHROPIC_API_KEY or GEMINI_API_KEY.\n                            The pictures are sent to that service, and it charges you for each one\n    --model <NAME>          Model to ask; it must be able to see pictures\n    --max <N>               Pictures to describe, the ones on most pages first (default 50)\n    --out <FILE>            Output CSV file (default: alt_text_suggestions.csv)\n\nOUTPUT:\n    One row per picture: where it is, why it was picked (no alt attribute, a generic word or a file\n    name) and the suggestion. Pictures with alt=\"\" are decorative on purpose and left alone.\n    Suggestions can be wrong: read each one before you use it. Nothing on the site is changed.\n\n{EXIT_CODES}\n\nEXAMPLES:\n    With a model on your own computer:\n        shouting-toad alt-text out/crawl.shoutingtoad --ai-url http://localhost:11434/v1 --model qwen3.5:4b"
        ),
        Some("check-sources") => format!(
            "USAGE:\n{USAGE_SOURCES}\n\nOPTIONS:\n    --out <FILE>            Output CSV file (default: source_check.csv)\n    --timeout <SECS>        Request timeout in seconds (default: 20)\n\nHOW IT WORKS:\n    Takes every sentence with a link to another site, and looks up its quotes (three words or\n    more) and numbers on the linked page. A sentence that only names its source, such as\n    \"Source: the 2026 report\", stands for the sentence before it. Years, dates and bare numbers\n    below 10 are left out. With several links in a sentence, it is\n    enough that one of the pages has it. A draft works too: give it a saved HTML file.\n\nOUTPUT:\n    One row per quote or number: Found, Rounded (with the exact figure), Not found, or why the\n    page could not be read. \"Not found\" means look at it: the figure can be in a picture, a PDF\n    or a part of the page that needs JavaScript, and some sites show different visitors\n    different versions of a page. \"Found\" means that the page has it, not that\n    it means the same there.\n    No AI is used, and nothing is sent except normal requests to the linked pages.\n\n{EXIT_CODES}\n\nEXAMPLES:\n    Before you publish:\n        shouting-toad check-sources draft.html"
        ),
        Some("scan") => format!(
            "USAGE:\n{USAGE_SCAN}\n\nOPTIONS:\n    --pages <N>             Homepage plus key pages to fetch, from 1 to 10 (default: 3)\n    --json                  Print one JSON document to stdout\n    --timeout <SECS>        Request timeout in seconds (default: 20)\n    --user-agent <UA>       Custom user agent\n\n{EXIT_CODES}\n\nEXAMPLES:\n    Scan a site and print JSON for scripts or tools:\n        shouting-toad scan https://example.com --json"
        ),
        Some("checks") => format!("USAGE:\n{USAGE_CHECKS}\n\n{EXIT_CODES}"),
        Some("rules") => format!("USAGE:\n{USAGE_RULES}\n\n{EXIT_CODES}"),
        Some("wayback") => format!(
            "USAGE:\n{USAGE_WAYBACK}\n\nSUBCOMMANDS:\n    list        List Wayback Machine captures for a URL or site\n    download    Download archived files for a URL or site\n    history     Summarise captures by URL and year from the index\n    relink      Rewrite links in a downloaded mirror for offline browsing\n\nRun `shouting-toad wayback <SUBCOMMAND> --help` for options.\n\nPACING:\n    Sends one request at a time (one reader at a time), at 20 CDX requests per\n    minute by default (ceiling 40). Pauses on HTTP 429 and stops with exit\n    code 4 after 3 consecutive 429s.\n    Requesting a full site or domain list is only for sites you may ask about.\n\n{EXIT_CODES}"
        ),
        Some("wayback list") => format!(
            "USAGE:\n{USAGE_WAYBACK}\n\nOPTIONS:\n    --match <MODE>          exact (default), prefix, host or domain\n    --from <TS>             Start timestamp (1 to 14 digits, inclusive)\n    --to <TS>               End timestamp (1 to 14 digits, inclusive)\n    --all                   Include all HTTP statuses, not only 200\n    --changes-only          Drop consecutive captures with the same digest\n    --newest                Keep only the newest capture per URL\n    --at <TS>               Keep the newest capture at or before TS per URL\n    --limit <N>             Stop after N captures\n    --page-size <N>         Rows per CDX request (default: 5000)\n    --json                  Write JSON lines instead of CSV\n    --out <FILE>            Output file (default: stdout)\n    --cdx-rate <N>          CDX requests per minute (default: 20, ceiling: 40)\n    --resume-key <KEY>      Resume from a previous CDX resume key\n    --quiet, -q             Do not print progress lines to stderr\n\nOUTPUT:\n    CSV columns (default): timestamp,original,mimetype,status,digest,length,archive_url\n    --json: one JSON object per line with the same field names\n\nPACING:\n    Sends one request at a time (one reader at a time), at 20 requests per\n    minute by default. Pauses on HTTP 429 and stops with exit code 4 after 3\n    consecutive 429 responses.\n    Requesting a full site or domain list is only for sites you may ask about.\n\n{EXIT_CODES}"
        ),
        _ => format!(
            "{HEADER}\n\nUSAGE:\n{USAGE_DESKTOP}\n{USAGE_CRAWL}\n{USAGE_LIST}\n{USAGE_COMPARE}\n{USAGE_MIGRATE}\n{USAGE_VALIDATE}\n{USAGE_REEXTRACT}\n{USAGE_SAMPLE}\n{USAGE_EXPORT_BUNDLES}\n{USAGE_PAGE_DATA}\n{USAGE_ALT_TEXT}\n{USAGE_SOURCES}\n{USAGE_SCAN}\n{USAGE_CHECKS}\n{USAGE_RULES}\n{USAGE_WAYBACK}\n{USAGE_META}\n\nOPTIONS:\n{opts}\n{OPT_LIST}\n\n{OPT_COMPARE_NOTE}\n\nOUTPUT FILES:\n{OUT_CRAWL}\n{OUT_COMPARE}\n{OUT_MIGRATE}\n{OUT_VALIDATE}\n{OUT_REEXTRACT}\n{OUT_SAMPLE}\n\n{EXIT_CODES}\n\n{EXAMPLES}"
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
            | "sample" | "export-bundles" | "page-data" | "alt-text" | "check-sources"
            | "scan" | "checks" | "rules"),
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
        Some("wayback") => {
            if rest.get(1).map(|s| s.as_str()) == Some("list")
                && rest[2..].iter().any(|a| a == "--help" || a == "-h")
            {
                println!("{}", help_text(Some("wayback list")));
                return 0;
            }
            if rest.get(1).map(|s| s.as_str()) == Some("download")
                && rest[2..].iter().any(|a| a == "--help" || a == "-h")
            {
                println!("{}", crate::archive::cli::download_help());
                return 0;
            }
            if rest.get(1).map(|s| s.as_str()) == Some("history")
                && rest[2..].iter().any(|a| a == "--help" || a == "-h")
            {
                println!("{}", crate::archive::cli::history_help());
                return 0;
            }
            if rest.get(1).map(|s| s.as_str()) == Some("relink")
                && rest[2..].iter().any(|a| a == "--help" || a == "-h")
            {
                println!("{}", crate::archive::cli::relink_help());
                return 0;
            }
            if rest[1..].iter().any(|a| a == "--help" || a == "-h") {
                println!("{}", help_text(Some("wayback")));
                return 0;
            }
            wayback_cmd(&rest[1..])
        }
        Some(
            cmd @ ("crawl" | "list" | "compare" | "migrate" | "validate-redirects" | "reextract"
            | "sample" | "export-bundles" | "page-data" | "alt-text" | "check-sources"
            | "scan"),
        ) => {
            let result = match cmd {
                "compare" => compare::cli(&rest),
                "migrate" => crate::migrate::cli(&rest),
                "validate-redirects" => crate::migrate::validate_cli(&rest),
                "reextract" => crate::htmlstore::reextract_cli(&rest),
                "sample" => crate::sample::cli(&rest),
                "export-bundles" => crate::bundles::export_bundles_cli(&rest),
                "page-data" => crate::pagedata::cli(&rest),
                "alt-text" => crate::alttext::cli(&rest),
                "check-sources" => crate::sources::cli(&rest),
                "scan" => crate::bundles::scan_cli(&rest),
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

const VALID_EXPORTS: [&str; 19] = [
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
    "contacts",
    "schema",
    "hreflang",
    "render_details",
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
        "contacts.csv" => "contacts",
        "schema.csv" => "schema",
        "hreflang.csv" => "hreflang",
        "render_details.csv" => "render_details",
        _ => unreachable!("unknown export file {filename}"),
    }
}

/// Collect crawler events into `crawl`, returning `true` when archive rate limits stopped the run.
pub(crate) fn collect_events(
    handle: crawler::Handle,
    crawl: &mut Crawl,
    quiet: bool,
    mut on_page: impl FnMut(&crate::model::Page) -> Result<bool, String>,
) -> Result<bool, String> {
    if !quiet {
        eprintln!("Crawling {} …", crawl.start_url);
    }
    for ev in handle.rx.iter() {
        match ev {
            Event::Page(p) => {
                if !on_page(&p)? {
                    continue;
                }
                crawl.pages.push(*p);
            }
            Event::Site(s) => crawl.site = *s,
            Event::DnsInfo(info) => crawl.dns_info = info,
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
    Ok(handle
        .rate_limited
        .load(std::sync::atomic::Ordering::Relaxed))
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
    let mut urls_file: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut crux = crate::cwv::CruxConfig::default();
    let mut max_local_errors: f64 = 3.0;
    let mut page_match_set = false;
    let mut threads_set = false;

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
            "--threads" => {
                cfg.threads = num(val("--threads")?, "--threads")?.clamp(1, 64);
                threads_set = true;
            }
            "--delay" => cfg.delay_ms = num(val("--delay")?, "--delay")? as u64,
            "--timeout" => cfg.timeout_secs = num(val("--timeout")?, "--timeout")? as u64,
            "--dns" => {
                let items = crate::dns::parse_server_list(&val("--dns")?)?;
                cfg.dns = items.join(",");
            }
            "--doh" => {
                let url = val("--doh")?;
                crate::dns::validate_doh_url(&url)?;
                cfg.doh = url.trim().to_string();
            }
            "--dns-records" => cfg.dns_records = true,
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
            "--screenshots" => {
                cfg.screenshots = val("--screenshots")?;
                cfg.phone = true;
                cfg.render = true;
            }
            "--phone" => {
                cfg.phone = true;
                cfg.render = true;
            }
            "--axe" => {
                cfg.axe = true;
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
            "--follow-hreflang" => cfg.follow_hreflang = true,
            "--fail-on" => fail_on = Some(compare::parse_level(&val("--fail-on")?)?),
            "--fail-on-check" => fail_check_ids.push(val("--fail-on-check")?),
            "--rules" => rule_paths.push(PathBuf::from(val("--rules")?)),
            "--fingerprints" => cfg.fingerprints = val("--fingerprints")?,
            "--no-tech" => cfg.tech = false,
            "--contacts" => cfg.contacts = true,
            "--ai-labels" => cfg.ai_labels = true,
            "--urls" => {
                if !list_mode {
                    return Err("--urls works with list only".into());
                }
                urls_file = Some(val("--urls")?);
            }
            "--from-store" => cfg.from_store = val("--from-store")?,
            "--wayback" => cfg.wayback = validate_ts(&val("--wayback")?, "--wayback")?,
            "--cc-index" => {
                let id = val("--cc-index")?;
                let trimmed = id.trim();
                crate::archive::cc::validate_crawl_id(trimmed)?;
                cfg.cc_index = trimmed.to_string();
            }
            "--warc" => cfg.warc = val("--warc")?,
            s if gate.option(s, &mut val)? => {}
            s if s.starts_with("--") => return Err(format!("unknown option '{s}'")),
            s => positionals.push(s.to_string()),
        }
    }
    gate.check()?;
    if !cfg.dns.is_empty() && !cfg.doh.is_empty() {
        return Err("--dns and --doh cannot be used together".into());
    }
    if !list_mode && (cfg.per_site_pages > 0 || page_match_set) {
        return Err("--per-site-pages works with list only".into());
    }
    if page_match_set && cfg.per_site_pages == 0 {
        return Err("--page-match needs --per-site-pages".into());
    }
    crawler::check_replay_flags(list_mode, &cfg)?;
    let has_store = !cfg.from_store.trim().is_empty();
    let has_wayback = !cfg.wayback.trim().is_empty();
    let has_warc = !cfg.warc.trim().is_empty();
    let has_cc = !cfg.cc_index.trim().is_empty();
    if has_store || has_wayback || has_warc || has_cc {
        // A replay holds only the listed pages: linked images, scripts and other sites would all
        // come back "not found", and each one would cost the archive two requests.
        cfg.check_external = false;
        cfg.check_resources = false;
    }
    if cfg.ai_labels && !cfg.check_resources {
        return Err(
            "--ai-labels reads live pictures: it does not work with --no-resources or an archive"
                .into(),
        );
    }
    if (has_wayback || has_cc) && cfg.threads > 1 {
        let flag = if has_wayback {
            "--wayback"
        } else {
            "--cc-index"
        };
        if threads_set && !quiet {
            eprintln!(
                "Note: {flag} uses 1 thread (one reader at a time); ignoring --threads {}",
                cfg.threads
            );
        }
        cfg.threads = 1;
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
    let (target, mut seeds): (String, Vec<String>) = if list_mode {
        if urls_file.is_some() && !positionals.is_empty() {
            return Err("--urls cannot be used with positional arguments".into());
        }
        let read_list_file = |path: &str| -> Result<(String, Vec<String>), String> {
            let urls = std::fs::read_to_string(path)
                .map_err(|e| format!("could not read {path}: {e}"))?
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
                .collect();
            Ok((path.to_string(), urls))
        };
        if let Some(path) = urls_file {
            read_list_file(&path)?
        } else if !positionals.is_empty()
            && positionals.iter().all(|s| {
                s.get(..7)
                    .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
                    || s.get(..8)
                        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
            })
        {
            let urls: Vec<String> = positionals
                .iter()
                .filter_map(|s| match crawler::normalize_url(s) {
                    Ok(_) => Some(s.clone()),
                    Err(e) => {
                        eprintln!("warning: skipping {e}");
                        None
                    }
                })
                .collect();
            (positionals[0].clone(), urls)
        } else if positionals.len() > 1 {
            return Err(format!("unexpected argument '{}'", positionals[1]));
        } else if let Some(t) = positionals.into_iter().next() {
            read_list_file(&t)?
        } else if has_warc {
            let idx = crate::warc::open(std::path::Path::new(cfg.warc.trim()))?;
            let mut urls: Vec<String> = idx
                .urls()
                .into_iter()
                .filter(|u| crawler::normalize_url(u).is_ok())
                .collect();
            if urls.is_empty() {
                return Err(format!(
                    "no HTTP response records found in {}",
                    cfg.warc.trim()
                ));
            }
            urls.truncate(cfg.max_urls);
            (cfg.warc.clone(), urls)
        } else {
            return Err("list needs a file of URLs".into());
        }
    } else {
        if positionals.len() > 1 {
            return Err(format!("unexpected argument '{}'", positionals[1]));
        }
        let t = positionals.into_iter().next().ok_or("crawl needs a URL")?;
        (t.clone(), vec![t])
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
    let backend_name = if has_store {
        "saved-html"
    } else if has_wayback {
        "wayback"
    } else if has_warc {
        "warc"
    } else if has_cc {
        "commoncrawl"
    } else {
        "live"
    };
    let mut run_json = serde_json::json!({
        "shoutingtoad": version,
        "fingerprints": fp_version,
        "command": command,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "mode": if list_mode { "list" } else { "crawl" },
        "backend": backend_name,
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
    let mut rate_limited = false;
    let custom_dns = !cfg.dns.is_empty() || !cfg.doh.is_empty();
    let contacts_on = cfg.contacts;
    let follow_hreflang = cfg.follow_hreflang;
    let mut dns_resolver = None;
    if !seeds.is_empty() {
        let handle = crawler::start(seeds, list_mode, cfg)?;
        dns_resolver = handle.dns.clone();
        rate_limited = collect_events(handle, &mut crawl, quiet, |p| {
            if done_urls.contains(&p.url) {
                return Ok(false);
            }
            if let Some(w) = ndjson_writer.as_mut() {
                serde_json::to_writer(&mut *w, p)
                    .map_err(std::io::Error::other)
                    .and_then(|()| w.write_all(b"\n"))
                    .and_then(|()| w.flush())
                    .map_err(|e| format!("could not write pages.ndjson: {e}"))?;
            }
            Ok(true)
        })?;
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
    let hreflang_rows = if follow_hreflang {
        report::hreflang_rows(&c.pages)
    } else {
        Vec::new()
    };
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
    let write_hosts = list_mode || !c.dns_info.is_empty() || {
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
    if contacts_on && c.pages.iter().any(|p| !p.contacts.is_empty()) {
        exports.push((
            "contacts.csv",
            Box::new(move || report::contacts_csv_to(file("contacts.csv")?, c).map(drop)),
        ));
    }
    if c.pages.iter().any(|p| !p.schema.is_empty()) {
        exports.push((
            "schema.csv",
            Box::new(move || report::schema_csv_to(file("schema.csv")?, c).map(drop)),
        ));
    }
    if c.pages.iter().any(|p| p.rendered.is_some()) {
        exports.push((
            "render_details.csv",
            Box::new(move || {
                report::render_details_csv_to(file("render_details.csv")?, c, a).map(drop)
            }),
        ));
    }
    if !hreflang_rows.is_empty() {
        let rows = &hreflang_rows;
        exports.push((
            "hreflang.csv",
            Box::new(move || report::hreflang_csv_to(file("hreflang.csv")?, rows).map(drop)),
        ));
    }
    let mut left_out = false;
    let exports_filter = match exports_filter {
        Some(set) => Some(set),
        None if list_mode && crawl.pages.len() > 5_000 && format != Format::Ndjson => {
            left_out = true;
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
    let labels = || crawl.pages.iter().filter_map(|p| p.ai_label.as_deref());
    if labels().next().is_some() {
        println!(
            "AI labels: {} of {} pictures say they were made or edited with AI (AI Label column in images.csv). A picture without a label can still be AI-made.",
            labels().filter(|l| crate::ailabel::is_ai(l)).count(),
            labels().count()
        );
    }
    println!("Reports written to {}", out.display());
    if left_out {
        println!(
            "Left out: inlinks.csv, outlinks.csv and images.csv (a list of over 5,000 URLs). Pass --exports all to write them."
        );
    }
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
    let exit_code = if rate_limited {
        eprintln!("Stopped by archive.org rate limits. Resume with --resume.");
        4
    } else if local_pct > max_local_errors {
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
        if let Some(resolver) = &dns_resolver {
            let stats = resolver.stats();
            if custom_dns || stats.lookups > 0 {
                obj.insert("dns".to_string(), serde_json::json!(stats));
            }
        }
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
       shouting-toad rules list <PATH|NAME>…"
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

fn wayback_cmd(args: &[String]) -> i32 {
    match args.split_first() {
        Some((sub, rest)) if sub == "list" => match wayback_list_cmd(rest) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        Some((sub, rest)) if sub == "download" => crate::archive::cli::download_cli(rest),
        Some((sub, rest)) if sub == "history" => crate::archive::cli::history_cli(rest),
        Some((sub, rest)) if sub == "relink" => crate::archive::cli::relink_cli(rest),
        Some((other, _)) => {
            eprintln!(
                "error: unknown wayback subcommand '{other}'\n\n{}",
                help_text(Some("wayback"))
            );
            1
        }
        None => {
            eprintln!("{}", help_text(Some("wayback")));
            1
        }
    }
}

fn validate_ts(s: &str, flag: &str) -> Result<String, String> {
    let t = s.trim();
    if t.is_empty() || t.len() > 14 || !t.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{flag} must be 1 to 14 digits (got '{s}')"));
    }
    Ok(t.to_string())
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty() && !s.contains(|c: char| c.is_whitespace() || c == '"') {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('"', "\\\""))
    }
}

fn format_resume_cmd(args: &[String], key: Option<&str>) -> String {
    let mut parts = vec![
        "shouting-toad".to_string(),
        "wayback".to_string(),
        "list".to_string(),
    ];
    let mut skip_next = false;
    for a in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if a == "--resume-key" {
            skip_next = true;
            continue;
        }
        if a.starts_with("--resume-key=") {
            continue;
        }
        parts.push(shell_quote(a));
    }
    if let Some(k) = key {
        parts.push("--resume-key".to_string());
        parts.push(shell_quote(k));
    }
    parts.join(" ")
}

fn write_capture_row(
    w: &mut dyn Write,
    c: &crate::archive::cdx::Capture,
    json_lines: bool,
) -> std::io::Result<()> {
    let archive_url = c.raw_url();
    if json_lines {
        let obj = serde_json::json!({
            "timestamp": c.timestamp,
            "original": c.original,
            "mimetype": c.mimetype,
            "status": c.status,
            "digest": c.digest,
            "length": c.length,
            "archive_url": archive_url,
        });
        serde_json::to_writer(&mut *w, &obj).map_err(std::io::Error::other)?;
        w.write_all(b"\n")
    } else {
        let status = c.status.map(|s| s.to_string()).unwrap_or_default();
        let length = c.length.map(|n| n.to_string()).unwrap_or_default();
        let line = report::csv_row(&[
            &c.timestamp,
            &c.original,
            &c.mimetype,
            &status,
            &c.digest,
            &length,
            &archive_url,
        ]);
        w.write_all(line.as_bytes())
    }
}

fn wayback_list_cmd(args: &[String]) -> Result<i32, String> {
    use crate::archive::cdx::{
        dedupe_by_digest, nearest_at, newest_per_url, Capture, CdxClient, CdxQuery, MatchType,
        StatusFilter,
    };
    use crate::archive::pace::ArchivePacers;
    use crate::archive::{archive_client, ArchiveError};
    use std::collections::HashMap;
    use std::str::FromStr;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    let mut target: Option<String> = None;
    let mut match_type = MatchType::Exact;
    let mut from: Option<String> = None;
    let mut to: Option<String> = None;
    let mut all_statuses = false;
    let mut changes_only = false;
    let mut newest = false;
    let mut at_ts: Option<String> = None;
    let mut max_rows: Option<usize> = None;
    let mut page_size: usize = 5000;
    let mut json_lines = false;
    let mut out_file: Option<PathBuf> = None;
    let mut cdx_rate: Option<u32> = None;
    let mut resume_key: Option<String> = None;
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
            "--all" => all_statuses = true,
            "--changes-only" => changes_only = true,
            "--newest" => newest = true,
            "--at" => at_ts = Some(validate_ts(&val("--at")?, "--at")?),
            "--limit" => max_rows = Some(num(val("--limit")?, "--limit")?),
            "--page-size" => {
                let n = num(val("--page-size")?, "--page-size")?;
                if n == 0 {
                    return Err("--page-size must be at least 1".into());
                }
                page_size = n;
            }
            "--json" => json_lines = true,
            "--out" => out_file = Some(PathBuf::from(val("--out")?)),
            "--cdx-rate" => {
                let n = num(val("--cdx-rate")?, "--cdx-rate")?;
                if n == 0 {
                    return Err("--cdx-rate must be at least 1".into());
                }
                cdx_rate = Some(n as u32);
            }
            "--resume-key" => resume_key = Some(val("--resume-key")?),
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

    if newest && at_ts.is_some() {
        return Err("--newest and --at cannot be used together".into());
    }
    let url = target.ok_or("wayback list needs a URL")?;

    let mut query = CdxQuery::new(url);
    query.match_type = match_type;
    query.from = from;
    query.to = to;
    query.statuses = if all_statuses {
        StatusFilter::All
    } else {
        StatusFilter::Ok200
    };
    query.page_size = page_size;
    query.max_rows = max_rows;
    query.resume_key = resume_key;

    let pacers = match cdx_rate {
        Some(rate) => ArchivePacers::with_rates(rate, 60),
        None => ArchivePacers::default(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let client = CdxClient::new(archive_client(crawler::DEFAULT_UA, 30), pacers.cdx, stop);

    let open_writer = || -> Result<Box<dyn Write>, String> {
        match &out_file {
            Some(p) => {
                let f = File::create(p)
                    .map_err(|e| format!("could not create {}: {e}", p.display()))?;
                Ok(Box::new(BufWriter::new(f)))
            }
            None => Ok(Box::new(BufWriter::new(std::io::stdout()))),
        }
    };

    let needs_buffer = newest || at_ts.is_some();
    let mut page_num = 0usize;
    let mut total_rows = 0usize;

    if needs_buffer {
        let mut collected: Vec<Capture> = Vec::new();
        let res = client.query(&query, &mut |page| {
            page_num += 1;
            total_rows += page.len();
            if !quiet {
                eprintln!("CDX page {page_num}, {total_rows} rows");
            }
            collected.extend_from_slice(page);
            true
        });
        match res {
            Ok(_) => {}
            Err(ArchiveError::RateLimited) => {
                let key = client.last_resume_key();
                let cmd = format_resume_cmd(args, key.as_deref());
                eprintln!("Stopped by archive.org rate limits. Resume with: {cmd}");
                return Ok(4);
            }
            Err(e) => {
                eprintln!("error: {e}");
                return Ok(e.exit_code());
            }
        }
        if changes_only {
            collected = dedupe_by_digest(collected);
        }
        if newest {
            collected = newest_per_url(&collected);
        } else if let Some(ts) = &at_ts {
            collected = nearest_at(&collected, ts);
        }

        let mut w = open_writer()?;
        if !json_lines {
            w.write_all(b"timestamp,original,mimetype,status,digest,length,archive_url\n")
                .map_err(|e| format!("write error: {e}"))?;
        }
        for c in &collected {
            write_capture_row(&mut *w, c, json_lines).map_err(|e| format!("write error: {e}"))?;
        }
        w.flush().map_err(|e| format!("write error: {e}"))?;
        return Ok(0);
    }

    let mut w = open_writer()?;
    if !json_lines {
        w.write_all(b"timestamp,original,mimetype,status,digest,length,archive_url\n")
            .map_err(|e| format!("write error: {e}"))?;
    }
    let mut last_digest: HashMap<String, String> = HashMap::new();
    let mut write_err: Option<String> = None;

    let res = client.query(&query, &mut |page| {
        page_num += 1;
        total_rows += page.len();
        if !quiet {
            eprintln!("CDX page {page_num}, {total_rows} rows");
        }
        for c in page {
            if changes_only {
                if last_digest.get(&c.urlkey) == Some(&c.digest) {
                    continue;
                }
                last_digest.insert(c.urlkey.clone(), c.digest.clone());
            }
            if let Err(e) = write_capture_row(&mut *w, c, json_lines) {
                write_err = Some(format!("write error: {e}"));
                return false;
            }
        }
        if let Err(e) = w.flush() {
            write_err = Some(format!("write error: {e}"));
            return false;
        }
        true
    });

    if let Some(e) = write_err {
        return Err(e);
    }
    match res {
        Ok(_) => {
            w.flush().map_err(|e| format!("write error: {e}"))?;
            Ok(0)
        }
        Err(ArchiveError::RateLimited) => {
            let key = client.last_resume_key();
            let cmd = format_resume_cmd(args, key.as_deref());
            eprintln!("Stopped by archive.org rate limits. Resume with: {cmd}");
            Ok(4)
        }
        Err(e) => {
            eprintln!("error: {e}");
            Ok(e.exit_code())
        }
    }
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
