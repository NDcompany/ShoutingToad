//! Multi-threaded spider. Fetches URLs, parses HTML and streams [`Page`]s out.

use crate::backend::{
    CommonCrawlBackend, FetchBackend, FetchRequest, FetchResponse, LiveBackend, SavedHtmlBackend,
    WarcBackend, WaybackBackend, ACCEPT_HTML, ARCHIVE_TIMESTAMP_HEADER, ARCHIVE_URL_HEADER,
    HTML_LIMIT,
};
use crate::hosts::{host_key, HostTable};
use crate::model::{Page, RobotsInfo, RobotsRow, SiteInfo, SitemapInfo, Source};
use crate::parse::{decode_body, parse_html_probed};
use crate::robots::Robots;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use url::Url;

pub const DEFAULT_UA: &str = concat!(
    "Mozilla/5.0 (compatible; ShoutingToad/",
    env!("CARGO_PKG_VERSION"),
    "; +https://github.com/NDcompany/ShoutingToad)"
);

pub const DEFAULT_PAGE_MATCH: &str = "price|pricing|prices|rates|tarief|tarieven|preise|preis|prix|tarifs|precios|prezzi|book|booking|appointment|reserv|contact|about|team|services|menu";

const RESOURCE_LIMIT: usize = 25 * 1024 * 1024;
const MAX_SITEMAPS: usize = 200;
const MAX_REDIRECTS: u8 = 10;

/// Saved crawl state written periodically and used by `--resume`.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Checkpoint {
    pub seen: Vec<String>,
    pub queue: Vec<(String, usize, Source)>,
    pub meta: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub max_depth: usize,
    pub max_urls: usize,
    pub threads: usize,
    pub delay_ms: u64,
    pub timeout_secs: u64,
    pub user_agent: String,
    pub respect_robots: bool,
    pub crawl_subdomains: bool,
    pub check_external: bool,
    pub check_resources: bool,
    pub follow_nofollow: bool,
    pub crawl_sitemaps: bool,
    pub include: String,
    pub exclude: String,
    pub custom_search: String,
    pub custom_extract: String,
    /// Matches kept per page for `--extract`.
    pub extract_max: usize,
    /// Folder to keep each fetched HTML page in, gzip-compressed (see [`crate::htmlstore`]); empty = off.
    #[serde(skip)]
    pub save_html: String,
    /// Pages larger than this (KB, decompressed) are not kept.
    pub save_html_max_kb: usize,
    /// After the crawl, test what AI crawlers can fetch (see [`crate::ai_search`]).
    pub ai_bots: bool,
    /// Render internal HTML pages with the installed Chrome/Edge (see [`crate::render`]).
    pub render: bool,
    /// Browser executable; empty = detect.
    pub browser_path: String,
    /// Browser tabs rendering at once (never more than `threads`).
    pub render_tabs: usize,
    /// With `render`: load images too, and lay every page out at phone width.
    pub phone: bool,
    /// With `render`: run axe-core's WCAG A and AA rules on every page.
    pub axe: bool,
    /// With `render`: folder for full-page desktop and phone screenshots; empty = none. Turns
    /// `phone` on.
    pub screenshots: String,
    /// Longest Retry-After to wait for on a 429, in seconds.
    pub max_retry_after_secs: u64,
    /// Retry rate-limited URLs once more at the end of the crawl.
    pub retry_pass: bool,
    /// Number of key pages to fetch per listed homepage (0 = off).
    pub per_site_pages: usize,
    /// Regex alternatives (most wanted first) to pick key pages in list mode.
    pub page_match: String,
    /// Fetch hreflang alternates in list mode to check return links and write hreflang.csv.
    pub follow_hreflang: bool,
    /// Run built-in technology and tracker detection on HTML pages.
    pub tech: bool,
    /// Extract role email addresses, social profiles, and company IDs on HTML pages.
    pub contacts: bool,
    /// Download every picture and read whether it carries an AI label (see [`crate::ailabel`]).
    pub ai_labels: bool,
    /// Extra technology fingerprints TOML file; empty = built-in only.
    pub fingerprints: String,
    /// Folder created by `--save-html` to replay instead of fetching live; empty = off.
    pub from_store: String,
    /// Wayback Machine timestamp (1 to 14 digits) to replay instead of fetching live; empty = off.
    pub wayback: String,
    /// Local `.warc` or `.warc.gz` file to replay instead of fetching live; empty = off.
    pub warc: String,
    /// Common Crawl crawl id (e.g. `CC-MAIN-2023-50`) to replay instead of fetching live; empty = off.
    pub cc_index: String,
    /// Custom DNS servers (comma-separated IP or IP:port); empty = system resolver.
    pub dns: String,
    /// DNS-over-HTTPS server URL (must start with `https://`); empty = off.
    pub doh: String,
    /// Look up A, AAAA, CNAME chain, NS, MX and hosting guess per host into `hosts.csv`.
    pub dns_records: bool,
    /// First page id assigned by [`Shared::ids`] (used when resuming).
    #[serde(skip)]
    pub first_id: usize,
    /// File path to write periodic crawl checkpoints to; empty = off.
    #[serde(skip)]
    pub checkpoint: String,
    /// Write a checkpoint every N crawled pages.
    #[serde(skip)]
    pub checkpoint_every: usize,
    /// Checkpoint to resume a site crawl from.
    #[serde(skip)]
    pub resume_from: Option<Arc<Checkpoint>>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            max_depth: 10,
            max_urls: 100_000,
            threads: 6,
            delay_ms: 0,
            timeout_secs: 20,
            user_agent: DEFAULT_UA.to_string(),
            respect_robots: true,
            crawl_subdomains: false,
            check_external: true,
            check_resources: true,
            follow_nofollow: false,
            crawl_sitemaps: true,
            include: String::new(),
            exclude: String::new(),
            custom_search: String::new(),
            custom_extract: String::new(),
            extract_max: crate::htmlstore::MAX_MATCHES,
            save_html: String::new(),
            save_html_max_kb: 5 * 1024,
            ai_bots: true,
            render: false,
            browser_path: String::new(),
            render_tabs: 4,
            phone: false,
            axe: false,
            screenshots: String::new(),
            max_retry_after_secs: 300,
            retry_pass: true,
            per_site_pages: 0,
            page_match: DEFAULT_PAGE_MATCH.to_string(),
            follow_hreflang: false,
            tech: true,
            contacts: false,
            ai_labels: false,
            fingerprints: String::new(),
            from_store: String::new(),
            wayback: String::new(),
            warc: String::new(),
            cc_index: String::new(),
            dns: String::new(),
            doh: String::new(),
            dns_records: false,
            first_id: 1,
            checkpoint: String::new(),
            checkpoint_every: 1000,
            resume_from: None,
        }
    }
}

impl Config {
    /// Lower-case product token used to pick a robots.txt group.
    pub fn robots_agent(&self) -> String {
        let ua = self.user_agent.to_ascii_lowercase();
        for bot in ["googlebot", "bingbot", "shoutingtoad"] {
            if ua.contains(bot) {
                return bot.to_string();
            }
        }
        ua.split(['/', ' ', ';', '('])
            .find(|s| !s.is_empty())
            .unwrap_or("*")
            .to_string()
    }
}

pub enum Event {
    Page(Box<Page>),
    Progress {
        crawled: usize,
        queued: usize,
        active: usize,
    },
    Site(Box<SiteInfo>),
    DnsInfo(Vec<crate::dnsinfo::DnsInfo>),
    Log(String),
    Finished,
}

pub struct Handle {
    pub rx: Receiver<Event>,
    pub stop: Arc<AtomicBool>,
    pub pause: Arc<AtomicBool>,
    pub rate_limited: Arc<AtomicBool>,
    pub dns: Option<Arc<crate::dns::CachingResolver>>,
}

pub fn normalize_url(raw: &str) -> Result<Url, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("Enter a URL to crawl".into());
    }
    let full = if t.contains("://") {
        t.to_string()
    } else {
        format!("https://{t}")
    };
    let mut u = Url::parse(&full).map_err(|e| format!("'{raw}' is not a valid URL: {e}"))?;
    if u.scheme() != "http" && u.scheme() != "https" {
        return Err(format!("'{raw}' must be an http or https URL"));
    }
    if u.host_str().is_none() {
        return Err(format!("'{raw}' has no host name"));
    }
    u.set_fragment(None);
    Ok(u)
}

struct Job {
    url: String,
    depth: usize,
    source: Source,
    /// First URL of the redirect chain that led here; empty when this job starts one.
    origin: String,
    from_seed: Option<String>,
    from_hreflang: bool,
    hops: u8,
    tries: u8,
    retries: u8,
    first_error_class: Option<crate::net::ErrorClass>,
}

impl Job {
    fn new(url: String, depth: usize, source: Source, origin: String) -> Self {
        Self {
            url,
            depth,
            source,
            origin,
            from_seed: None,
            from_hreflang: false,
            hops: 0,
            tries: 0,
            retries: 0,
            first_error_class: None,
        }
    }
}

struct Delayed {
    at: Instant,
    seq: u64,
    job: Job,
}

impl PartialEq for Delayed {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at && self.seq == other.seq
    }
}

impl Eq for Delayed {}

impl PartialOrd for Delayed {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Delayed {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // BinaryHeap is a max-heap; reverse `at` (and `seq`) so the earliest `at` pops first.
        other
            .at
            .cmp(&self.at)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

struct Queue {
    jobs: VecDeque<Job>,
    delayed: BinaryHeap<Delayed>,
    seq: u64,
    in_flight: Vec<(u64, String, usize, Source)>,
    seen: HashSet<String>,
    /// robots.txt and sitemap files in `seen`; they do not count against max_urls.
    meta: usize,
    active: usize,
}

impl Queue {
    fn full(&self, max: usize) -> bool {
        self.seen.len() - self.meta >= max
    }
}

#[derive(Default)]
struct HostHeaders {
    server: HashMap<String, usize>,
    via: HashMap<String, usize>,
}

fn most_common_header(counts: &HashMap<String, usize>) -> String {
    counts
        .iter()
        .max_by(|(ka, va), (kb, vb)| va.cmp(vb).then_with(|| kb.cmp(ka)))
        .map(|(k, _)| k.clone())
        .unwrap_or_default()
}

struct Shared {
    cfg: Config,
    list_mode: bool,
    replay: bool,
    backend: Box<dyn FetchBackend>,
    queue: Mutex<Queue>,
    cv: Condvar,
    stop: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    rate_limited: Arc<AtomicBool>,
    hosts: Arc<HostTable>,
    delay: Duration,
    ids: AtomicUsize,
    crawled: AtomicUsize,
    robots: Mutex<HashMap<String, Option<Arc<Robots>>>>,
    robots_rows: Mutex<HashMap<String, RobotsRow>>,
    tls: Arc<Mutex<HashMap<String, crate::tls::TlsCert>>>,
    dns_hosts: Mutex<HashMap<String, HostHeaders>>,
    /// Grows when the start URL redirects to its www / non-www twin.
    internal_hosts: std::sync::RwLock<HashSet<String>>,
    root_domain: String,
    include: Option<Regex>,
    exclude: Option<Regex>,
    custom_search: Option<Regex>,
    custom_extract: Option<Regex>,
    page_match: Vec<Regex>,
    html_store: Option<crate::htmlstore::Store>,
    ai_sample: crate::ai_search::Sampler,
    /// Rule-pack tests evaluated at parse time, fixed for the whole crawl.
    rules: Option<Arc<crate::rules::Active>>,
    fingerprints: Option<Arc<crate::fingerprints::Fingerprints>>,
    renderer: std::sync::OnceLock<crate::render::Pool>,
    held: Mutex<Vec<(Job, Page)>>,
    in_retry_pass: AtomicBool,
    checkpoint_lock: Mutex<()>,
    tx: Sender<Event>,
}

fn opt_regex(pattern: &str, what: &str) -> Result<Option<Regex>, String> {
    if pattern.trim().is_empty() {
        return Ok(None);
    }
    Regex::new(pattern.trim())
        .map(Some)
        .map_err(|e| format!("{what} pattern is not a valid regex: {e}"))
}

fn split_alternatives(pattern: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    let mut in_class = false;
    let mut escaped = false;
    for (i, c) in pattern.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
            continue;
        }
        if in_class {
            if c == ']' {
                in_class = false;
            }
            continue;
        }
        match c {
            '[' => in_class = true,
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '|' if depth == 0 => {
                out.push(&pattern[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&pattern[start..]);
    out
}

fn compile_page_match(pattern: &str) -> Result<Vec<Regex>, String> {
    let pat = pattern.trim();
    if pat.is_empty() {
        return Ok(Vec::new());
    }
    regex::RegexBuilder::new(pat)
        .case_insensitive(true)
        .build()
        .map_err(|e| format!("--page-match is not a valid regex: {e}"))?;
    split_alternatives(pat)
        .into_iter()
        .filter(|p| !p.is_empty())
        .map(|p| {
            regex::RegexBuilder::new(p)
                .case_insensitive(true)
                .build()
                .map_err(|e| format!("--page-match is not a valid regex: {e}"))
        })
        .collect()
}

fn pick_key_pages(
    links: &[crate::model::Link],
    page_url: &Url,
    alternatives: &[Regex],
    n: usize,
) -> Vec<String> {
    if n == 0 || alternatives.is_empty() {
        return Vec::new();
    }
    let Some(page_host) = page_url.host_str().map(site_host) else {
        return Vec::new();
    };
    let mut candidates: Vec<(usize, usize, String)> = Vec::new();
    for (pos, l) in links.iter().enumerate() {
        if l.nofollow {
            continue;
        }
        let Ok(mut u) = Url::parse(&l.url) else {
            continue;
        };
        if u.scheme() != "http" && u.scheme() != "https" {
            continue;
        }
        u.set_fragment(None);
        let Some(link_host) = u.host_str().map(site_host) else {
            continue;
        };
        if link_host != page_host {
            continue;
        }
        if u == *page_url || (u.path() == page_url.path() && u.query() == page_url.query()) {
            continue;
        }
        let last_seg = u.path().rsplit('/').next().unwrap_or("");
        if let Some((_, ext)) = last_seg.rsplit_once('.') {
            if matches!(
                ext.to_ascii_lowercase().as_str(),
                "jpg"
                    | "jpeg"
                    | "png"
                    | "gif"
                    | "webp"
                    | "svg"
                    | "pdf"
                    | "zip"
                    | "docx"
                    | "xlsx"
                    | "mp4"
                    | "mp3"
                    | "css"
                    | "js"
            ) {
                continue;
            }
        }
        let path = u.path();
        let Some(alt_idx) = alternatives
            .iter()
            .position(|re| re.is_match(&l.anchor) || re.is_match(path))
        else {
            continue;
        };
        candidates.push((alt_idx, pos, u.to_string()));
    }
    candidates.sort_by_key(|(alt_idx, pos, _)| (*alt_idx, *pos));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (_, _, u) in candidates {
        if seen.insert(u.clone()) {
            out.push(u);
            if out.len() >= n {
                break;
            }
        }
    }
    out
}

pub(crate) fn check_replay_flags(list_mode: bool, cfg: &Config) -> Result<(), String> {
    let flags = [
        (!cfg.from_store.trim().is_empty(), "--from-store"),
        (!cfg.wayback.trim().is_empty(), "--wayback"),
        (!cfg.warc.trim().is_empty(), "--warc"),
        (!cfg.cc_index.trim().is_empty(), "--cc-index"),
    ];
    let active: Vec<&str> = flags
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, f)| *f)
        .collect();
    if active.len() > 1 {
        return Err(format!(
            "{} and {} cannot be used together",
            active[0], active[1]
        ));
    }
    if let Some(&flag) = active.first() {
        if !list_mode {
            return Err(format!("{flag} works with list only"));
        }
    }
    Ok(())
}

/// Start a crawl. `list_mode` audits exactly the given URLs without following links.
pub fn start(seeds: Vec<String>, list_mode: bool, mut cfg: Config) -> Result<Handle, String> {
    check_replay_flags(list_mode, &cfg)?;
    crate::net::raise_open_file_limit();
    let has_store = !cfg.from_store.trim().is_empty();
    let has_wayback = !cfg.wayback.trim().is_empty();
    let has_warc = !cfg.warc.trim().is_empty();
    let has_cc = !cfg.cc_index.trim().is_empty();

    let mut urls = Vec::new();
    for s in seeds.iter().filter(|s| !s.trim().is_empty()) {
        urls.push(normalize_url(s)?);
    }
    if urls.is_empty() {
        return Err("Enter at least one URL to crawl".into());
    }

    let root_domain = site_host(urls[0].host_str().unwrap_or(""));
    let internal_hosts: HashSet<String> = urls
        .iter()
        .filter_map(|u| u.host_str().map(site_host))
        .collect();

    let (tx, rx) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    let pause = Arc::new(AtomicBool::new(false));
    let rate_limited = Arc::new(AtomicBool::new(false));
    let first_id = cfg.first_id.max(1);
    let fingerprints = if cfg.tech {
        let fp = if cfg.fingerprints.trim().is_empty() {
            crate::fingerprints::Fingerprints::builtin()
        } else {
            crate::fingerprints::Fingerprints::with_file(cfg.fingerprints.trim())?
        };
        Some(Arc::new(fp))
    } else {
        None
    };
    let delay = Duration::from_millis(cfg.delay_ms);
    let replay = has_store || has_wayback || has_warc || has_cc;
    if (has_wayback || has_cc) && cfg.threads > 1 {
        let label = if has_wayback {
            "Wayback"
        } else {
            "Common Crawl"
        };
        let _ = tx.send(Event::Log(format!(
            "{label} replay uses 1 thread (one reader at a time); ignoring --threads {}",
            cfg.threads
        )));
        cfg.threads = 1;
    }
    type Parts = (
        Box<dyn FetchBackend>,
        Arc<HostTable>,
        Arc<Mutex<HashMap<String, crate::tls::TlsCert>>>,
        Option<Arc<crate::dns::CachingResolver>>,
    );
    let (backend, hosts, tls, dns): Parts = if has_store {
        let b = SavedHtmlBackend::open(std::path::Path::new(cfg.from_store.trim()))?;
        (
            Box::new(b),
            Arc::new(HostTable::default()),
            Arc::new(Mutex::new(HashMap::new())),
            None,
        )
    } else if has_wayback {
        let client = crate::archive::archive_client(&cfg.user_agent, cfg.timeout_secs);
        let pacers = Arc::new(crate::archive::pace::ArchivePacers::default());
        let b = WaybackBackend::new(client, pacers, stop.clone(), cfg.wayback.trim());
        (
            Box::new(b),
            Arc::new(HostTable::default()),
            Arc::new(Mutex::new(HashMap::new())),
            None,
        )
    } else if has_warc {
        let idx = crate::warc::open(std::path::Path::new(cfg.warc.trim()))?;
        let b = WarcBackend::new(idx);
        (
            Box::new(b),
            Arc::new(HostTable::default()),
            Arc::new(Mutex::new(HashMap::new())),
            None,
        )
    } else if has_cc {
        let cc = crate::archive::cc::CcClient::new(cfg.cc_index.trim(), &cfg.user_agent)?
            .with_stop(stop.clone());
        let b = CommonCrawlBackend::new(cc);
        (
            Box::new(b),
            Arc::new(HostTable::default()),
            Arc::new(Mutex::new(HashMap::new())),
            None,
        )
    } else {
        let servers = if cfg.dns.trim().is_empty() {
            Vec::new()
        } else {
            crate::dns::parse_server_list(&cfg.dns)?
        };
        let resolver = Arc::new(crate::dns::CachingResolver::new(&crate::dns::DnsConfig {
            servers,
            doh: cfg.doh.trim().to_string(),
        })?);
        let client = reqwest::blocking::Client::builder()
            .user_agent(cfg.user_agent.clone())
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(cfg.timeout_secs.max(1)))
            .connect_timeout(Duration::from_secs(cfg.timeout_secs.clamp(1, 15)))
            .pool_max_idle_per_host(cfg.threads.max(1))
            // a list crawl rarely returns to a host: the default 90 s piles up open files
            .pool_idle_timeout(Duration::from_secs(15))
            .tls_info(true)
            .dns_resolver(resolver.clone())
            .build()
            .map_err(|e| format!("Could not create HTTP client: {e}"))?;
        let b = LiveBackend::new(client, cfg.timeout_secs, delay, stop.clone());
        let hosts = b.hosts.clone();
        let tls = b.tls.clone();
        (Box::new(b), hosts, tls, Some(resolver))
    };
    let shared = Arc::new(Shared {
        include: opt_regex(&cfg.include, "Include")?,
        exclude: opt_regex(&cfg.exclude, "Exclude")?,
        custom_search: opt_regex(&cfg.custom_search, "Custom search")?,
        custom_extract: opt_regex(&cfg.custom_extract, "Custom extraction")?,
        page_match: compile_page_match(&cfg.page_match)?,
        html_store: match cfg.save_html.trim() {
            "" => None,
            dir => Some(
                crate::htmlstore::Store::open(dir, cfg.save_html_max_kb)
                    .map_err(|e| format!("Could not open --save-html folder {dir}: {e}"))?,
            ),
        },
        rules: crate::rules::active(),
        fingerprints,
        delay,
        cfg,
        list_mode,
        replay,
        backend,
        queue: Mutex::new(Queue {
            jobs: VecDeque::new(),
            delayed: BinaryHeap::new(),
            seq: 0,
            in_flight: Vec::new(),
            seen: HashSet::new(),
            meta: 0,
            active: 0,
        }),
        cv: Condvar::new(),
        stop: stop.clone(),
        pause: pause.clone(),
        rate_limited: rate_limited.clone(),
        hosts,
        ids: AtomicUsize::new(first_id),
        crawled: AtomicUsize::new(0),
        robots: Mutex::new(HashMap::new()),
        robots_rows: Mutex::new(HashMap::new()),
        tls,
        dns_hosts: Mutex::new(HashMap::new()),
        internal_hosts: std::sync::RwLock::new(internal_hosts),
        root_domain,
        ai_sample: Default::default(),
        renderer: std::sync::OnceLock::new(),
        held: Mutex::new(Vec::new()),
        in_retry_pass: AtomicBool::new(false),
        checkpoint_lock: Mutex::new(()),
        tx,
    });

    thread::spawn(move || run(shared, urls));
    Ok(Handle {
        rx,
        stop,
        pause,
        rate_limited,
        dns,
    })
}

/// Closes the browser however the crawl ends (finished, stopped or a panic).
struct CloseBrowser(Arc<Shared>);

impl Drop for CloseBrowser {
    fn drop(&mut self) {
        if let Some(p) = self.0.renderer.get() {
            p.shutdown();
        }
    }
}

fn run(sh: Arc<Shared>, seeds: Vec<Url>) {
    let _close = CloseBrowser(sh.clone());
    // robots.txt + sitemaps for the primary host, before any page is fetched
    let launch = sh.cfg.render.then(|| {
        let sh = sh.clone();
        thread::spawn(move || {
            let c = &sh.cfg;
            let tabs = c.render_tabs.clamp(1, c.threads.max(1));
            match crate::render::Pool::launch(c, tabs, &sh.stop) {
                Ok(p) => {
                    let _ = sh.tx.send(Event::Log(format!(
                        "Rendering JavaScript with {} ({tabs} tabs)",
                        p.browser
                    )));
                    let _ = sh.renderer.set(p);
                    if sh.stop.load(Ordering::Relaxed) {
                        if let Some(p) = sh.renderer.get() {
                            p.shutdown();
                        }
                    }
                }
                Err(e) => {
                    let _ = sh.tx.send(Event::Log(e));
                }
            }
        })
    });
    let setup = if sh.replay {
        None
    } else {
        let (sh, start) = (sh.clone(), seeds[0].clone());
        Some(thread::spawn(move || site_setup(&sh, &start)))
    };
    let setup = match setup {
        Some(h) => {
            if wait_or_stop(&sh, std::slice::from_ref(&h)) {
                h.join().ok()
            } else {
                None
            }
        }
        None => Some((SiteInfo::default(), Vec::new())),
    };
    let launched = launch
        .as_ref()
        .is_none_or(|l| wait_or_stop(&sh, std::slice::from_ref(l)));
    let Some((mut site, sitemap_urls)) = setup.filter(|_| launched) else {
        // Stopped while the browser was starting: Finished must mean it is gone, because the
        // program may exit next and macOS would leave it running. The launch sees `stop` too.
        if let Some(l) = launch {
            let _ = l.join();
        }
        drop(_close);
        let _ = sh.tx.send(Event::Finished);
        return;
    };
    site.rule_probes = sh.rules.iter().flat_map(|a| a.keys()).collect();
    let _ = sh.tx.send(Event::Site(Box::new(site.clone())));

    {
        let mut q = sh.queue.lock().unwrap();
        if let Some(cp) = &sh.cfg.resume_from {
            for u in &cp.seen {
                if !q.seen.insert(u.clone()) {
                    q.meta = q.meta.saturating_sub(1);
                }
            }
            q.meta += cp.meta;
            for (url, depth, source) in &cp.queue {
                q.jobs
                    .push_back(Job::new(url.clone(), *depth, *source, String::new()));
            }
        } else {
            for u in &seeds {
                if q.seen.insert(u.to_string()) {
                    q.jobs
                        .push_back(Job::new(u.to_string(), 0, Source::Seed, String::new()));
                }
            }
        }
    }
    run_workers(&sh);

    // Phase 2: sitemap URLs the link crawl never reached (orphan candidates).
    if sh.cfg.crawl_sitemaps && !sh.replay && !sh.stop.load(Ordering::Relaxed) {
        let mut q = sh.queue.lock().unwrap();
        for u in &sitemap_urls {
            if q.full(sh.cfg.max_urls) {
                break;
            }
            if is_internal(&sh, u) && wanted(&sh, u) && q.seen.insert(u.clone()) {
                q.jobs
                    .push_back(Job::new(u.clone(), 1, Source::Sitemap, String::new()));
            }
        }
        drop(q);
        run_workers(&sh);
    }

    // Retry pass for URLs that kept returning 429 or failed with a local/temporary error.
    let held = std::mem::take(&mut *sh.held.lock().unwrap());
    if !held.is_empty() {
        let has_local = held
            .iter()
            .any(|(_, p)| p.error_class.is_some_and(|c| c.is_local()));
        let limited = |p: &Page| {
            p.status == 429 || p.error_class == Some(crate::net::ErrorClass::RateLimited)
        };
        let has_429 = held.iter().any(|(_, p)| limited(p));
        if !sh.stop.load(Ordering::Relaxed) {
            let _ = sh
                .tx
                .send(Event::Log(format!("Retry pass: {} URLs", held.len())));
            if has_local && !sh.replay {
                let deadline = Instant::now() + Duration::from_secs(10);
                while !sh.stop.load(Ordering::Relaxed) && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(200));
                }
            }
            if has_429 {
                let deadline =
                    Instant::now() + Duration::from_secs(sh.cfg.max_retry_after_secs.max(1));
                loop {
                    if sh.stop.load(Ordering::Relaxed) || Instant::now() >= deadline {
                        break;
                    }
                    let still_waiting = held.iter().any(|(j, p)| {
                        limited(p)
                            && sh
                                .hosts
                                .ready_at(&host_key(&j.url))
                                .is_some_and(|t| t > Instant::now())
                    });
                    if !still_waiting {
                        break;
                    }
                    thread::sleep(Duration::from_millis(200));
                }
            }
        }
        if sh.stop.load(Ordering::Relaxed) {
            for (job, mut page) in held {
                finalize_retries(&mut page, &job);
                emit_page(&sh, page);
            }
        } else {
            sh.in_retry_pass.store(true, Ordering::Relaxed);
            {
                let mut q = sh.queue.lock().unwrap();
                for (mut job, _) in held {
                    job.tries = 0;
                    job.retries = job.retries.saturating_add(1);
                    q.jobs.push_back(job);
                }
            }
            let threads = if has_local {
                (sh.cfg.threads / 4).max(1)
            } else {
                sh.cfg.threads
            };
            run_workers_n(&sh, threads);
        }
    }
    drop(_close);
    site.robots_files = std::mem::take(&mut *sh.robots_rows.lock().unwrap())
        .into_values()
        .collect();
    site.robots_files
        .sort_by(|a, b| a.host.cmp(&b.host).then_with(|| a.url.cmp(&b.url)));
    site.tls = std::mem::take(&mut *sh.tls.lock().unwrap())
        .into_values()
        .collect();
    site.tls.sort_by(|a, b| a.host.cmp(&b.host));
    let _ = sh.tx.send(Event::Site(Box::new(site.clone())));
    if sh.cfg.dns_records && !sh.replay && !sh.stop.load(Ordering::Relaxed) {
        let dns_hosts = std::mem::take(&mut *sh.dns_hosts.lock().unwrap());
        let hosts: Vec<String> = dns_hosts.keys().cloned().collect();
        let servers = if sh.cfg.dns.trim().is_empty() {
            Vec::new()
        } else {
            crate::dns::parse_server_list(&sh.cfg.dns).unwrap_or_default()
        };
        let dns_cfg = crate::dns::DnsConfig {
            servers,
            doh: sh.cfg.doh.trim().to_string(),
        };
        let mut dns_info = crate::dnsinfo::lookup_hosts(&hosts, &dns_cfg);
        for info in &mut dns_info {
            if let Some(hh) = dns_hosts.get(&info.host) {
                let server = most_common_header(&hh.server);
                let via = most_common_header(&hh.via);
                info.hosting_guess = crate::dnsinfo::hosting_guess(
                    &info.cname_chain,
                    &info.ns,
                    &info.a,
                    &server,
                    &via,
                );
            }
        }
        let _ = sh.tx.send(Event::DnsInfo(dns_info));
    }
    // List mode audits given URLs (often old, redirecting ones): no "site" to test bots on.
    if sh.cfg.ai_bots && !sh.list_mode && !sh.replay && !sh.stop.load(Ordering::Relaxed) {
        ai_phase(&sh, site, &seeds[0]);
    }
    if !sh.cfg.checkpoint.is_empty() {
        write_checkpoint(&sh);
    }
    let _ = sh.tx.send(Event::Finished);
}

fn write_checkpoint(sh: &Shared) {
    let path = sh.cfg.checkpoint.trim();
    if path.is_empty() {
        return;
    }
    let _guard = sh.checkpoint_lock.lock().unwrap();
    let cp = {
        let q = sh.queue.lock().unwrap();
        let mut queue = Vec::with_capacity(q.jobs.len() + q.delayed.len() + q.in_flight.len());
        for (_, url, depth, source) in &q.in_flight {
            queue.push((url.clone(), *depth, *source));
        }
        for j in &q.jobs {
            queue.push((j.url.clone(), j.depth, j.source));
        }
        for d in &q.delayed {
            queue.push((d.job.url.clone(), d.job.depth, d.job.source));
        }
        Checkpoint {
            seen: q.seen.iter().cloned().collect(),
            queue,
            meta: q.meta,
        }
    };
    let tmp = format!("{path}.tmp");
    let res = serde_json::to_vec(&cp)
        .map_err(std::io::Error::other)
        .and_then(|bytes| std::fs::write(&tmp, bytes))
        .and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = res {
        let _ = sh.tx.send(Event::Log(format!(
            "Could not write checkpoint {path}: {e}"
        )));
    }
}

/// Test what AI crawlers can fetch on the start page and the most-linked indexable pages, then
/// resend the site info with the results. Runs on its own thread so a stop is still prompt.
/// When no page loaded (the site refuses the crawler), the start URL is still tested; when
/// robots.txt disallows it for the crawl's own user agent, only robots.txt is evaluated.
fn ai_phase(sh: &Arc<Shared>, mut site: SiteInfo, start: &Url) {
    let mut urls = {
        let q = sh.queue.lock().unwrap();
        sh.ai_sample.pick(q.seen.iter(), 5)
    };
    let start_allowed = !sh.cfg.respect_robots
        || robots_for(sh, start)
            .is_none_or(|r| r.is_allowed(&path_and_query(start), &sh.cfg.robots_agent()));
    let fetch_pages = !urls.is_empty() || start_allowed;
    if urls.is_empty() {
        urls.push(start.to_string());
    }
    let Some(home) = urls.first().and_then(|u| Url::parse(u).ok()) else {
        return;
    };
    let _ = sh.tx.send(Event::Log(format!(
        "Testing AI crawler access on {} page(s)",
        urls.len()
    )));
    let job = {
        let sh = sh.clone();
        thread::spawn(move || {
            let robots = robots_for(&sh, &home);
            let fetch = |url: &str, ua: Option<&str>| {
                fetch_once(&sh, url, false, HTML_LIMIT, ACCEPT_HTML, ua)
                    .map(|r| {
                        let ct = header(&r.headers, "content-type").unwrap_or_default();
                        crate::ai_search::Fetched {
                            status: r.status,
                            body: decode_body(&r.body, &ct),
                            headers: r.headers,
                        }
                    })
                    .map_err(|e| e.msg)
            };
            crate::ai_search::test_bots(
                &urls,
                fetch_pages,
                robots.as_deref(),
                &fetch,
                &sh.stop,
                &sh.pause,
                sh.cfg.threads,
            )
        })
    };
    if wait_or_stop(sh, std::slice::from_ref(&job)) && !sh.stop.load(Ordering::Relaxed) {
        if let Ok(report) = job.join() {
            site.ai_bots = Some(report);
            let _ = sh.tx.send(Event::Site(Box::new(site)));
        }
    }
}

fn path_and_query(url: &Url) -> String {
    match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_string(),
    }
}

/// Follow the start URL's redirects. When it lands on the same site (http -> https,
/// bare -> www or the reverse), that host is internal too and site-wide checks
/// (robots.txt, sitemaps, host variants) run against it.
fn resolve_start(sh: &Shared, start: &Url) -> Option<Url> {
    let bare = |u: &Url| {
        u.host_str()
            .unwrap_or("")
            .trim_start_matches("www.")
            .to_string()
    };
    let mut cur = start.clone();
    for _ in 0..5 {
        let r = fetch(sh, cur.as_str(), false, 64 * 1024).ok()?;
        if !(300..400).contains(&r.status) {
            break;
        }
        let next = cur.join(header(&r.headers, "location")?.trim()).ok()?;
        if bare(&next) != bare(start) {
            return None;
        }
        cur = next;
    }
    if cur == *start {
        return None;
    }
    if let Some(h) = cur.host_str() {
        sh.internal_hosts.write().unwrap().insert(site_host(h));
    }
    Some(cur)
}

fn site_setup(sh: &Shared, start: &Url) -> (SiteInfo, Vec<String>) {
    let mut site = SiteInfo::default();
    // Follow a start-URL redirect to its www/non-www twin, but only if robots.txt lets us fetch it.
    let mut start = start.clone();
    let start_allowed = !sh.cfg.respect_robots
        || robots_for(sh, &start)
            .is_none_or(|r| r.is_allowed(&path_and_query(&start), &sh.cfg.robots_agent()));
    if !sh.list_mode && start_allowed {
        if let Some(fin) = resolve_start(sh, &start) {
            start = fin;
        }
    }
    let start = &start;
    let robots = fetch_robots(sh, start, true, &mut site);
    let mut sitemap_urls: Vec<String> = Vec::new();
    if !sh.list_mode {
        sitemap_urls = fetch_sitemaps(sh, start, robots.as_deref(), &mut site);
        site.sitemaps_checked = true;
        if !sh.stop.load(Ordering::Relaxed) {
            check_host_variants(sh, start, &mut site);
        }
    }
    site.sitemap_urls = sitemap_urls.clone();
    (site, sitemap_urls)
}

/// Wait for `handles`, but return false as soon as the crawl is stopped: a thread can sit in a
/// request to a slow server until the timeout. It exits after that request; its result is dropped.
fn wait_or_stop<T>(sh: &Shared, handles: &[thread::JoinHandle<T>]) -> bool {
    while !handles.iter().all(|h| h.is_finished()) {
        if sh.stop.load(Ordering::Relaxed) {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
    true
}

fn run_workers(sh: &Arc<Shared>) {
    run_workers_n(sh, sh.cfg.threads);
}

fn run_workers_n(sh: &Arc<Shared>, threads: usize) {
    let handles: Vec<_> = (0..threads.clamp(1, 64))
        .map(|_| {
            let sh = sh.clone();
            thread::spawn(move || worker(sh))
        })
        .collect();
    wait_or_stop(sh, &handles);
}

fn worker(sh: Arc<Shared>) {
    loop {
        while sh.pause.load(Ordering::Relaxed) && !sh.stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(150));
        }
        let job = {
            let mut q = sh.queue.lock().unwrap();
            loop {
                if sh.stop.load(Ordering::Relaxed) {
                    break None;
                }
                if !q.delayed.is_empty() {
                    let now = Instant::now();
                    while q.delayed.peek().is_some_and(|d| d.at <= now) {
                        let d = q.delayed.pop().unwrap();
                        q.jobs.push_front(d.job);
                    }
                }
                if let Some(j) = q.jobs.pop_front() {
                    if let Some(t) = sh.hosts.ready_at(&host_key(&j.url)) {
                        let seq = q.seq;
                        q.seq += 1;
                        q.delayed.push(Delayed { at: t, seq, job: j });
                        continue;
                    }
                    let flight_id = q.seq;
                    q.seq += 1;
                    q.in_flight
                        .push((flight_id, j.url.clone(), j.depth, j.source));
                    q.active += 1;
                    break Some((flight_id, j));
                }
                if q.delayed.is_empty() && q.active == 0 {
                    break None;
                }
                let wait = q
                    .delayed
                    .peek()
                    .map(|d| d.at.saturating_duration_since(Instant::now()))
                    .unwrap_or(Duration::from_millis(200))
                    .min(Duration::from_millis(200));
                if wait.is_zero() {
                    continue;
                }
                q = sh.cv.wait_timeout(q, wait).unwrap().0;
            }
        };
        let Some((flight_id, job)) = job else {
            sh.cv.notify_all();
            return;
        };

        // A panic on hostile input must not kill the worker: it would leave `active` raised and
        // the crawl waiting forever.
        let (mut page, discovered) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| process(&sh, &job)))
                .unwrap_or_else(|_| {
                    let mut page = base_page(
                        &sh,
                        &job.url,
                        job.depth,
                        job.source,
                        is_internal(&sh, &job.url) || job.from_hreflang,
                    );
                    page.from_seed = job.from_seed.clone();
                    page.error = Some("Internal error while processing this URL".into());
                    page.status_text = "Internal error while processing this URL".into();
                    (page, Vec::new())
                });
        if sh.replay && page.error_class == Some(crate::net::ErrorClass::RateLimited) {
            sh.rate_limited.store(true, Ordering::Relaxed);
            sh.stop.store(true, Ordering::Relaxed);
            let mut q = sh.queue.lock().unwrap();
            q.in_flight.retain(|(id, ..)| *id != flight_id);
            q.active -= 1;
            sh.cv.notify_all();
            return;
        }
        if !sh.stop.load(Ordering::Relaxed) {
            let is_local = page.error_class.is_some_and(|c| c.is_local());
            let is_bot_check = page.error_class == Some(crate::net::ErrorClass::BotCheck);
            let is_limited = !is_bot_check
                && (page.status == 429
                    || page.error_class == Some(crate::net::ErrorClass::RateLimited));
            if is_limited && job.tries < 2 {
                let first_class = job
                    .first_error_class
                    .or(page.error_class)
                    .or(Some(crate::net::ErrorClass::RateLimited));
                let at = sh
                    .hosts
                    .ready_at(&host_key(&job.url))
                    .unwrap_or_else(Instant::now);
                let mut retry = job;
                retry.tries += 1;
                retry.retries = retry.retries.saturating_add(1);
                retry.first_error_class = first_class;
                let (queued, active) = {
                    let mut q = sh.queue.lock().unwrap();
                    q.in_flight.retain(|(id, ..)| *id != flight_id);
                    let seq = q.seq;
                    q.seq += 1;
                    q.delayed.push(Delayed {
                        at,
                        seq,
                        job: retry,
                    });
                    q.active -= 1;
                    (q.jobs.len() + q.delayed.len(), q.active)
                };
                sh.cv.notify_all();
                let _ = sh.tx.send(Event::Progress {
                    crawled: sh.crawled.load(Ordering::Relaxed),
                    queued,
                    active,
                });
                continue;
            }
            if (is_limited || is_local)
                && sh.cfg.retry_pass
                && !sh.in_retry_pass.load(Ordering::Relaxed)
            {
                let mut held_job = job;
                held_job.first_error_class =
                    held_job.first_error_class.or(page.error_class).or_else(|| {
                        (page.status == 429).then_some(crate::net::ErrorClass::RateLimited)
                    });
                sh.held.lock().unwrap().push((held_job, page));
                let (queued, active) = {
                    let mut q = sh.queue.lock().unwrap();
                    q.in_flight.retain(|(id, ..)| *id != flight_id);
                    q.active -= 1;
                    (q.jobs.len() + q.delayed.len(), q.active)
                };
                sh.cv.notify_all();
                let _ = sh.tx.send(Event::Progress {
                    crawled: sh.crawled.load(Ordering::Relaxed),
                    queued,
                    active,
                });
                continue;
            }
        }
        if sh.stop.load(Ordering::Relaxed) && page.error.as_deref() == Some("Stopped") {
            let mut q = sh.queue.lock().unwrap();
            q.in_flight.retain(|(id, ..)| *id != flight_id);
            q.jobs.push_front(job);
            q.active -= 1;
            sh.cv.notify_all();
            return;
        }
        finalize_retries(&mut page, &job);
        if sh.cfg.ai_bots {
            sh.ai_sample.note(&page);
        }
        let crawled = sh.crawled.fetch_add(1, Ordering::Relaxed) + 1;
        let (queued, active) = {
            let mut q = sh.queue.lock().unwrap();
            for d in discovered {
                if q.full(sh.cfg.max_urls) {
                    break;
                }
                if q.seen.insert(d.url.clone()) {
                    q.jobs.push_back(d);
                }
            }
            q.in_flight.retain(|(id, ..)| *id != flight_id);
            q.active -= 1;
            emit_page(&sh, page);
            (q.jobs.len() + q.delayed.len(), q.active)
        };
        sh.cv.notify_all();
        let _ = sh.tx.send(Event::Progress {
            crawled,
            queued,
            active,
        });
        if !sh.cfg.checkpoint.is_empty()
            && crawled.is_multiple_of(sh.cfg.checkpoint_every.max(1))
            && !sh.stop.load(Ordering::Relaxed)
        {
            write_checkpoint(&sh);
        }
    }
}

fn emit_page(sh: &Shared, page: Page) {
    if sh.cfg.dns_records
        && !sh.replay
        && !matches!(page.source, Some(Source::Robots | Source::Sitemap))
    {
        let host = host_key(&page.url);
        if !host.is_empty() {
            let mut map = sh.dns_hosts.lock().unwrap();
            let entry = map.entry(host).or_default();
            if let Some(s) = page
                .header("server")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                *entry.server.entry(s.to_ascii_lowercase()).or_insert(0) += 1;
            }
            if let Some(v) = page.header("via").map(str::trim).filter(|s| !s.is_empty()) {
                *entry.via.entry(v.to_ascii_lowercase()).or_insert(0) += 1;
            }
        }
    }
    let _ = sh.tx.send(Event::Page(Box::new(page)));
}

fn finalize_retries(page: &mut Page, job: &Job) {
    page.retries = job.retries;
    if job.retries > 0 {
        page.first_error_class = job.first_error_class;
    }
}

fn site_host(host: &str) -> String {
    let lower = host.to_ascii_lowercase();
    lower.strip_prefix("www.").unwrap_or(&lower).to_string()
}

fn is_internal(sh: &Shared, url: &str) -> bool {
    let Some(host) = Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(site_host))
    else {
        return false;
    };
    if sh.internal_hosts.read().unwrap().contains(&host) {
        return true;
    }
    sh.cfg.crawl_subdomains
        && (host == sh.root_domain || host.ends_with(&format!(".{}", sh.root_domain)))
}

/// Internal URL passes the include and exclude patterns.
fn wanted(sh: &Shared, u: &str) -> bool {
    sh.include.as_ref().is_none_or(|re| re.is_match(u))
        && sh.exclude.as_ref().is_none_or(|re| !re.is_match(u))
}

fn throttle(sh: &Shared, url: &str) {
    let wait = sh.hosts.reserve(&host_key(url), sh.delay);
    if !wait.is_zero() {
        thread::sleep(wait);
    }
}

type Response = FetchResponse;

/// Browser image Accept header: CDNs (Shopify, Cloudflare, imgix…) negotiate
/// WebP/AVIF from it, so sizes and formats match what visitors receive.
const ACCEPT_IMAGE: &str = "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8";

fn fetch(
    sh: &Shared,
    url: &str,
    head: bool,
    limit: usize,
) -> Result<Response, crate::net::FetchError> {
    fetch_as(sh, url, head, limit, ACCEPT_HTML)
}

fn fetch_as(
    sh: &Shared,
    url: &str,
    head: bool,
    limit: usize,
    accept: &str,
) -> Result<Response, crate::net::FetchError> {
    let key = host_key(url);
    // One dead host with hundreds of links must not cost a full timeout for each of them. Only for
    // external links: the site itself and a listed URL are always tried.
    let skippable = !sh.list_mode && !sh.replay && !is_internal(sh, url);
    if skippable && sh.hosts.given_up(&key) {
        return Err(crate::net::FetchError {
            msg: format!(
                "Timeout: not tried, {} requests in a row to this host timed out",
                crate::hosts::GIVE_UP_AFTER
            ),
            class: crate::net::ErrorClass::Timeout,
        });
    }
    let r = fetch_once(sh, url, head, limit, accept, None);
    if skippable {
        let timed_out = matches!(&r, Err(e) if e.class == crate::net::ErrorClass::Timeout);
        sh.hosts.note(&key, timed_out);
    }
    if matches!(&r, Err(e) if e.class == crate::net::ErrorClass::RateLimited) {
        sh.hosts.rate_limited(&key, Duration::from_secs(5));
    }
    let r = r?;
    if r.status == 429 && !sh.stop.load(Ordering::Relaxed) {
        // Retry-After is seconds or an HTTP date.
        let secs = header(&r.headers, "retry-after")
            .and_then(|v| {
                let v = v.trim();
                v.parse::<u64>().ok().or_else(|| {
                    let at = chrono::DateTime::parse_from_rfc2822(v).ok()?;
                    Some((at.timestamp() - chrono::Utc::now().timestamp()).max(1) as u64)
                })
            })
            .unwrap_or(5)
            .clamp(1, sh.cfg.max_retry_after_secs.max(1));
        sh.hosts
            .rate_limited(&host_key(url), Duration::from_secs(secs));
    }
    Ok(r)
}

fn fetch_once(
    sh: &Shared,
    url: &str,
    head: bool,
    limit: usize,
    accept: &str,
    user_agent: Option<&str>,
) -> Result<Response, crate::net::FetchError> {
    sh.backend.fetch(&FetchRequest {
        url,
        head,
        limit,
        accept,
        user_agent,
    })
}

fn robots_for(sh: &Shared, url: &Url) -> Option<Arc<Robots>> {
    let key = url.origin().ascii_serialization(); // keeps a non-default port
    if let Some(r) = sh.robots.lock().unwrap().get(&key) {
        return r.clone();
    }
    let mut ignored = SiteInfo::default();
    fetch_robots(sh, url, false, &mut ignored)
}

/// Fetch robots.txt for the URL's host, emit it as a page, and cache the rules.
fn fetch_robots(sh: &Shared, url: &Url, primary: bool, site: &mut SiteInfo) -> Option<Arc<Robots>> {
    let key = url.origin().ascii_serialization(); // keeps a non-default port
    let robots_url = format!("{key}/robots.txt");
    let mut current = robots_url.clone();
    let mut redirected = false;
    let mut result = None;
    let mut error_class = None;
    for _ in 0..5 {
        match fetch(sh, &current, false, 1024 * 1024) {
            Ok(r) if (300..400).contains(&r.status) => {
                let loc = header(&r.headers, "location")
                    .and_then(|l| Url::parse(&current).ok()?.join(&l).ok());
                match loc {
                    Some(l) => {
                        redirected = true;
                        current = l.to_string();
                    }
                    None => {
                        result = Some(r);
                        break;
                    }
                }
            }
            Ok(r) => {
                result = Some(r);
                break;
            }
            Err(e) => {
                error_class = Some(e.class);
                let _ = sh.tx.send(Event::Log(format!("robots.txt: {e}")));
                break;
            }
        }
    }
    let rules = result
        .as_ref()
        .filter(|r| r.status == 200)
        .map(|r| Arc::new(Robots::parse(&String::from_utf8_lossy(&r.body))));
    let agent = sh.cfg.robots_agent();
    let (group, allow_rules, disallow_rules) = rules
        .as_ref()
        .map(|r| r.group_summary(&agent))
        .unwrap_or_default();
    let row = RobotsRow {
        host: host_key(&robots_url),
        url: robots_url.clone(),
        status: result.as_ref().map(|r| r.status).unwrap_or(0),
        error_class: if result.is_some() { None } else { error_class },
        bytes: result.as_ref().map(|r| r.body.len()).unwrap_or(0),
        redirected,
        group,
        allow_rules,
        disallow_rules,
        crawl_delay: rules.as_ref().and_then(|r| r.crawl_delay(&agent)),
        sitemaps: rules
            .as_ref()
            .map(|r| r.sitemaps.clone())
            .unwrap_or_default(),
        ai_bots_blocked: rules
            .as_ref()
            .map(|r| {
                crate::ai_search::BOTS
                    .iter()
                    .filter(|b| !r.is_allowed_token("/", b.name))
                    .map(|b| b.name.to_string())
                    .collect()
            })
            .unwrap_or_default(),
    };
    sh.robots_rows.lock().unwrap().insert(row.url.clone(), row);
    if primary {
        site.robots = Some(RobotsInfo {
            url: robots_url.clone(),
            status: result.as_ref().map(|r| r.status).unwrap_or(0),
            size: result.as_ref().map(|r| r.body.len()).unwrap_or(0),
            redirected,
            disallow_all: rules.as_ref().is_some_and(|r| r.disallows_all(&agent)),
            crawl_delay: rules.as_ref().and_then(|r| r.crawl_delay(&agent)),
            sitemap_directives: rules
                .as_ref()
                .map(|r| r.sitemaps.clone())
                .unwrap_or_default(),
            invalid_lines: rules.as_ref().map(|r| r.invalid_lines).unwrap_or(0),
            noindex_lines: rules.as_ref().map(|r| r.noindex_lines).unwrap_or(0),
        });
        if let Some(r) = &result {
            let page = resource_page(sh, &robots_url, 0, Source::Robots, true, r);
            let mut q = sh.queue.lock().unwrap();
            if q.seen.insert(robots_url.clone()) {
                q.meta += 1;
            }
            let _ = sh.tx.send(Event::Page(Box::new(page)));
        }
    }
    sh.robots.lock().unwrap().insert(key, rules.clone());
    rules
}

fn header(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.clone())
}

fn valid_lastmod(s: &str) -> bool {
    let s = s.trim();
    chrono::DateTime::parse_from_rfc3339(s).is_ok()
        || chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
        || chrono::NaiveDate::parse_from_str(&format!("{s}-01"), "%Y-%m-%d").is_ok()
        || (s.len() == 4 && s.parse::<u32>().is_ok())
        // W3C datetime allows minute precision with a Z designator (2026-11-01T10:00Z).
        || chrono::DateTime::parse_from_str(&s.replace('Z', "+00:00"), "%Y-%m-%dT%H:%M%:z").is_ok()
}

fn fetch_sitemaps(
    sh: &Shared,
    start: &Url,
    robots: Option<&Robots>,
    site: &mut SiteInfo,
) -> Vec<String> {
    let base = start.origin().ascii_serialization();
    let declared: Vec<String> = robots.map(|r| r.sitemaps.clone()).unwrap_or_default();
    let mut todo: VecDeque<(String, bool)> = declared.iter().map(|s| (s.clone(), true)).collect();
    let default = format!("{base}/sitemap.xml");
    // Only guess /sitemap.xml when robots.txt declares nothing.
    if declared.is_empty() {
        todo.push_back((default.clone(), false));
    }
    let mut done: HashSet<String> = HashSet::new();
    let mut guessed: HashSet<String> = HashSet::from([default.clone()]);
    let mut urls: Vec<String> = Vec::new();
    let mut url_set: HashSet<String> = HashSet::new();
    while let Some((sm_url, in_robots)) = todo.pop_front() {
        if done.contains(&sm_url) || sh.stop.load(Ordering::Relaxed) {
            continue;
        }
        // A sitemap index can list hundreds of files. Once the crawl budget is covered,
        // stop downloading them; checks that need the full list are skipped.
        if done.len() >= MAX_SITEMAPS || urls.len() >= sh.cfg.max_urls {
            site.sitemaps_partial = true;
            continue;
        }
        done.insert(sm_url.clone());
        let resp = match fetch(sh, &sm_url, false, 60 * 1024 * 1024) {
            Ok(r) => r,
            Err(e) => {
                let _ = sh.tx.send(Event::Log(format!("Sitemap {sm_url}: {e}")));
                continue;
            }
        };
        // Probing /sitemap.xml is a guess; a 404 there is not a finding.
        if !in_robots && guessed.contains(&sm_url) && matches!(resp.status, 404 | 410) {
            continue;
        }
        let page = resource_page(sh, &sm_url, 0, Source::Sitemap, true, &resp);
        {
            let mut q = sh.queue.lock().unwrap();
            if q.seen.insert(sm_url.clone()) {
                q.meta += 1;
            }
        }
        let _ = sh.tx.send(Event::Page(Box::new(page)));
        // Search engines follow sitemap redirects (mozilla.org: /sitemap.xml -> /en-US/sitemap.xml).
        if (300..400).contains(&resp.status) {
            if let Some(next) = header(&resp.headers, "location")
                .and_then(|l| Url::parse(&sm_url).ok()?.join(l.trim()).ok())
            {
                if guessed.contains(&sm_url) {
                    guessed.insert(next.to_string());
                }
                todo.push_front((next.to_string(), in_robots));
                continue;
            }
        }
        let mut info = SitemapInfo {
            url: sm_url.clone(),
            status: resp.status,
            in_robots,
            size: resp.body.len(),
            ..Default::default()
        };
        if resp.status == 200 {
            let mut body = resp.body.clone();
            if body.starts_with(&[0x1f, 0x8b]) {
                let mut out = Vec::new();
                if flate2::read::GzDecoder::new(&body[..])
                    .read_to_end(&mut out)
                    .is_ok()
                {
                    body = out;
                }
            }
            let text = String::from_utf8_lossy(&body);
            let mut locs: Vec<String> = Vec::new();
            if let Ok(doc) = roxmltree::Document::parse(&text) {
                info.valid_xml = true;
                let root = doc.root_element();
                let child_text = |n: roxmltree::Node, name: &str| {
                    n.children()
                        .find(|c| c.tag_name().name() == name)
                        .and_then(|c| c.text())
                        .map(|t| t.trim().to_string())
                };
                match root.tag_name().name() {
                    // Google also accepts RSS 2.0 and Atom feeds as sitemaps.
                    "feed" => {
                        for entry in root.children().filter(|n| n.tag_name().name() == "entry") {
                            let link = entry
                                .children()
                                .filter(|c| c.tag_name().name() == "link")
                                .find(|c| c.attribute("rel").is_none_or(|r| r == "alternate"))
                                .and_then(|c| c.attribute("href"));
                            if let Some(l) = link {
                                locs.push(l.trim().to_string());
                            }
                        }
                    }
                    "rss" => {
                        for item in root.descendants().filter(|n| n.tag_name().name() == "item") {
                            if let Some(l) = child_text(item, "link") {
                                locs.push(l);
                            }
                        }
                    }
                    name => {
                        info.is_index = name == "sitemapindex";
                        for entry in root.children().filter(|n| n.is_element()) {
                            let Some(loc) = child_text(entry, "loc") else {
                                continue;
                            };
                            if let Some(lm) = child_text(entry, "lastmod") {
                                if !valid_lastmod(&lm) {
                                    info.invalid_lastmod += 1;
                                }
                            }
                            locs.push(loc);
                        }
                    }
                }
            } else if !text.trim_start().starts_with('<') {
                // Plain-text sitemap: one URL per line.
                info.valid_xml = true;
                locs = text
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| l.starts_with("http"))
                    .collect();
            }
            for loc in locs {
                info.url_count += 1;
                if info.is_index {
                    todo.push_back((loc, in_robots));
                } else if let Ok(u) = normalize_url(&loc) {
                    if u.host_str() != start.host_str() {
                        info.other_host_urls += 1;
                    }
                    let s = u.to_string();
                    if url_set.insert(s.clone()) {
                        urls.push(s);
                    }
                }
            }
        }
        site.sitemaps.push(info);
    }
    urls
}

fn check_host_variants(sh: &Shared, start: &Url, site: &mut SiteInfo) {
    let host = start.host_str().unwrap_or("").to_string();
    if start.scheme() == "https" {
        let http = format!("http://{host}/");
        if let Ok(r) = fetch(sh, &http, false, 64 * 1024) {
            site.http_redirects_to_https = Some(
                (300..400).contains(&r.status)
                    && header(&r.headers, "location").is_some_and(|l| l.starts_with("https://")),
            );
        }
    }
    if host.parse::<std::net::IpAddr>().is_ok() || host == "localhost" {
        return;
    }
    let alt = match host.strip_prefix("www.") {
        Some(bare) => bare.to_string(),
        None => format!("www.{host}"),
    };
    let alt_url = format!("{}://{alt}/", start.scheme());
    if let Ok(r) = fetch(sh, &alt_url, false, 64 * 1024) {
        site.alt_host_redirects = Some(
            (300..400).contains(&r.status)
                && header(&r.headers, "location").is_some_and(|l| l.contains(&host)),
        );
    }
}

fn base_page(sh: &Shared, url: &str, depth: usize, source: Source, internal: bool) -> Page {
    Page {
        id: sh.ids.fetch_add(1, Ordering::Relaxed),
        url: url.to_string(),
        source: Some(source),
        is_internal: internal,
        depth,
        ..Default::default()
    }
}

fn fill_response(page: &mut Page, r: &Response, url: &Url) {
    page.status = r.status;
    page.status_text = r.reason.clone();
    page.headers = r.headers.clone();
    page.http_version = r.version.clone();
    page.response_ms = r.elapsed_ms;
    page.transfer_size = r.transfer;
    page.size = r.body.len();
    page.content_encoding = r.encoding.clone();
    page.content_type = header(&r.headers, "content-type").unwrap_or_default();
    if (300..400).contains(&r.status) {
        page.redirect_to = header(&r.headers, "location")
            .and_then(|l| url.join(l.trim()).ok())
            .map(|mut u| {
                u.set_fragment(None);
                u.to_string()
            });
    }
    if let Some(len) =
        header(&r.headers, "content-length").and_then(|v| v.trim().parse::<usize>().ok())
    {
        if page.size == 0 {
            page.size = len;
            page.transfer_size = len;
        }
    }
}

fn resource_page(
    sh: &Shared,
    url: &str,
    depth: usize,
    source: Source,
    internal: bool,
    r: &Response,
) -> Page {
    let mut p = base_page(sh, url, depth, source, internal);
    if let Ok(u) = Url::parse(url) {
        fill_response(&mut p, r, &u);
    }
    p
}

fn process(sh: &Shared, job: &Job) -> (Page, Vec<Job>) {
    let internal = is_internal(sh, &job.url) || job.from_hreflang;
    let mut page = base_page(sh, &job.url, job.depth, job.source, internal);
    page.from_seed = job.from_seed.clone();
    let mut found = Vec::new();
    let Ok(url) = Url::parse(&job.url) else {
        page.error = Some("Invalid URL".into());
        return (page, found);
    };

    if !sh.replay && internal && sh.cfg.respect_robots {
        if let Some(rules) = robots_for(sh, &url) {
            if !rules.is_allowed(&path_and_query(&url), &sh.cfg.robots_agent()) {
                page.blocked_by_robots = true;
                page.status_text = "Blocked by robots.txt".into();
                return (page, found);
            }
        }
    }

    let is_resource = matches!(
        job.source,
        Source::Image | Source::Script | Source::Stylesheet
    );
    let full_fetch = internal && !is_resource;
    // A label sits inside the file, so the headers are not enough.
    let read_label = sh.cfg.ai_labels && job.source == Source::Image;
    let result = if full_fetch {
        fetch(sh, &job.url, false, HTML_LIMIT)
    } else if read_label {
        fetch_as(sh, &job.url, false, RESOURCE_LIMIT, ACCEPT_IMAGE)
    } else {
        // Status-only check. Some servers reject HEAD, so fall back to GET.
        // Some servers answer HEAD wrongly (404/405/403), so confirm any error with GET.
        let limit = if is_resource {
            RESOURCE_LIMIT
        } else {
            256 * 1024
        };
        let accept = match job.source {
            Source::Image => ACCEPT_IMAGE,
            Source::Stylesheet => "text/css,*/*;q=0.1",
            Source::Script => "*/*",
            _ => ACCEPT_HTML,
        };
        match fetch_as(sh, &job.url, true, 0, accept) {
            Ok(r)
                if (r.status >= 400 && r.status != 429)
                    || (r.status == 200
                        && is_resource
                        && header(&r.headers, "content-length").is_none()) =>
            {
                fetch_as(sh, &job.url, false, limit, accept)
            }
            Err(e) if e.class != crate::net::ErrorClass::RateLimited => {
                fetch_as(sh, &job.url, false, limit, accept)
            }
            other => other,
        }
    };
    let resp = match result {
        Ok(r) => r,
        Err(e) => {
            page.error = Some(e.msg.clone());
            page.error_class = Some(e.class);
            page.status_text = e.msg;
            return (page, found);
        }
    };
    fill_response(&mut page, &resp, &url);
    if read_label && resp.status == 200 && page.kind() == "Image" {
        page.ai_label = Some(if resp.body.len() >= RESOURCE_LIMIT {
            "Not read (over 25 MB)".into()
        } else {
            crate::ailabel::read(&resp.body)
        });
    }
    page.archive_url = header(&resp.headers, ARCHIVE_URL_HEADER);
    page.archive_timestamp = header(&resp.headers, ARCHIVE_TIMESTAMP_HEADER);
    // Only statuses a bot check answers with: a contact form with reCAPTCHA on a 404 page is
    // still a broken page.
    let bot_check = if matches!(resp.status, 403 | 429 | 503 | 999)
        || header(&resp.headers, "x-amzn-waf-action").is_some()
        || header(&resp.headers, "cf-mitigated").is_some()
        || header(&resp.headers, "x-vercel-mitigated").is_some()
    {
        let body_text = decode_body(&resp.body, &page.content_type);
        crate::ai_search::challenge(resp.status, &resp.headers, &body_text, 0)
            .or_else(|| crate::ai_search::crawler_refusal(resp.status, &resp.headers, &body_text))
    } else {
        None
    };
    if let Some(what) = bot_check {
        page.error_class = Some(crate::net::ErrorClass::BotCheck);
        page.status_text = format!("Blocked by a bot check: {what}");
    } else {
        page.error_class = if resp.status == 429 {
            Some(crate::net::ErrorClass::RateLimited)
        } else if resp.status >= 400 {
            Some(crate::net::ErrorClass::Http)
        } else {
            None
        };
    }

    let next_depth = job.depth + 1;
    if let Some(loc) = &page.redirect_to {
        let queue_redirect = if sh.list_mode {
            job.hops < MAX_REDIRECTS
        } else {
            is_internal(sh, loc) || sh.cfg.check_external
        };
        if queue_redirect {
            let mut next = Job::new(
                loc.clone(),
                job.depth,
                Source::Redirect,
                if job.origin.is_empty() {
                    job.url.clone()
                } else {
                    job.origin.clone()
                },
            );
            next.hops = job.hops + 1;
            next.from_seed = job.from_seed.clone();
            next.from_hreflang = job.from_hreflang;
            found.push(next);
        }
    }

    let is_html = page.content_type.to_ascii_lowercase().contains("html")
        || (page.content_type.is_empty() && resp.body.trim_ascii_start().starts_with(b"<"));
    if !full_fetch || resp.status != 200 && !(400..600).contains(&resp.status) || !is_html {
        return (page, found);
    }

    if let Some(store) = &sh.html_store {
        let first = if job.origin.is_empty() {
            &job.url
        } else {
            &job.origin
        };
        if let Err(e) = store.save(first, &job.url, resp.status, &page.content_type, &resp.body) {
            eprintln!("--save-html: could not save {}: {e}", job.url);
        }
    }
    let text = decode_body(&resp.body, &page.content_type);
    if let Some(re) = &sh.custom_search {
        page.custom_search_hits = re.find_iter(&text).count();
    }
    if let Some(re) = &sh.custom_extract {
        page.custom_extract = crate::htmlstore::extract(re, &text, sh.cfg.extract_max);
    }
    let probes = sh.rules.as_ref().map_or(&[][..], |a| &a.probes[..]);
    let data = parse_html_probed(&text, &url, probes);
    if !data.json_ld.is_empty() {
        page.schema = crate::schema::entities(&data.json_ld);
    }
    if let Some(fp) = &sh.fingerprints {
        page.tech = fp.detect(&page.url, &resp.headers, &text);
        page.business = crate::fingerprints::business(&text, &page.tech);
    }
    if sh.cfg.contacts {
        let links: Vec<String> = data.links.iter().map(|l| l.url.clone()).collect();
        page.contacts = crate::contacts::extract(&text, &links);
    }

    // Error pages are parsed for reporting but their links are not followed.
    if resp.status == 200 {
        let page_nofollow = {
            page.html = Some(Box::new(data));
            page.is_nofollow_page()
        };
        if sh.list_mode && job.hops < MAX_REDIRECTS {
            if let Some(target) = crate::audit::meta_refresh_parts(&page)
                .and_then(|(d, _)| d.filter(|d| (0.0..=1.0).contains(d)))
                .and_then(|_| crate::audit::meta_redirect(&page))
            {
                let mut next = Job::new(
                    target.to_string(),
                    job.depth,
                    Source::Redirect,
                    if job.origin.is_empty() {
                        job.url.clone()
                    } else {
                        job.origin.clone()
                    },
                );
                next.hops = job.hops + 1;
                next.from_seed = job.from_seed.clone();
                next.from_hreflang = job.from_hreflang;
                found.push(next);
            }
        }
        // JavaScript rendering: links that only exist after rendering are followed too.
        let js_links = match sh.renderer.get() {
            Some(pool) if !sh.stop.load(Ordering::Relaxed) => {
                throttle(sh, &job.url);
                let (r, links) = pool.render(&job.url, page.html.as_deref().unwrap(), &sh.stop);
                page.rendered = Some(Box::new(r));
                links
            }
            _ => Vec::new(),
        };
        let d = page.html.as_ref().unwrap();
        if sh.list_mode
            && sh.cfg.per_site_pages > 0
            && job.from_seed.is_none()
            && !job.from_hreflang
        {
            let seed = if job.origin.is_empty() {
                job.url.clone()
            } else {
                job.origin.clone()
            };
            for u in pick_key_pages(&d.links, &url, &sh.page_match, sh.cfg.per_site_pages) {
                let mut next = Job::new(u, 1, Source::Link, String::new());
                next.from_seed = Some(seed.clone());
                found.push(next);
            }
        }
        if sh.list_mode && sh.cfg.follow_hreflang && !job.from_hreflang {
            let mut queued_alts = HashSet::new();
            for (_, alt) in &d.hreflang {
                let Ok(norm) = normalize_url(alt) else {
                    continue;
                };
                let u = norm.to_string();
                if u == page.url || !queued_alts.insert(u.clone()) {
                    continue;
                }
                let mut next = Job::new(u, 1, Source::Hreflang, String::new());
                next.from_hreflang = true;
                found.push(next);
                if queued_alts.len() >= 30 {
                    break;
                }
            }
        }
        let follow_links = !sh.list_mode
            && next_depth <= sh.cfg.max_depth
            && (!page_nofollow || sh.cfg.follow_nofollow);
        if !job.from_hreflang && (follow_links || sh.cfg.check_external) {
            for l in d.links.iter().chain(&js_links) {
                if l.nofollow && !sh.cfg.follow_nofollow {
                    continue;
                }
                if is_internal(sh, &l.url) {
                    if follow_links && wanted(sh, &l.url) {
                        found.push(Job::new(
                            l.url.clone(),
                            next_depth,
                            Source::Link,
                            String::new(),
                        ));
                    }
                } else if sh.cfg.check_external {
                    found.push(Job::new(
                        l.url.clone(),
                        next_depth,
                        Source::Link,
                        String::new(),
                    ));
                }
            }
        }
        if !job.from_hreflang && sh.cfg.check_resources {
            let res = d
                .images
                .iter()
                .map(|i| (&i.url, Source::Image))
                .chain(d.scripts.iter().map(|s| (&s.url, Source::Script)))
                .chain(d.stylesheets.iter().map(|s| (s, Source::Stylesheet)));
            for (u, src) in res {
                if is_internal(sh, u) || sh.cfg.check_external {
                    found.push(Job::new(u.clone(), next_depth, src, String::new()));
                }
            }
        }
        if !sh.list_mode {
            let related = d
                .canonicals
                .iter()
                .map(|u| (u, Source::Canonical))
                .chain(d.hreflang.iter().map(|(_, u)| (u, Source::Hreflang)))
                .chain(
                    d.rel_next
                        .iter()
                        .chain(d.rel_prev.iter())
                        .map(|u| (u, Source::Pagination)),
                )
                .chain(d.amphtml.iter().map(|u| (u, Source::Amp)));
            for (u, src) in related {
                if is_internal(sh, u) && next_depth <= sh.cfg.max_depth && wanted(sh, u) {
                    found.push(Job::new(u.clone(), next_depth, src, String::new()));
                }
            }
        }
    } else {
        page.html = Some(Box::new(data));
    }
    (page, found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_shared(hosts: &[&str], crawl_subdomains: bool) -> Shared {
        let (tx, _rx) = channel();
        let mut set = HashSet::new();
        for h in hosts {
            set.insert(site_host(h));
        }
        let root_domain = hosts.first().map(|h| site_host(h)).unwrap_or_default();
        let stop = Arc::new(AtomicBool::new(false));
        let backend = LiveBackend::new(
            reqwest::blocking::Client::new(),
            20,
            Duration::ZERO,
            stop.clone(),
        );
        let hosts = backend.hosts.clone();
        let tls = backend.tls.clone();
        Shared {
            cfg: Config {
                crawl_subdomains,
                ..Default::default()
            },
            list_mode: false,
            replay: false,
            backend: Box::new(backend),
            queue: Mutex::new(Queue {
                jobs: VecDeque::new(),
                delayed: BinaryHeap::new(),
                seq: 0,
                in_flight: Vec::new(),
                seen: HashSet::new(),
                meta: 0,
                active: 0,
            }),
            cv: Condvar::new(),
            stop,
            pause: Arc::new(AtomicBool::new(false)),
            rate_limited: Arc::new(AtomicBool::new(false)),
            hosts,
            delay: Duration::ZERO,
            ids: AtomicUsize::new(1),
            crawled: AtomicUsize::new(0),
            robots: Mutex::new(HashMap::new()),
            robots_rows: Mutex::new(HashMap::new()),
            tls,
            dns_hosts: Mutex::new(HashMap::new()),
            internal_hosts: std::sync::RwLock::new(set),
            root_domain,
            include: None,
            exclude: None,
            custom_search: None,
            custom_extract: None,
            page_match: Vec::new(),
            html_store: None,
            ai_sample: Default::default(),
            rules: None,
            fingerprints: None,
            renderer: std::sync::OnceLock::new(),
            held: Mutex::new(Vec::new()),
            in_retry_pass: AtomicBool::new(false),
            checkpoint_lock: Mutex::new(()),
            tx,
        }
    }

    #[test]
    fn key_pages_follow_pattern_order() {
        use crate::model::Link;
        let base = Url::parse("https://example.test/").unwrap();
        let link = |anchor: &str, url: &str| Link {
            url: url.to_string(),
            anchor: anchor.to_string(),
            ..Default::default()
        };
        let links = vec![
            link("Contact", "https://example.test/contact"),
            link("Our prices", "https://example.test/prices"),
            link("Blog", "https://example.test/blog"),
            link("Book now", "https://example.test/book"),
            link("Prices", "https://example.test/prices"),
            link("Other prices", "https://other.test/prices"),
            link("Price photo", "https://example.test/photo.jpg"),
            link("Prices top", "https://example.test/prices#top"),
        ];
        let alts = compile_page_match("price|book|contact").unwrap();
        let got = pick_key_pages(&links, &base, &alts, 3);
        assert_eq!(
            got,
            vec![
                "https://example.test/prices",
                "https://example.test/book",
                "https://example.test/contact",
            ]
        );
    }

    #[test]
    fn www_and_bare_host_are_one_site() {
        assert_eq!(site_host("example.com"), site_host("www.example.com"));
        assert_eq!(site_host("www.example.com"), site_host("example.com"));
        assert_ne!(site_host("example.com"), site_host("shop.example.com"));
        assert_ne!(site_host("example.com"), site_host("example.org"));
    }

    #[test]
    fn is_internal_treats_www_and_case_as_one_site() {
        let sh = test_shared(&["www.Example.com"], false);
        assert!(is_internal(&sh, "https://www.Example.com/a"));
        assert!(is_internal(&sh, "https://example.com/b"));
        assert!(is_internal(&sh, "https://EXAMPLE.com/c"));
        assert!(!is_internal(&sh, "https://shop.example.com/d"));
        assert!(!is_internal(&sh, "https://example.org/e"));
    }

    #[test]
    fn lastmod_formats() {
        for ok in [
            "2026",
            "2026-11",
            "2026-11-01",
            "2026-11-01T10:00Z",
            "2026-11-01T10:00+05:30",
            "2026-11-01T10:00:00Z",
        ] {
            assert!(valid_lastmod(ok), "{ok}");
        }
        assert!(!valid_lastmod("23/11/2026"));
    }

    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    /// Answers /robots.txt with a 404 and never answers anything else.
    fn hanging_server() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                thread::spawn(move || {
                    let mut line = String::new();
                    let _ = BufReader::new(&s).read_line(&mut line);
                    if line.contains("/robots.txt") {
                        let _ = s.write_all(
                            b"HTTP/1.1 404 Not Found
Content-Length: 0
Connection: close

",
                        );
                    } else {
                        thread::sleep(Duration::from_secs(60));
                    }
                });
            }
        });
        port
    }

    fn time_to_finish_after_stop(list_mode: bool) -> Duration {
        let port = hanging_server();
        let seeds: Vec<String> = (0..8)
            .map(|i| format!("http://127.0.0.1:{port}/p/{i}"))
            .collect();
        let cfg = Config {
            threads: 4,
            timeout_secs: 30,
            ..Default::default()
        };
        let h = start(seeds, list_mode, cfg).unwrap();
        thread::sleep(Duration::from_millis(500));
        let t = Instant::now();
        h.stop.store(true, Ordering::Relaxed);
        loop {
            match h.rx.recv_timeout(Duration::from_secs(10)) {
                Ok(Event::Finished) => return t.elapsed(),
                Ok(_) => {}
                Err(e) => panic!("crawl did not finish after stop: {e}"),
            }
        }
    }

    #[test]
    fn stop_is_prompt_while_requests_hang() {
        // crawl mode hangs in the sitemap fetch, list mode in the page workers
        for list_mode in [false, true] {
            let took = time_to_finish_after_stop(list_mode);
            assert!(
                took < Duration::from_secs(2),
                "list_mode={list_mode}: stop took {took:?}"
            );
        }
    }
}
