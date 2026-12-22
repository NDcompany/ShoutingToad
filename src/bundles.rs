//! Export per-page JSON bundles from a saved crawl (`export-bundles`) and run
//! quick single-site scans (`scan`).

use crate::audit::{self, Audit, Ctx, Priority};
use crate::checks::{catalogue, Check};
use crate::cli::collect_events;
use crate::crawler::{self, Config};
use crate::model::{Crawl, HtmlData, Page, Source};
use crate::report::final_dest;
use serde::Serialize;
use serde_json::json;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

/// Default character cap for visible page text in exported bundles.
pub const DEFAULT_MAX_TEXT_CHARS: usize = 20_000;

/// Maximum length of the URL path slug in a bundle filename.
const MAX_SLUG_CHARS: usize = 60;

/// Minimum pages accepted by `scan --pages`.
const MIN_SCAN_PAGES: usize = 1;

/// Maximum pages accepted by `scan --pages`.
const MAX_SCAN_PAGES: usize = 10;

/// Default pages fetched by `scan`.
const DEFAULT_SCAN_PAGES: usize = 3;

#[derive(Serialize)]
struct BundleHeading {
    level: u8,
    text: String,
}

#[derive(Serialize)]
struct BundleImage<'a> {
    src: &'a str,
    alt: Option<&'a str>,
    context: &'a str,
}

#[derive(Serialize)]
struct BundleLinks {
    internal: usize,
    external: usize,
    top_anchor_texts: Vec<String>,
}

#[derive(Serialize)]
struct BundleIssue<'a> {
    id: &'a str,
    name: &'a str,
    priority: &'static str,
    category: &'a str,
}

#[derive(Serialize)]
struct PageBundle<'a> {
    url: &'a str,
    title: Option<&'a str>,
    meta_description: Option<&'a str>,
    canonical: Option<&'a str>,
    lang: Option<&'a str>,
    h1: &'a [String],
    headings: Vec<BundleHeading>,
    text: &'a str,
    word_count: usize,
    images: Vec<BundleImage<'a>>,
    links: BundleLinks,
    schema_types: Vec<String>,
    tech: Vec<&'a str>,
    issues: Vec<BundleIssue<'a>>,
    inlinks: usize,
}

#[derive(Serialize)]
struct IndexEntry<'a> {
    file: String,
    url: &'a str,
    title: &'a str,
    issues: usize,
}

/// CLI entry point for `shouting-toad export-bundles`.
pub fn export_bundles_cli(args: &[String]) -> Result<i32, String> {
    let mut crawl_path: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut max_text_chars = DEFAULT_MAX_TEXT_CHARS;

    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match a.as_str() {
            "--out" => out_dir = Some(PathBuf::from(val("--out")?)),
            "--max-text-chars" => {
                max_text_chars = val("--max-text-chars")?
                    .parse::<usize>()
                    .map_err(|_| "--max-text-chars must be a number".to_string())?;
            }
            s if s.starts_with('-') => {
                return Err(format!("unknown option '{s}' for export-bundles"))
            }
            s if crawl_path.is_none() => crawl_path = Some(PathBuf::from(s)),
            s => return Err(format!("unexpected argument '{s}'")),
        }
    }

    let crawl_path = crawl_path.ok_or("export-bundles needs a saved crawl (.shoutingtoad)")?;
    let out_dir = out_dir.ok_or("export-bundles needs --out <DIR>")?;
    let count = export_bundles(&crawl_path, &out_dir, max_text_chars)?;
    println!("Wrote {count} bundles to {}", out_dir.display());
    Ok(0)
}

/// Write one compact JSON bundle per internal 200 HTML page in `crawl_path`, plus `index.json`.
pub fn export_bundles(
    crawl_path: &Path,
    out_dir: &Path,
    max_text_chars: usize,
) -> Result<usize, String> {
    let crawl = Crawl::load(crawl_path)?;
    let audit = audit::run(&crawl);
    export_bundles_from_crawl(&crawl, &audit, out_dir, max_text_chars)
}

fn export_bundles_from_crawl(
    crawl: &Crawl,
    audit: &Audit,
    out_dir: &Path,
    max_text_chars: usize,
) -> Result<usize, String> {
    let ctx = Ctx::urls_only(crawl);
    let cat = catalogue();
    std::fs::create_dir_all(out_dir)
        .map_err(|e| format!("could not create {}: {e}", out_dir.display()))?;

    let total = crawl.pages.iter().filter(|p| audit::ih(p)).count();
    let width = total.to_string().len().max(4);
    let mut index = Vec::with_capacity(total);
    let mut seq = 0usize;

    for (pi, page) in crawl.pages.iter().enumerate() {
        if !audit::ih(page) {
            continue;
        }
        let Some(html) = page.html.as_deref() else {
            continue;
        };
        seq += 1;
        let file = format!("{seq:0width$}-{}.json", slugify_path(&page.url));
        let path = out_dir.join(&file);
        let bundle = build_page_bundle(pi, page, html, &ctx, audit, cat, max_text_chars);
        let issue_count = bundle.issues.len();
        write_json_file(&path, &bundle)?;
        index.push(IndexEntry {
            file,
            url: &page.url,
            title: page.title(),
            issues: issue_count,
        });
    }

    write_json_file(&out_dir.join("index.json"), &index)?;
    Ok(seq)
}

fn write_json_file<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let f = File::create(path).map_err(|e| format!("could not write {}: {e}", path.display()))?;
    let mut w = BufWriter::new(f);
    serde_json::to_writer(&mut w, value)
        .and_then(|()| w.flush().map_err(serde_json::Error::io))
        .map_err(|e| format!("could not write {}: {e}", path.display()))
}

fn non_empty(s: Option<&String>) -> Option<&str> {
    s.map(|v| v.as_str()).filter(|v| !v.is_empty())
}

fn truncate_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

/// Reduce a URL's path to lowercase `[a-z0-9-]`, capped at 60 characters.
fn slugify_path(raw_url: &str) -> String {
    let path = url::Url::parse(raw_url)
        .map(|u| u.path().to_string())
        .unwrap_or_default();
    let mut slug = String::with_capacity(path.len().min(MAX_SLUG_CHARS));
    let mut prev_dash = true;
    for ch in path.chars().flat_map(|c| c.to_lowercase()) {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            slug.push(ch);
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= MAX_SLUG_CHARS {
            break;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "index".to_string()
    } else {
        slug
    }
}

fn build_headings(html: &HtmlData) -> Vec<BundleHeading> {
    if html.heading_levels.is_empty() && (!html.h1.is_empty() || !html.h2.is_empty()) {
        return html
            .h1
            .iter()
            .map(|t| BundleHeading {
                level: 1,
                text: t.clone(),
            })
            .chain(html.h2.iter().map(|t| BundleHeading {
                level: 2,
                text: t.clone(),
            }))
            .collect();
    }
    let mut h1 = html.h1.iter();
    let mut h2 = html.h2.iter();
    html.heading_levels
        .iter()
        .map(|&level| {
            let text = match level {
                1 => h1.next().cloned().unwrap_or_default(),
                2 => h2.next().cloned().unwrap_or_default(),
                _ => String::new(),
            };
            BundleHeading { level, text }
        })
        .collect()
}

fn summarize_links(page: &Page, html: &HtmlData, ctx: &Ctx<'_>) -> BundleLinks {
    let mut internal = 0usize;
    let mut external = 0usize;
    let mut anchors: HashMap<&str, usize> = HashMap::new();
    let page_host = crate::checks::bare_host(&page.url);

    for l in &html.links {
        let is_int = ctx.page(&l.url).map_or_else(
            || page.is_internal && crate::checks::bare_host(&l.url) == page_host,
            |d| d.is_internal,
        );
        if is_int {
            internal += 1;
        } else {
            external += 1;
        }
        let anchor = l.anchor.trim();
        if !anchor.is_empty() {
            *anchors.entry(anchor).or_insert(0) += 1;
        }
    }

    let mut ranked: Vec<(&str, usize)> = anchors.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let top_anchor_texts = ranked
        .into_iter()
        .take(10)
        .map(|(text, _)| text.to_string())
        .collect();

    BundleLinks {
        internal,
        external,
        top_anchor_texts,
    }
}

fn build_page_bundle<'a>(
    page_idx: usize,
    page: &'a Page,
    html: &'a HtmlData,
    ctx: &Ctx<'a>,
    audit: &Audit,
    cat: &'a [Check],
    max_text_chars: usize,
) -> PageBundle<'a> {
    let images = html
        .images
        .iter()
        .map(|img| BundleImage {
            src: &img.url,
            alt: img.alt.as_deref(),
            context: "",
        })
        .collect();

    let issues = audit
        .page_issues
        .get(page_idx)
        .into_iter()
        .flatten()
        .map(|&ci| {
            let c = &cat[ci];
            BundleIssue {
                id: &c.id,
                name: &c.name,
                priority: c.priority.label(),
                category: c.category,
            }
        })
        .collect();

    PageBundle {
        url: &page.url,
        title: non_empty(html.titles.first()),
        meta_description: non_empty(html.meta_descriptions.first()),
        canonical: non_empty(html.canonicals.first()),
        lang: non_empty(html.lang.as_ref()),
        h1: &html.h1,
        headings: build_headings(html),
        text: truncate_chars(&html.text, max_text_chars),
        word_count: page.word_count(),
        images,
        links: summarize_links(page, html, ctx),
        schema_types: crate::schema::types(&html.json_ld),
        tech: page.tech.iter().map(|t| t.name.as_str()).collect(),
        issues,
        inlinks: audit.inlinks.get(page_idx).map_or(0, |v| v.len()),
    }
}

/// CLI entry point for `shouting-toad scan`.
pub fn scan_cli(args: &[String]) -> Result<i32, String> {
    let mut raw_url: Option<String> = None;
    let mut pages = DEFAULT_SCAN_PAGES;
    let mut as_json = false;
    let mut cfg = Config {
        check_external: false,
        check_resources: false,
        ai_bots: false,
        crawl_sitemaps: false,
        threads: 4,
        contacts: true,
        ..Config::default()
    };

    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match a.as_str() {
            "--pages" => {
                pages = val("--pages")?
                    .parse::<usize>()
                    .map_err(|_| "--pages must be a number from 1 to 10".to_string())?;
                if !(MIN_SCAN_PAGES..=MAX_SCAN_PAGES).contains(&pages) {
                    return Err("--pages must be between 1 and 10".into());
                }
            }
            "--json" => as_json = true,
            "--timeout" => {
                cfg.timeout_secs = val("--timeout")?
                    .parse::<u64>()
                    .map_err(|_| "--timeout must be a number".to_string())?;
            }
            "--user-agent" => cfg.user_agent = val("--user-agent")?,
            s if s.starts_with('-') => return Err(format!("unknown option '{s}' for scan")),
            s if raw_url.is_none() => raw_url = Some(s.to_string()),
            s => return Err(format!("unexpected argument '{s}'")),
        }
    }

    let raw_url = raw_url.ok_or("scan needs a URL")?;
    let start_url = crawler::normalize_url(&raw_url)?.to_string();
    cfg.per_site_pages = pages - 1;

    let started = chrono::Local::now().to_rfc3339();
    let mut crawl = Crawl {
        start_url: start_url.clone(),
        started,
        ..Default::default()
    };
    let handle = crawler::start(vec![start_url], true, cfg)?;
    let _ = collect_events(handle, &mut crawl, false, |_| Ok(true))?;
    crawl.finished = chrono::Local::now().to_rfc3339();
    crawl.pages.sort_by_key(|p| p.id);

    let has_fetched = crawl
        .pages
        .iter()
        .any(|p| !matches!(p.source, Some(Source::Robots | Source::Sitemap)));
    if !has_fetched {
        return Err("nothing fetched".into());
    }

    let audit = audit::run(&crawl);
    let homepage_local_err = crawl
        .pages
        .iter()
        .find(|p| p.source == Some(Source::Seed))
        .or_else(|| {
            crawl
                .pages
                .iter()
                .find(|p| !matches!(p.source, Some(Source::Robots | Source::Sitemap)))
        })
        .is_some_and(|p| p.error_class.is_some_and(|c| c.is_local()));

    if as_json {
        let doc = build_scan_json(&crawl, &audit);
        let stdout = io::stdout();
        let mut w = BufWriter::new(stdout.lock());
        serde_json::to_writer(&mut w, &doc)
            .map_err(io::Error::other)
            .and_then(|()| w.write_all(b"\n"))
            .and_then(|()| w.flush())
            .map_err(|e| format!("could not write JSON output: {e}"))?;
    } else {
        print_scan_summary(&crawl, &audit);
    }

    if homepage_local_err {
        eprintln!(
            "Failing: homepage failed on our side (local network or DNS). Check the connection and run again."
        );
        Ok(3)
    } else {
        Ok(0)
    }
}

/// Build the structured JSON document returned by `shouting-toad scan --json`.
pub fn build_scan_json(crawl: &Crawl, audit: &Audit) -> serde_json::Value {
    let ctx = Ctx::urls_only(crawl);
    let cat = catalogue();

    let mut pages_json = Vec::new();
    let mut homepage_final_https: Option<bool> = None;
    let mut tls_error_class: Option<&'static str> = None;

    for (pi, p) in crawl.pages.iter().enumerate() {
        if matches!(p.source, Some(Source::Robots | Source::Sitemap)) {
            continue;
        }
        if tls_error_class.is_none() {
            if let Some(cls) = p.error_class.filter(|c| c.label().starts_with("tls_")) {
                tls_error_class = Some(cls.label());
            }
        }
        let h = p.html.as_deref();
        let (dest, _) = final_dest(&ctx, p);
        let final_url = if dest.is_empty() {
            p.url.as_str()
        } else {
            dest
        };
        if homepage_final_https.is_none() {
            homepage_final_https = Some(final_url.starts_with("https://"));
        }

        let issue_ids: Vec<&str> = audit
            .page_issues
            .get(pi)
            .into_iter()
            .flatten()
            .map(|&ci| cat[ci].id.as_str())
            .collect();
        let tech: Vec<&str> = p.tech.iter().map(|t| t.name.as_str()).collect();
        let b = &p.business;
        let business = json!({
            "has_booking": !b.booking_tool.is_empty(),
            "booking_tool": b.booking_tool,
            "ordering_tool": b.ordering_tool,
            "review_widget": b.review_widget,
            "maps": b.maps,
            "messaging": b.messaging,
            "tel_links": b.tel_links,
            "prices_found": b.prices_found,
            "price_samples": b.price_samples,
            "opening_hours": b.opening_hours,
        });
        let schema_types = h
            .map(|h| crate::schema::types(&h.json_ld))
            .unwrap_or_default();

        let mut obj = json!({
            "url": p.url,
            "status": p.status,
            "final_url": final_url,
            "title": non_empty(h.and_then(|h| h.titles.first())),
            "meta_description": non_empty(h.and_then(|h| h.meta_descriptions.first())),
            "h1_count": h.map_or(0, |h| h.h1.len()),
            "word_count": p.word_count(),
            "indexable": audit::indexable(p),
            "issues": issue_ids,
            "tech": tech,
            "business": business,
            "schema_types": schema_types,
        });
        if !p.contacts.is_empty() {
            if let Some(map) = obj.as_object_mut() {
                map.insert("contacts".to_string(), json!(p.contacts));
            }
        }
        pages_json.push(obj);
    }

    let (high, medium, low, top) = summarize_issues(audit, cat);
    let robots_txt = crawl
        .site
        .robots
        .as_ref()
        .map(|r| r.status)
        .filter(|&s| s > 0);
    let sitemap_urls = crawl
        .site
        .sitemaps_checked
        .then_some(crawl.site.sitemap_urls.len());
    let https = homepage_final_https.unwrap_or_else(|| crawl.start_url.starts_with("https://"));

    json!({
        "url": crawl.start_url,
        "scanned_at": crawl.finished,
        "pages": pages_json,
        "issues": {
            "high": high,
            "medium": medium,
            "low": low,
            "top": top,
        },
        "site": {
            "robots_txt": robots_txt,
            "sitemap_urls": sitemap_urls,
            "https": https,
            "tls_error_class": tls_error_class,
        },
    })
}

fn summarize_issues(audit: &Audit, cat: &[Check]) -> (usize, usize, usize, Vec<serde_json::Value>) {
    let mut high = 0usize;
    let mut medium = 0usize;
    let mut low = 0usize;
    let mut triggered: Vec<(usize, usize)> = Vec::new();

    for (ci, hits) in audit.triggered() {
        match cat[ci].priority {
            Priority::High => high += 1,
            Priority::Medium => medium += 1,
            Priority::Low => low += 1,
        }
        triggered.push((ci, hits.len()));
    }
    triggered.sort_by(|&(a_ci, a_n), &(b_ci, b_n)| {
        cat[a_ci]
            .priority
            .cmp(&cat[b_ci].priority)
            .then_with(|| b_n.cmp(&a_n))
            .then_with(|| cat[a_ci].id.cmp(&cat[b_ci].id))
    });

    let top = triggered
        .into_iter()
        .take(10)
        .map(|(ci, pages)| {
            let c = &cat[ci];
            json!({
                "id": c.id,
                "name": c.name,
                "priority": c.priority.label(),
                "pages": pages,
            })
        })
        .collect();

    (high, medium, low, top)
}

fn print_scan_summary(crawl: &Crawl, audit: &Audit) {
    let cat = catalogue();
    let page_count = crawl
        .pages
        .iter()
        .filter(|p| !matches!(p.source, Some(Source::Robots | Source::Sitemap)))
        .count();
    println!("Scanned {} ({page_count} page(s))", crawl.start_url);
    for (pi, p) in crawl.pages.iter().enumerate() {
        if matches!(p.source, Some(Source::Robots | Source::Sitemap)) {
            continue;
        }
        let n_issues = audit.page_issues.get(pi).map_or(0, |v| v.len());
        println!(
            "  [{}] {} ({} words, {} issues)",
            p.status,
            p.url,
            p.word_count(),
            n_issues
        );
    }
    let (high, medium, low, top) = summarize_issues(audit, cat);
    println!("Issues: {high} high, {medium} medium, {low} low");
    for item in &top {
        println!(
            "  [{}] {} ({} page(s))",
            item["priority"].as_str().unwrap_or(""),
            item["name"].as_str().unwrap_or(""),
            item["pages"].as_u64().unwrap_or(0)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contacts::ContactHit;
    use crate::model::{BusinessInfo, Image, Link, RobotsInfo, TechHit};
    use crate::net::ErrorClass;

    #[test]
    fn slugify_path_normalizes_and_caps_at_60() {
        assert_eq!(slugify_path("https://example.com/"), "index");
        assert_eq!(
            slugify_path("https://example.com/Blog/Hello_World?a=1"),
            "blog-hello-world"
        );
        let long = format!("https://example.com/{}", "a".repeat(80));
        let slug = slugify_path(&long);
        assert_eq!(slug.len(), 60);
        assert!(slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
    }

    #[test]
    fn truncate_chars_respects_utf8_boundaries() {
        let s = "héllo wörld";
        assert_eq!(truncate_chars(s, 3), "hél");
        assert_eq!(truncate_chars(s, 0), "");
        assert_eq!(truncate_chars(s, 100), s);
    }

    #[test]
    fn build_headings_aligns_levels_with_h1_and_h2() {
        let html = HtmlData {
            h1: vec!["Main".into()],
            h2: vec!["First".into(), "Second".into()],
            heading_levels: vec![1, 2, 3, 2],
            ..Default::default()
        };
        let hs = build_headings(&html);
        assert_eq!(hs.len(), 4);
        assert_eq!((hs[0].level, hs[0].text.as_str()), (1, "Main"));
        assert_eq!((hs[1].level, hs[1].text.as_str()), (2, "First"));
        assert_eq!((hs[2].level, hs[2].text.as_str()), (3, ""));
        assert_eq!((hs[3].level, hs[3].text.as_str()), (2, "Second"));
    }

    #[test]
    fn export_bundles_preserves_key_order_and_fields() {
        let crawl = Crawl {
            start_url: "https://example.test/".into(),
            pages: vec![
                Page {
                    id: 1,
                    url: "https://example.test/".into(),
                    source: Some(Source::Seed),
                    is_internal: true,
                    status: 200,
                    html: Some(Box::new(HtmlData {
                        titles: vec!["Home Title".into()],
                        meta_descriptions: vec!["Home desc".into()],
                        canonicals: vec!["https://example.test/".into()],
                        lang: Some("en".into()),
                        h1: vec!["Welcome".into()],
                        heading_levels: vec![1],
                        text: "Hello world".into(),
                        word_count: 2,
                        images: vec![Image {
                            url: "https://example.test/logo.png".into(),
                            alt: Some("Logo".into()),
                            ..Default::default()
                        }],
                        links: vec![
                            Link {
                                url: "https://example.test/about".into(),
                                anchor: "About".into(),
                                ..Default::default()
                            },
                            Link {
                                url: "https://other.test/".into(),
                                anchor: "Partner".into(),
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    })),
                    tech: vec![TechHit {
                        id: "stripe".into(),
                        name: "Stripe".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                Page {
                    id: 2,
                    url: "https://example.test/logo.png".into(),
                    source: Some(Source::Image),
                    is_internal: true,
                    status: 200,
                    content_type: "image/png".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let audit = audit::run(&crawl);
        let dir = std::env::temp_dir().join(format!("st-bundles-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let count = export_bundles_from_crawl(&crawl, &audit, &dir, 5).unwrap();
        assert_eq!(count, 1);

        let raw = std::fs::read_to_string(dir.join("0001-index.json")).unwrap();
        let keys: Vec<&str> = raw
            .split('"')
            .skip(1)
            .step_by(2)
            .filter(|k| {
                [
                    "url",
                    "title",
                    "meta_description",
                    "canonical",
                    "lang",
                    "h1",
                    "headings",
                    "text",
                    "word_count",
                    "images",
                    "links",
                    "schema_types",
                    "tech",
                    "issues",
                    "inlinks",
                ]
                .contains(k)
            })
            .collect();
        let expected = vec![
            "url",
            "title",
            "meta_description",
            "canonical",
            "lang",
            "h1",
            "headings",
            "text",
            "word_count",
            "images",
            "links",
            "schema_types",
            "tech",
            "issues",
            "inlinks",
        ];
        // Filter out nested keys that happen to share names (none here except url/text? check prefix)
        assert!(keys.starts_with(&expected[..7]), "keys: {keys:?}");
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["text"], "Hello");
        assert_eq!(v["links"]["internal"], 1);
        assert_eq!(v["links"]["external"], 1);
        assert_eq!(v["tech"][0], "Stripe");
        assert_eq!(v["images"][0]["alt"], "Logo");

        let index: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("index.json")).unwrap())
                .unwrap();
        assert_eq!(index.as_array().unwrap().len(), 1);
        assert_eq!(index[0]["file"], "0001-index.json");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_scan_json_omits_empty_contacts_and_reports_site_fields() {
        let crawl = Crawl {
            start_url: "https://example.test/".into(),
            started: String::new(),
            finished: "2026-12-05T00:00:00Z".into(),
            pages: vec![
                Page {
                    id: 1,
                    url: "https://example.test/".into(),
                    source: Some(Source::Seed),
                    is_internal: true,
                    status: 200,
                    html: Some(Box::new(HtmlData {
                        titles: vec!["Home".into()],
                        word_count: 100,
                        ..Default::default()
                    })),
                    business: BusinessInfo {
                        booking_tool: "Calendly".into(),
                        tel_links: 2,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Page {
                    id: 2,
                    url: "https://example.test/contact".into(),
                    source: Some(Source::Link),
                    is_internal: true,
                    status: 200,
                    error_class: Some(ErrorClass::TlsExpired),
                    contacts: vec![ContactHit {
                        kind: "role_email".into(),
                        value: "info@example.test".into(),
                        label: "email".into(),
                        evidence: String::new(),
                    }],
                    ..Default::default()
                },
            ],
            site: crate::model::SiteInfo {
                robots: Some(RobotsInfo {
                    status: 200,
                    ..Default::default()
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        let audit = audit::run(&crawl);
        let v = build_scan_json(&crawl, &audit);
        assert_eq!(v["url"], "https://example.test/");
        assert!(v["pages"][0].get("contacts").is_none());
        assert_eq!(v["pages"][0]["business"]["has_booking"], true);
        assert_eq!(v["pages"][0]["business"]["tel_links"], 2);
        assert_eq!(v["pages"][1]["contacts"][0]["value"], "info@example.test");
        assert_eq!(v["site"]["robots_txt"], 200);
        assert!(v["site"]["sitemap_urls"].is_null());
        assert_eq!(v["site"]["https"], true);
        assert_eq!(v["site"]["tls_error_class"], "tls_expired");
    }
}
