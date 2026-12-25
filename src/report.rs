//! CSV exports, the HTML audit report and the CI workflow template.

use crate::ai::{LinkOpportunity, Suggestion};
use crate::audit::{ih, indexability_label, pixel_width, Audit, Kind, Priority};
use crate::checks::{catalogue, categories};
use crate::model::Crawl;
use std::collections::HashSet;
use std::fmt::{Display, Write};
use std::io;

pub const REPO: &str = "https://github.com/NDcompany/ShoutingToad";

fn csv(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn row(cells: &[String]) -> String {
    let mut line = cells.iter().map(|c| csv(c)).collect::<Vec<_>>().join(",");
    line.push('\n');
    line
}

/// One CSV line from borrowed cells.
pub fn csv_row(cells: &[&str]) -> String {
    let mut line = cells.iter().map(|c| csv(c)).collect::<Vec<_>>().join(",");
    line.push('\n');
    line
}

macro_rules! cells {
    ($($x:expr),* $(,)?) => { [$($x.to_string()),*] };
}

/// Streaming CSV writer for the big per-URL and per-link exports: same escaping as [`row`],
/// without a `Vec<String>` per row or the whole file in memory.
struct Csv<W: io::Write> {
    w: W,
    buf: String,
}

impl<W: io::Write> Csv<W> {
    fn new(w: W, header: &[&str]) -> io::Result<Self> {
        let mut c = Csv {
            w,
            buf: String::new(),
        };
        c.w.write_all(row(&header.iter().map(|h| h.to_string()).collect::<Vec<_>>()).as_bytes())?;
        Ok(c)
    }

    fn row(&mut self, cells: &[&dyn Display]) -> io::Result<()> {
        for (i, c) in cells.iter().enumerate() {
            if i > 0 {
                self.w.write_all(b",")?;
            }
            self.buf.clear();
            let _ = write!(self.buf, "{c}");
            if self.buf.contains([',', '"', '\n', '\r']) {
                self.w.write_all(csv(&self.buf).as_bytes())?;
            } else {
                self.w.write_all(self.buf.as_bytes())?;
            }
        }
        self.w.write_all(b"\n")
    }

    fn finish(mut self) -> io::Result<W> {
        self.w.flush()?;
        Ok(self.w)
    }
}

/// Run a streaming export into memory (for the GUI's save dialogs).
fn to_string(f: impl FnOnce(&mut Vec<u8>) -> io::Result<()>) -> String {
    let mut out = Vec::new();
    let _ = f(&mut out);
    String::from_utf8(out).unwrap_or_default()
}

fn last_redirect_target<'a>(ctx: &crate::audit::Ctx<'a>, start: &'a crate::model::Page) -> &'a str {
    let mut cur = start;
    while let Some(next) = cur.redirect_to.as_deref() {
        match ctx.page(next) {
            Some(n) if n.is_redirect() => cur = n,
            _ => return next,
        }
    }
    &cur.url
}

pub(crate) fn final_dest<'a>(
    ctx: &crate::audit::Ctx<'a>,
    p: &'a crate::model::Page,
) -> (&'a str, String) {
    let status_or_empty = |page: &crate::model::Page| {
        if page.status == 0 || page.blocked_by_robots {
            String::new()
        } else {
            page.status.to_string()
        }
    };
    if !p.is_redirect() {
        return (&p.url, status_or_empty(p));
    }
    match ctx.follow(&p.url) {
        (_, _, true) => ("", String::new()),
        (Some(f), _, false) => (&f.url, status_or_empty(f)),
        (None, _, false) => (last_redirect_target(ctx, p), String::new()),
    }
}

pub fn internal_csv(crawl: &Crawl, audit: &Audit) -> String {
    to_string(|w| internal_csv_to(w, crawl, audit).map(drop))
}

pub fn internal_csv_to<W: io::Write>(w: W, crawl: &Crawl, audit: &Audit) -> io::Result<W> {
    let ctx = crate::audit::Ctx::urls_only(crawl);
    let mut out = Csv::new(
        w,
        &[
            "Address",
            "Type",
            "Status Code",
            "Status",
            "Indexability",
            "Title 1",
            "Title 1 Length",
            "Title 1 Pixel Width",
            "Meta Description 1",
            "Meta Description 1 Length",
            "H1-1",
            "H1 Count",
            "H2-1",
            "Canonical",
            "Meta Robots",
            "X-Robots-Tag",
            "Word Count",
            "Flesch Reading Ease",
            "Size (Bytes)",
            "Transferred (Bytes)",
            "Response Time (ms)",
            "Crawl Depth",
            "Inlinks",
            "Outlinks",
            "Images",
            "HTTP Version",
            "Content Encoding",
            "Redirect URL",
            "Issues",
            "Custom Search Hits",
            "Custom Extraction",
            "Rendered Word Count",
            "JS-only Links",
            "JS Errors",
        ]
        .iter()
        .chain(&crate::cwv::CSV_HEADERS)
        .chain(&[
            "Error Class",
            "Final URL",
            "Final Status",
            "Meta Refresh URL",
            "Meta Refresh Delay",
            "From Seed",
            "Tech",
            "Has Booking",
            "Booking Tool",
            "Ordering Tool",
            "Review Widget",
            "Maps",
            "Messaging",
            "Tel Links",
            "Prices Found",
            "Price Samples",
            "Opening Hours",
            "Schema Types",
            "Archive Timestamp",
            "Role Emails",
            "Social Profiles",
            "Source",
        ])
        .copied()
        .collect::<Vec<_>>(),
    )?;
    for (i, p) in crawl.pages.iter().enumerate() {
        let h = p.html.as_deref();
        let r = p.rendered.as_deref();
        let rendered = [
            r.map(|r| r.word_count.to_string()).unwrap_or_default(),
            r.map(|r| r.new_links_total.to_string()).unwrap_or_default(),
            r.map(|r| r.js_errors.len().to_string()).unwrap_or_default(),
        ];
        let v = crate::cwv::csv_cells(p);
        let (final_url, final_status) = final_dest(&ctx, p);
        let (mr_delay, mr_url) = crate::audit::meta_refresh_parts(p).unwrap_or((None, None));
        let mr_url = mr_url.map(|u| u.to_string()).unwrap_or_default();
        let mr_delay = mr_delay.map(|d| d.to_string()).unwrap_or_default();
        let tech = p
            .tech
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        let b = &p.business;
        let has_booking = !b.booking_tool.is_empty();
        let tel_links = if b.tel_links > 0 {
            b.tel_links.to_string()
        } else {
            String::new()
        };
        let prices_found = if b.prices_found > 0 {
            b.prices_found.to_string()
        } else {
            String::new()
        };
        let price_samples = b.price_samples.join("; ");
        let schema_types = h
            .map(|h| crate::schema::types(&h.json_ld).join("; "))
            .unwrap_or_default();
        let role_emails = p
            .contacts
            .iter()
            .filter(|c| c.kind == "role_email")
            .map(|c| c.value.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        let social_profiles = p
            .contacts
            .iter()
            .filter(|c| c.kind == "social")
            .map(|c| c.value.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        out.row(&[
            &p.url,
            &p.kind(),
            &p.status,
            &p.status_text,
            &indexability_label(p),
            &p.title(),
            &p.title().chars().count(),
            &pixel_width(p.title(), 20.0),
            &p.description(),
            &p.description().chars().count(),
            &p.h1(),
            &h.map(|h| h.h1.len()).unwrap_or(0),
            &h.and_then(|h| h.h2.first())
                .map(|s| s.as_str())
                .unwrap_or(""),
            &p.canonical(),
            &h.map(|h| h.meta_robots.join("; ")).unwrap_or_default(),
            &p.headers_all("x-robots-tag").collect::<Vec<_>>().join("; "),
            &p.word_count(),
            &h.map(|h| format!("{:.1}", h.flesch)).unwrap_or_default(),
            &p.size,
            &p.transfer_size,
            &p.response_ms,
            &p.depth,
            &audit.inlinks.get(i).map(|v| v.len()).unwrap_or(0),
            &h.map(|h| h.links.len()).unwrap_or(0),
            &h.map(|h| h.images.len()).unwrap_or(0),
            &p.http_version,
            &p.content_encoding,
            &p.redirect_to.as_deref().unwrap_or(""),
            &audit.page_issues.get(i).map(|v| v.len()).unwrap_or(0),
            &p.custom_search_hits,
            &p.custom_extract.join(" | "),
            &rendered[0],
            &rendered[1],
            &rendered[2],
            &v[0],
            &v[1],
            &v[2],
            &v[3],
            &v[4],
            &v[5],
            &v[6],
            &v[7],
            &v[8],
            &v[9],
            &p.error_class.map(|c| c.label()).unwrap_or(""),
            &final_url,
            &final_status,
            &mr_url,
            &mr_delay,
            &p.from_seed.as_deref().unwrap_or(""),
            &tech,
            &has_booking,
            &b.booking_tool,
            &b.ordering_tool,
            &b.review_widget,
            &b.maps,
            &b.messaging,
            &tel_links,
            &prices_found,
            &price_samples,
            &b.opening_hours,
            &schema_types,
            &p.archive_timestamp.as_deref().unwrap_or(""),
            &role_emails,
            &social_profiles,
            &p.header(crate::backend::SOURCE_HEADER).unwrap_or(""),
        ])?;
    }
    out.finish()
}

pub fn issues_csv(crawl: &Crawl, audit: &Audit) -> String {
    let cat = catalogue();
    let mut out = row(&cells![
        "Issue ID",
        "Category",
        "Issue",
        "Type",
        "Priority",
        "URLs",
        "% of Internal HTML",
        "Description",
        "How To Fix"
    ]);
    let mut list: Vec<(usize, &Vec<usize>)> = audit.triggered().collect();
    list.sort_by_key(|(i, h)| (cat[*i].kind, cat[*i].priority, std::cmp::Reverse(h.len())));
    for (i, hits) in list {
        let c = &cat[i];
        out.push_str(&row(&cells![
            c.id,
            c.category,
            c.name,
            c.kind.label(),
            c.priority.label(),
            hits.len(),
            format!("{:.1}", hit_share(crawl, hits)),
            c.description,
            c.fix
        ]));
    }
    out
}

pub fn issue_urls_csv(crawl: &Crawl, audit: &Audit) -> String {
    to_string(|w| issue_urls_csv_to(w, crawl, audit).map(drop))
}

pub fn issue_urls_csv_to<W: io::Write>(w: W, crawl: &Crawl, audit: &Audit) -> io::Result<W> {
    let cat = catalogue();
    let mut out = Csv::new(
        w,
        &[
            "Issue ID", "Category", "Issue", "Type", "Priority", "Address",
        ],
    )?;
    for (i, hits) in audit.triggered() {
        let c = &cat[i];
        for &pi in hits {
            out.row(&[
                &c.id,
                &c.category,
                &c.name,
                &c.kind.label(),
                &c.priority.label(),
                &crawl.pages[pi].url,
            ])?;
        }
    }
    out.finish()
}

pub fn checks_csv() -> String {
    let mut out = row(&cells![
        "Issue ID",
        "Category",
        "Issue",
        "Type",
        "Priority",
        "Description",
        "How To Fix"
    ]);
    for c in catalogue() {
        out.push_str(&row(&cells![
            c.id,
            c.category,
            c.name,
            c.kind.label(),
            c.priority.label(),
            c.description,
            c.fix
        ]));
    }
    out
}

pub fn inlinks_csv(crawl: &Crawl, audit: &Audit) -> String {
    to_string(|w| inlinks_csv_to(w, crawl, audit).map(drop))
}

pub fn inlinks_csv_to<W: io::Write>(w: W, crawl: &Crawl, audit: &Audit) -> io::Result<W> {
    let mut out = Csv::new(
        w,
        &[
            "Destination",
            "Destination Status",
            "Source",
            "Anchor Text",
            "Follow",
            "Rel",
        ],
    )?;
    for (ti, ins) in audit.inlinks.iter().enumerate() {
        let Some(t) = crawl.pages.get(ti) else { break };
        for &(si, li) in ins {
            let Some(src) = crawl.pages.get(si) else {
                continue;
            };
            let Some(l) = src.html.as_ref().and_then(|h| h.links.get(li)) else {
                continue;
            };
            out.row(&[
                &t.url,
                &t.status,
                &src.url,
                &l.anchor,
                &if l.nofollow { "Nofollow" } else { "Follow" },
                &rel(l),
            ])?;
        }
    }
    out.finish()
}

fn rel(l: &crate::model::Link) -> String {
    let mut r = Vec::new();
    if l.nofollow {
        r.push("nofollow");
    }
    if l.sponsored {
        r.push("sponsored");
    }
    if l.ugc {
        r.push("ugc");
    }
    if l.noopener {
        r.push("noopener");
    }
    r.join(" ")
}

pub fn outlinks_csv(crawl: &Crawl) -> String {
    to_string(|w| outlinks_csv_to(w, crawl).map(drop))
}

pub fn outlinks_csv_to<W: io::Write>(w: W, crawl: &Crawl) -> io::Result<W> {
    let ctx = crate::audit::Ctx::urls_only(crawl);
    let mut out = Csv::new(
        w,
        &[
            "Source",
            "Destination",
            "Destination Status",
            "Anchor Text",
            "Type",
            "Follow",
            "Rel",
        ],
    )?;
    for p in &crawl.pages {
        let Some(h) = &p.html else { continue };
        for l in &h.links {
            let dest = ctx.page(&l.url);
            let status = dest.map(|d| d.status.to_string()).unwrap_or_default();
            // A link to a URL the crawl did not fetch (depth, limits, exclusions) is still
            // internal when it is on the source page's site.
            let internal = dest.map_or_else(
                || {
                    p.is_internal
                        && crate::checks::bare_host(&l.url) == crate::checks::bare_host(&p.url)
                },
                |d| d.is_internal,
            );
            out.row(&[
                &p.url,
                &l.url,
                &status,
                &l.anchor,
                &if internal { "Internal" } else { "External" },
                &if l.nofollow { "Nofollow" } else { "Follow" },
                &rel(l),
            ])?;
        }
    }
    out.finish()
}

pub fn images_csv(crawl: &Crawl) -> String {
    to_string(|w| images_csv_to(w, crawl).map(drop))
}

pub fn images_csv_to<W: io::Write>(w: W, crawl: &Crawl) -> io::Result<W> {
    let ctx = crate::audit::Ctx::urls_only(crawl);
    let mut out = Csv::new(
        w,
        &[
            "Page",
            "Image",
            "Alt Text",
            "Alt Attribute",
            "Width & Height Set",
            "Lazy",
            "Image Status",
            "Image Size (Bytes)",
            "Content Type",
            "AI Label",
        ],
    )?;
    for p in &crawl.pages {
        let Some(h) = &p.html else { continue };
        for img in &h.images {
            let t = ctx.page(&img.url);
            out.row(&[
                &p.url,
                &img.url,
                &img.alt.as_deref().unwrap_or(""),
                &if img.alt.is_some() {
                    "Present"
                } else {
                    "Missing"
                },
                &(img.has_width && img.has_height),
                &img.lazy,
                &t.map(|t| t.status.to_string()).unwrap_or_default(),
                &t.map(|t| t.size.to_string()).unwrap_or_default(),
                &t.map(|t| t.content_type.as_str()).unwrap_or_default(),
                &t.and_then(|t| t.ai_label.as_deref()).unwrap_or_default(),
            ])?;
        }
    }
    out.finish()
}

pub fn redirects_csv(crawl: &Crawl) -> String {
    to_string(|w| redirects_csv_to(w, crawl).map(drop))
}

pub fn redirects_csv_to<W: io::Write>(w: W, crawl: &Crawl) -> io::Result<W> {
    let ctx = crate::audit::Ctx::urls_only(crawl);
    let mut out = Csv::new(
        w,
        &[
            "Address",
            "Status",
            "Redirect To",
            "Hops",
            "Final Address",
            "Final Status",
            "Loop",
        ],
    )?;
    for p in crawl.pages.iter().filter(|p| p.is_redirect()) {
        let (fin, hops, looped) = ctx.follow(&p.url);
        let final_status = match fin {
            Some(f) if !looped && f.status != 0 && !f.blocked_by_robots => f.status.to_string(),
            _ => String::new(),
        };
        out.row(&[
            &p.url,
            &p.status,
            &p.redirect_to.as_deref().unwrap_or(""),
            &hops,
            &fin.map(|f| f.url.as_str()).unwrap_or(""),
            &final_status,
            &looped,
        ])?;
    }
    out.finish()
}

pub fn robots_csv_to<W: io::Write>(w: W, crawl: &Crawl) -> io::Result<W> {
    let mut out = Csv::new(
        w,
        &[
            "host",
            "robots_url",
            "status",
            "error_class",
            "bytes",
            "redirected",
            "group_matched",
            "allow_rules",
            "disallow_rules",
            "crawl_delay",
            "sitemaps",
            "ai_bots_blocked",
        ],
    )?;
    for r in &crawl.site.robots_files {
        let error_class = r.error_class.map(|c| c.label()).unwrap_or("");
        let crawl_delay = r.crawl_delay.map(|d| d.to_string()).unwrap_or_default();
        let sitemaps = r.sitemaps.join(";");
        let ai_bots_blocked = r.ai_bots_blocked.join(";");
        out.row(&[
            &r.host,
            &r.url,
            &r.status,
            &error_class,
            &r.bytes,
            &r.redirected,
            &r.group,
            &r.allow_rules,
            &r.disallow_rules,
            &crawl_delay,
            &sitemaps,
            &ai_bots_blocked,
        ])?;
    }
    out.finish()
}

pub fn hosts_csv_to<W: io::Write>(w: W, crawl: &Crawl) -> io::Result<W> {
    use crate::model::Source;
    use crate::net::ErrorClass;
    use std::collections::HashMap;

    struct HostAgg<'a> {
        host: String,
        pages_tried: usize,
        pages_ok: usize,
        error_counts: Vec<(ErrorClass, usize)>,
        first_error: Option<(&'a str, &'a str)>,
        rate_limited: usize,
        bot_checked: usize,
        tls_error_class: Option<ErrorClass>,
    }

    let mut pages: Vec<&crate::model::Page> = crawl
        .pages
        .iter()
        .filter(|p| !matches!(p.source, Some(Source::Robots | Source::Sitemap)))
        .collect();
    pages.sort_by_key(|p| p.id);

    let mut by_host: HashMap<String, usize> = HashMap::new();
    let mut rows: Vec<HostAgg<'_>> = Vec::new();

    for p in pages {
        let host = crate::hosts::host_key(&p.url);
        if host.is_empty() {
            continue;
        }
        let idx = *by_host.entry(host.clone()).or_insert_with(|| {
            let idx = rows.len();
            rows.push(HostAgg {
                host,
                pages_tried: 0,
                pages_ok: 0,
                error_counts: Vec::new(),
                first_error: None,
                rate_limited: 0,
                bot_checked: 0,
                tls_error_class: None,
            });
            idx
        });
        let agg = &mut rows[idx];
        agg.pages_tried += 1;
        if (200..=399).contains(&p.status) {
            agg.pages_ok += 1;
        }
        if let Some(cls) = p.error_class {
            if let Some((_, cnt)) = agg.error_counts.iter_mut().find(|(c, _)| *c == cls) {
                *cnt += 1;
            } else {
                agg.error_counts.push((cls, 1));
            }
            if agg.first_error.is_none() {
                agg.first_error = Some((&p.status_text, &p.url));
            }
            match cls {
                ErrorClass::RateLimited => agg.rate_limited += 1,
                ErrorClass::BotCheck => agg.bot_checked += 1,
                _ => {}
            }
            if agg.tls_error_class.is_none() && cls.label().starts_with("tls_") {
                agg.tls_error_class = Some(cls);
            }
        }
    }

    let tls_by_host: HashMap<&str, &crate::tls::TlsCert> = crawl
        .site
        .tls
        .iter()
        .map(|t| (t.host.as_str(), t))
        .collect();
    let dns_by_host: HashMap<&str, &crate::dnsinfo::DnsInfo> = crawl
        .dns_info
        .iter()
        .map(|d| (d.host.as_str(), d))
        .collect();

    let mut out = Csv::new(
        w,
        &[
            "host",
            "pages_tried",
            "pages_ok",
            "top_error_class",
            "first_error",
            "first_error_url",
            "rate_limited",
            "bot_checked",
            "tls_issuer",
            "tls_valid_from",
            "tls_valid_to",
            "tls_names",
            "tls_error_class",
            "a",
            "aaaa",
            "cname_chain",
            "ns",
            "mx",
            "hosting_guess",
            "dns_error",
        ],
    )?;

    for agg in rows {
        let mut top_error_class = None;
        let mut top_count = 0usize;
        for &(cls, cnt) in &agg.error_counts {
            if cnt > top_count {
                top_count = cnt;
                top_error_class = Some(cls);
            }
        }
        let top_error_class = top_error_class.map(|c| c.label()).unwrap_or("");
        let (first_error, first_error_url) = agg.first_error.unwrap_or(("", ""));
        let cert = tls_by_host.get(agg.host.as_str()).copied();
        let tls_issuer = cert.map(|c| c.issuer.as_str()).unwrap_or("");
        let tls_valid_from = cert.map(|c| c.valid_from.as_str()).unwrap_or("");
        let tls_valid_to = cert.map(|c| c.valid_to.as_str()).unwrap_or("");
        let tls_names = cert.map(|c| c.names.join(";")).unwrap_or_default();
        let tls_error_class = agg.tls_error_class.map(|c| c.label()).unwrap_or("");
        let dns = dns_by_host.get(agg.host.as_str()).copied();
        let a = dns.map(|d| d.a.join(";")).unwrap_or_default();
        let aaaa = dns.map(|d| d.aaaa.join(";")).unwrap_or_default();
        let cname_chain = dns.map(|d| d.cname_chain.join(";")).unwrap_or_default();
        let ns = dns.map(|d| d.ns.join(";")).unwrap_or_default();
        let mx = dns.map(|d| d.mx.join(";")).unwrap_or_default();
        let hosting_guess = dns.map(|d| d.hosting_guess.as_str()).unwrap_or("");
        let dns_error = dns.map(|d| d.error.as_str()).unwrap_or("");

        out.row(&[
            &agg.host,
            &agg.pages_tried,
            &agg.pages_ok,
            &top_error_class,
            &first_error,
            &first_error_url,
            &agg.rate_limited,
            &agg.bot_checked,
            &tls_issuer,
            &tls_valid_from,
            &tls_valid_to,
            &tls_names,
            &tls_error_class,
            &a,
            &aaaa,
            &cname_chain,
            &ns,
            &mx,
            &hosting_guess,
            &dns_error,
        ])?;
    }
    out.finish()
}

pub fn tech_csv_to<W: io::Write>(w: W, crawl: &Crawl) -> io::Result<W> {
    let mut out = Csv::new(
        w,
        &[
            "url", "group", "id", "name", "category", "version", "evidence",
        ],
    )?;
    for p in &crawl.pages {
        for t in &p.tech {
            out.row(&[
                &p.url,
                &t.group,
                &t.id,
                &t.name,
                &t.category,
                &t.version,
                &t.evidence,
            ])?;
        }
    }
    out.finish()
}

/// Write published contact, social profile, and company ID rows as CSV.
pub fn contacts_csv_to<W: io::Write>(w: W, crawl: &Crawl) -> io::Result<W> {
    let mut out = Csv::new(w, &["url", "kind", "value", "label", "evidence"])?;
    for p in &crawl.pages {
        for c in &p.contacts {
            out.row(&[&p.url, &c.kind, &c.value, &c.label, &c.evidence])?;
        }
    }
    out.finish()
}

/// What a check on the rendered page found: one row per element or error behind it.
pub fn render_details_csv_to<W: io::Write>(w: W, crawl: &Crawl, audit: &Audit) -> io::Result<W> {
    let mut out = Csv::new(w, &["Issue ID", "Address", "Detail"])?;
    let cat = catalogue();
    for (i, hits) in audit.triggered() {
        let id = cat[i].id.as_str();
        for &pi in hits {
            let p = &crawl.pages[pi];
            let Some(r) = p.rendered.as_deref() else {
                continue;
            };
            let phone = r.phone.as_ref();
            let load = r.load.as_ref();
            let details: Vec<String> = match id {
                "render.js_errors" => r.js_errors.clone(),
                "a11y.low_contrast" => r.contrast.iter().map(|c| c.to_string()).collect(),
                "a11y.focus_not_visible" => r.focus_not_visible.clone(),
                "a11y.click_not_keyboard" => r.click_no_keyboard.clone(),
                "mobile.scrolls_sideways" => phone.map(|m| m.overflow.clone()).unwrap_or_default(),
                "mobile.small_tap_targets" => phone
                    .map(|m| m.small_target_samples.clone())
                    .unwrap_or_default(),
                "mobile.small_text" => phone
                    .map(|m| vec![format!("{}% of the text is under 12 px", m.small_text_pct)])
                    .unwrap_or_default(),
                "a11y.axe" => r.axe.iter().flatten().map(|a| a.to_string()).collect(),
                "performance.layout_shift" => load
                    .map(|l| {
                        let mut v = vec![format!("CLS {:.3}", l.cls)];
                        v.extend(l.shifts.iter().cloned());
                        v
                    })
                    .unwrap_or_default(),
                "performance.lcp_lazy" | "performance.lcp_background" => load
                    .map(|l| vec![format!("{} {}", l.lcp, l.lcp_url)])
                    .unwrap_or_default(),
                _ => continue,
            };
            for d in &details {
                out.row(&[&id, &p.url, d])?;
            }
        }
    }
    out.finish()
}

pub fn schema_csv_to<W: io::Write>(w: W, crawl: &Crawl) -> io::Result<W> {
    let mut out = Csv::new(
        w,
        &[
            "url",
            "block",
            "type",
            "name",
            "telephone",
            "street",
            "locality",
            "region",
            "postal_code",
            "country",
            "opening_hours",
            "price_range",
            "same_as",
        ],
    )?;
    for p in &crawl.pages {
        for e in &p.schema {
            out.row(&[
                &p.url,
                &e.block,
                &e.types,
                &e.name,
                &e.telephone,
                &e.street,
                &e.locality,
                &e.region,
                &e.postal_code,
                &e.country,
                &e.opening_hours,
                &e.price_range,
                &e.same_as,
            ])?;
        }
    }
    out.finish()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HreflangRow {
    pub url: String,
    pub hreflang: String,
    pub alternate_url: String,
    pub alt_status: String,
    pub alt_indexable: String,
    pub alt_self_canonical: String,
    pub return_link: String,
    pub code_valid: bool,
}

fn norm_url(raw: &str) -> String {
    crate::crawler::normalize_url(raw)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| raw.trim().to_string())
}

fn follow_hreflang_target<'a>(
    pages: &'a [crate::model::Page],
    by_url: &std::collections::HashMap<String, usize>,
    start_idx: usize,
) -> (Option<&'a crate::model::Page>, bool) {
    let mut seen = HashSet::new();
    let mut idx = start_idx;
    let mut hops = 0usize;
    loop {
        if !seen.insert(idx) {
            return (Some(&pages[idx]), true);
        }
        let p = &pages[idx];
        match (&p.redirect_to, p.is_redirect()) {
            (Some(next), true) => {
                hops += 1;
                if hops > 20 {
                    return (Some(p), true);
                }
                match by_url.get(&norm_url(next)) {
                    Some(&next_idx) => idx = next_idx,
                    None => return (None, false),
                }
            }
            _ => return (Some(p), false),
        }
    }
}

/// Build `hreflang.csv` rows for declaring pages (seeds and `--per-site-pages`, not alternates).
pub fn hreflang_rows(pages: &[crate::model::Page]) -> Vec<HreflangRow> {
    use crate::model::Source;
    use std::collections::HashMap;

    let mut by_url: HashMap<String, usize> = HashMap::with_capacity(pages.len());
    for (i, p) in pages.iter().enumerate() {
        by_url.entry(norm_url(&p.url)).or_insert(i);
    }

    // Distinguish redirects originating from seeds/per-site-pages from redirects of alternates.
    let mut declaring_targets = HashSet::new();
    for (i, p) in pages.iter().enumerate() {
        if !matches!(p.source, None | Some(Source::Seed | Source::Link)) {
            continue;
        }
        let mut cur = i;
        let mut seen = HashSet::new();
        while seen.insert(cur) && pages[cur].is_redirect() {
            let Some(next) = pages[cur].redirect_to.as_deref() else {
                break;
            };
            let Some(&next_idx) = by_url.get(&norm_url(next)) else {
                break;
            };
            declaring_targets.insert(next_idx);
            cur = next_idx;
        }
    }

    let mut rows = Vec::new();
    for (i, p) in pages.iter().enumerate() {
        let is_declaring = matches!(p.source, None | Some(Source::Seed | Source::Link))
            || (p.source == Some(Source::Redirect) && declaring_targets.contains(&i));
        if !is_declaring {
            continue;
        }
        let Some(h) = p.html.as_deref() else {
            continue;
        };
        if h.hreflang.is_empty() {
            continue;
        }
        let page_norm = norm_url(&p.url);
        for (code, alt_raw) in &h.hreflang {
            let alt_norm = norm_url(alt_raw);
            let code_valid = crate::checks::valid_hreflang(code);
            let mut alt_status = String::new();
            let mut alt_indexable = String::new();
            let mut alt_self_canonical = String::new();
            let mut return_link = String::new();

            if let Some(&alt_idx) = by_url.get(&alt_norm) {
                if let (Some(f), false) = follow_hreflang_target(pages, &by_url, alt_idx) {
                    if f.status != 0 && !f.blocked_by_robots {
                        alt_status = f.status.to_string();
                        if f.html.is_some() {
                            alt_indexable = crate::audit::indexable(f).to_string();
                        }
                        let canon = f.canonical();
                        if !canon.is_empty() {
                            alt_self_canonical = (norm_url(canon) == norm_url(&f.url)).to_string();
                        }
                        return_link = f
                            .html
                            .as_deref()
                            .is_some_and(|ah| {
                                ah.hreflang
                                    .iter()
                                    .any(|(_, back)| norm_url(back) == page_norm)
                            })
                            .to_string();
                    }
                }
            }

            rows.push(HreflangRow {
                url: p.url.clone(),
                hreflang: code.clone(),
                alternate_url: alt_norm,
                alt_status,
                alt_indexable,
                alt_self_canonical,
                return_link,
                code_valid,
            });
        }
    }
    rows
}

pub fn hreflang_csv_to<W: io::Write>(w: W, rows: &[HreflangRow]) -> io::Result<W> {
    let mut out = Csv::new(
        w,
        &[
            "url",
            "hreflang",
            "alternate_url",
            "alt_status",
            "alt_indexable",
            "alt_self_canonical",
            "return_link",
            "code_valid",
        ],
    )?;
    for r in rows {
        out.row(&[
            &r.url,
            &r.hreflang,
            &r.alternate_url,
            &r.alt_status,
            &r.alt_indexable,
            &r.alt_self_canonical,
            &r.return_link,
            &r.code_valid,
        ])?;
    }
    out.finish()
}

pub fn sources_csv(rows: &[crate::sources::Row]) -> String {
    let mut out = row(&cells![
        "Page",
        "Quote or Number",
        "Result",
        "Linked Page",
        "Sentence"
    ]);
    for r in rows {
        out.push_str(&row(&cells![
            r.page,
            r.what(),
            r.answer(),
            r.source,
            r.claim.sentence
        ]));
    }
    out
}

pub fn alt_text_csv(s: &[crate::alttext::AltSuggestion]) -> String {
    let mut out = row(&cells![
        "Image",
        "First Page",
        "Pages",
        "Reason",
        "Current Alt Text",
        "Suggested Alt Text",
        "Length",
        "Note"
    ]);
    for x in s {
        let note = match &x.error {
            Some(e) => e.as_str(),
            None if x.alt.is_empty() => "Looks decorative: use alt=\"\"",
            None => "",
        };
        out.push_str(&row(&cells![
            x.image,
            x.page,
            x.pages,
            x.reason,
            x.current,
            x.alt,
            x.alt.chars().count(),
            note
        ]));
    }
    out
}

pub fn suggestions_csv(s: &[Suggestion]) -> String {
    let mut out = row(&cells![
        "Address",
        "Reason",
        "Current Title",
        "Suggested Title",
        "Title Length",
        "Current Description",
        "Suggested Description",
        "Description Length",
        "Source",
        "Error"
    ]);
    for x in s {
        out.push_str(&row(&cells![
            x.url,
            x.reason,
            x.current_title,
            x.title,
            x.title.chars().count(),
            x.current_description,
            x.description,
            x.description.chars().count(),
            x.source,
            x.error.as_deref().unwrap_or("")
        ]));
    }
    out
}

pub fn link_opportunities_csv(o: &[LinkOpportunity]) -> String {
    let mut out = row(&cells![
        "Source Page",
        "Phrase",
        "Mentions",
        "Suggested Target",
        "Target Title",
        "Context"
    ]);
    for x in o {
        out.push_str(&row(&cells![
            x.source_url,
            x.phrase,
            x.mentions,
            x.target_url,
            x.target_title,
            x.context
        ]));
    }
    out
}

/// Share of affected URLs in percent. Checks on HTML pages are measured against
/// internal HTML pages; checks that also hit redirects, images or other files are
/// measured against all internal URLs, so the figure never exceeds 100%.
fn hit_share(crawl: &Crawl, hits: &[usize]) -> f32 {
    let base = if hits.iter().all(|&i| ih(&crawl.pages[i])) {
        crawl.pages.iter().filter(|p| ih(p)).count()
    } else {
        crawl.pages.iter().filter(|p| p.is_internal).count()
    };
    (hits.len() as f32 * 100.0 / base.max(1) as f32).min(100.0)
}

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Self-contained, print-friendly HTML audit report.
pub fn html_report(crawl: &Crawl, audit: &Audit, client: &str, prepared_by: &str) -> String {
    let cat = catalogue();
    let score = audit.health_score(crawl);
    let count = |k: Kind| audit.triggered().filter(|(i, _)| cat[*i].kind == k).count();
    let (issues, warnings, opps) = (
        count(Kind::Issue),
        count(Kind::Warning),
        count(Kind::Opportunity),
    );
    let affected: HashSet<usize> = audit
        .triggered()
        .filter(|(i, _)| cat[*i].kind == Kind::Issue)
        .flat_map(|(_, h)| h.iter().copied())
        .collect();
    let score_color = if score >= 85 {
        "#1a7f37"
    } else if score >= 60 {
        "#9a6700"
    } else {
        "#cf222e"
    };
    let date = chrono::Local::now().format("%d %B %Y").to_string();
    let site = url::Url::parse(&crawl.start_url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .unwrap_or_else(|| crawl.start_url.clone());

    let mut cats = String::new();
    let all_cats = categories();
    for c in &all_cats {
        let mut n = [0usize; 3];
        for (i, _) in audit.triggered().filter(|(i, _)| cat[*i].category == *c) {
            n[cat[i].kind as usize] += 1;
        }
        let total = cat.iter().filter(|x| x.category == *c).count();
        let _ = write!(cats, "<tr><td>{}</td><td class=num>{total}</td><td class=num><span class=\"pill issue\">{}</span></td><td class=num><span class=\"pill warning\">{}</span></td><td class=num><span class=\"pill opportunity\">{}</span></td></tr>", esc(c), n[0], n[1], n[2]);
    }

    let mut list: Vec<(usize, &Vec<usize>)> = audit.triggered().collect();
    list.sort_by_key(|(i, h)| (cat[*i].kind, cat[*i].priority, std::cmp::Reverse(h.len())));
    let mut rows = String::new();
    for (i, hits) in &list {
        let c = &cat[*i];
        let kind = c.kind.label().to_lowercase();
        let mut urls = String::new();
        for &pi in hits.iter().take(50) {
            let u = esc(&crawl.pages[pi].url);
            let _ = write!(urls, "<li><a href=\"{u}\">{u}</a></li>");
        }
        if hits.len() > 50 {
            let _ = write!(
                urls,
                "<li class=muted>…and {} more (see the CSV export)</li>",
                hits.len() - 50
            );
        }
        let _ = write!(
            rows,
            "<details class=issue-row><summary><span class=\"pill {kind}\">{}</span><span class=\"prio {}\">{}</span><span class=title>{}: {}</span><span class=count>{} URL{} · {:.1}%</span></summary><div class=body><p>{}</p><p><strong>How to fix:</strong> {}</p><ul class=urls>{urls}</ul></div></details>",
            c.kind.label(),
            c.priority.label().to_lowercase(),
            c.priority.label(),
            esc(c.category),
            esc(&c.name),
            hits.len(),
            if hits.len() == 1 { "" } else { "s" },
            hit_share(crawl, hits),
            esc(&c.description),
            esc(&c.fix),
        );
    }
    if rows.is_empty() {
        rows = "<p>No issues were found. Excellent work.</p>".into();
    }

    let mut status_counts = [0usize; 5];
    for p in crawl.pages.iter().filter(|p| p.is_internal) {
        let k = match p.status {
            200..=299 => 0,
            300..=399 => 1,
            400..=499 => 2,
            500..=599 => 3,
            _ => 4,
        };
        status_counts[k] += 1;
    }
    let indexable = crawl
        .pages
        .iter()
        .filter(|p| crate::audit::indexable(p))
        .count();
    let prepared = if prepared_by.trim().is_empty() {
        String::new()
    } else {
        format!(" · Prepared by {}", esc(prepared_by))
    };
    let client_line = if client.trim().is_empty() {
        esc(&site)
    } else {
        esc(client)
    };

    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>SEO Audit · {client_line}</title>
<style>
:root {{ --ink:#1f2328; --muted:#59636e; --line:#d1d9e0; --bg:#ffffff; --soft:#f6f8fa; --issue:#cf222e; --warning:#9a6700; --opp:#0969da; --good:#1a7f37; }}
* {{ box-sizing:border-box; }}
body {{ margin:0; font:15px/1.55 -apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,Helvetica,Arial,sans-serif; color:var(--ink); background:var(--bg); }}
main {{ max-width:1080px; margin:0 auto; padding:40px 24px 64px; }}
header {{ border-bottom:3px solid #2da44e; padding-bottom:20px; margin-bottom:28px; }}
h1 {{ margin:0 0 6px; font-size:28px; }}
h2 {{ font-size:20px; margin:36px 0 12px; }}
.sub {{ color:var(--muted); }}
.cards {{ display:grid; grid-template-columns:repeat(auto-fit,minmax(170px,1fr)); gap:14px; }}
.card {{ background:var(--soft); border:1px solid var(--line); border-radius:10px; padding:16px; }}
.card .label {{ font-size:12px; text-transform:uppercase; letter-spacing:.04em; color:var(--muted); font-weight:600; }}
.card .value {{ font-size:30px; font-weight:700; margin-top:4px; }}
.score {{ color:{score_color}; }}
table {{ width:100%; border-collapse:collapse; }}
th,td {{ text-align:left; padding:8px 10px; border-bottom:1px solid var(--line); }}
th {{ font-size:12px; text-transform:uppercase; color:var(--muted); }}
td.num, th.num {{ text-align:right; }}
.pill {{ display:inline-block; min-width:28px; text-align:center; padding:1px 9px; border-radius:999px; font-size:12px; font-weight:600; }}
.pill.issue {{ background:#ffebe9; color:var(--issue); }}
.pill.warning {{ background:#fff8c5; color:var(--warning); }}
.pill.opportunity {{ background:#ddf4ff; color:var(--opp); }}
.issue-row {{ border:1px solid var(--line); border-radius:8px; margin-bottom:8px; background:#fff; }}
.issue-row summary {{ cursor:pointer; display:flex; gap:10px; align-items:center; padding:10px 14px; flex-wrap:wrap; }}
.issue-row .title {{ font-weight:600; flex:1; min-width:200px; }}
.issue-row .cat, .issue-row .count {{ color:var(--muted); font-size:13px; }}
.prio {{ font-size:12px; font-weight:600; color:var(--muted); }}
.prio.high {{ color:var(--issue); }}
.issue-row .body {{ padding:0 14px 12px; border-top:1px solid var(--line); }}
.urls {{ font-size:13px; max-height:320px; overflow:auto; padding-left:20px; }}
.urls a {{ color:var(--opp); word-break:break-all; }}
.muted {{ color:var(--muted); }}
footer {{ margin-top:48px; padding-top:14px; border-top:1px solid var(--line); color:var(--muted); font-size:13px; }}
footer a {{ color:inherit; }}
@media print {{ .issue-row {{ break-inside:avoid; }} details {{ display:block; }} .urls {{ max-height:none; }} }}
</style>
</head>
<body>
<main>
<header>
  <h1>Technical SEO Audit</h1>
  <div class="sub">{client_line} · {site_esc} · {date}{prepared}</div>
</header>

<div class="cards">
  <div class="card"><div class="label">Health score</div><div class="value score">{score}/100</div></div>
  <div class="card"><div class="label">URLs crawled</div><div class="value">{total}</div></div>
  <div class="card"><div class="label">Indexable pages</div><div class="value">{indexable}</div></div>
  <div class="card"><div class="label">Pages with issues</div><div class="value">{affected}</div></div>
  <div class="card"><div class="label">Issues · Warnings · Opps</div><div class="value"><span style="color:var(--issue)">{issues}</span> · <span style="color:var(--warning)">{warnings}</span> · <span style="color:var(--opp)">{opps}</span></div></div>
</div>

<h2>Response codes (internal)</h2>
<table><thead><tr><th>2xx Success</th><th>3xx Redirect</th><th>4xx Client error</th><th>5xx Server error</th><th>No response / blocked</th></tr></thead>
<tbody><tr><td>{s0}</td><td>{s1}</td><td>{s2}</td><td>{s3}</td><td>{s4}</td></tr></tbody></table>

<h2>Findings by category</h2>
<p class="muted">{checks} checks were run across {cat_count} categories.</p>
<table><thead><tr><th>Category</th><th class=num>Checks</th><th class=num>Issues</th><th class=num>Warnings</th><th class=num>Opportunities</th></tr></thead><tbody>{cats}</tbody></table>

{ai}{rendering}{vitals}
<h2>All findings, most important first</h2>
{rows}

<footer>Generated with <a href="{REPO}">ShoutingToad SEO Spider</a> v{version}.</footer>
</main>
</body>
</html>
"##,
        site_esc = esc(&crawl.start_url),
        total = crawl.pages.len(),
        affected = affected.len(),
        s0 = status_counts[0],
        s1 = status_counts[1],
        s2 = status_counts[2],
        s3 = status_counts[3],
        s4 = status_counts[4],
        checks = cat.len(),
        cat_count = all_cats.len(),
        rendering = crate::render::report_section(crawl),
        vitals = crate::cwv::report_section(crawl),
        version = env!("CARGO_PKG_VERSION"),
        ai = crate::ai_search::html_section(crawl),
    )
}

/// AI crawler access test: one row per crawler and tested page.
pub fn ai_bots_csv(crawl: &Crawl) -> String {
    let mut out = row(&cells![
        "Crawler",
        "Operator",
        "Purpose",
        "URL",
        "Robots.txt",
        "Result",
        "Status",
        "Detail",
        "Words (crawler)",
        "Words (normal request)",
        "Noindex for crawler"
    ]);
    let Some(r) = &crawl.site.ai_bots else {
        return out;
    };
    for row_ in &r.rows {
        let (Some(b), Some(p)) = (crate::ai_search::bot(&row_.bot), r.pages.get(row_.page)) else {
            continue;
        };
        let fetched = row_.outcome != crate::ai_search::Outcome::NotFetched;
        out.push_str(&row(&cells![
            b.name,
            b.operator,
            b.purpose.label(),
            p.url,
            if row_.robots_allowed {
                "Allowed"
            } else {
                "Disallowed"
            },
            crate::ai_search::cell(b, row_),
            if fetched {
                row_.status.to_string()
            } else {
                String::new()
            },
            row_.detail,
            if fetched {
                row_.words.to_string()
            } else {
                String::new()
            },
            p.words,
            if row_.noindex { "Yes" } else { "" }
        ]));
    }
    out
}

/// Retried URLs (HTTP 429), or `None` when no page was retried.
pub fn retry_pass_csv(crawl: &Crawl) -> Option<String> {
    let mut rows = crawl.pages.iter().filter(|p| p.retries > 0).peekable();
    rows.peek()?;
    let mut out = row(&cells![
        "url",
        "first_class",
        "retries",
        "final_class",
        "final_status"
    ]);
    for p in rows {
        out.push_str(&row(&cells![
            p.url,
            p.first_error_class.map(|c| c.label()).unwrap_or(""),
            p.retries,
            p.error_class.map(|c| c.label()).unwrap_or(""),
            p.status,
        ]));
    }
    Some(out)
}

/// GitHub Actions workflow that runs a headless crawl on every push and on a schedule. With
/// `baseline`, the last passing crawl is kept in the Actions cache and the job fails only on
/// issues that are new since then.
pub fn ci_workflow(url: &str, fail_on: Priority, baseline: bool) -> String {
    let level = fail_on.label().to_lowercase();
    let steps = if baseline {
        format!(
            r#"      - name: Restore the previous crawl
        uses: actions/cache/restore@v4
        with:
          path: seo-baseline
          key: seo-baseline-${{{{ github.run_id }}}}
          restore-keys: seo-baseline-

      - name: Crawl, audit and compare with the previous crawl
        run: |
          ./shouting-toad crawl "{url}" --max-urls 5000 --out seo-report \
            --baseline seo-baseline/crawl.shoutingtoad --fail-on-new {level} \
            --summary-md seo-report/summary.md --badge seo-report/seo-badge.svg

      - name: Job summary
        if: always()
        run: cat seo-report/summary.md >> "$GITHUB_STEP_SUMMARY" || true

      - name: Keep this crawl as the next baseline
        if: success()
        run: mkdir -p seo-baseline && cp seo-report/crawl.shoutingtoad seo-baseline/

      - name: Save the baseline
        if: success()
        uses: actions/cache/save@v4
        with:
          path: seo-baseline
          key: seo-baseline-${{{{ github.run_id }}}}
"#
        )
    } else {
        format!(
            r#"      - name: Crawl and audit
        run: |
          ./shouting-toad crawl "{url}" --max-urls 5000 --out seo-report --fail-on {level}
"#
        )
    };
    format!(
        r#"name: SEO audit (ShoutingToad)

on:
  push:
    branches: [main]
  schedule:
    - cron: "0 3 * * 1"
  workflow_dispatch:

jobs:
  seo-audit:
    runs-on: ubuntu-latest
    steps:
      - name: Download ShoutingToad
        run: |
          curl -fsSL -o shouting-toad.tar.gz \
            {REPO}/releases/latest/download/shouting-toad-x86_64-unknown-linux-gnu.tar.gz
          tar -xzf shouting-toad.tar.gz
          chmod +x shouting-toad

{steps}
      - name: Upload report
        if: always()
        uses: actions/upload-artifact@v4
        with:
          name: seo-report
          path: seo-report
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_escaping() {
        assert_eq!(csv("plain"), "plain");
        assert_eq!(csv("a,b"), "\"a,b\"");
        assert_eq!(csv("say \"hi\""), "\"say \"\"hi\"\"\"");
    }

    #[test]
    fn ci_workflow_with_baseline() {
        let plain = ci_workflow("https://e.com", Priority::High, false);
        assert!(plain.contains("--fail-on high") && !plain.contains("--baseline"));
        let y = ci_workflow("https://e.com", Priority::Medium, true);
        assert!(y.contains("--baseline seo-baseline/crawl.shoutingtoad --fail-on-new medium"));
        assert!(y.contains("key: seo-baseline-${{ github.run_id }}"));
        assert!(y.contains("actions/cache/save@v4") && y.contains("$GITHUB_STEP_SUMMARY"));
    }

    #[test]
    fn html_escaping() {
        assert_eq!(
            esc("<a href=\"x\">&</a>"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&lt;/a&gt;"
        );
    }

    #[test]
    fn hosts_csv_ties_and_tls_fields() {
        use crate::model::{Page, SiteInfo, Source};
        use crate::net::ErrorClass;
        use crate::tls::TlsCert;

        let crawl = Crawl {
            pages: vec![
                Page {
                    id: 1,
                    url: "https://a.test/robots.txt".into(),
                    source: Some(Source::Robots),
                    status: 200,
                    ..Default::default()
                },
                Page {
                    id: 2,
                    url: "https://a.test/sitemap.xml".into(),
                    source: Some(Source::Sitemap),
                    status: 404,
                    error_class: Some(ErrorClass::Http),
                    ..Default::default()
                },
                Page {
                    id: 4,
                    url: "https://a.test/bot".into(),
                    source: Some(Source::Link),
                    status: 403,
                    status_text: "Blocked by a bot check: cf".into(),
                    error_class: Some(ErrorClass::BotCheck),
                    ..Default::default()
                },
                Page {
                    id: 3,
                    url: "https://a.test/rl".into(),
                    source: Some(Source::Seed),
                    status: 429,
                    status_text: "Too Many Requests".into(),
                    error_class: Some(ErrorClass::RateLimited),
                    ..Default::default()
                },
                Page {
                    id: 5,
                    url: "https://b.test/ok".into(),
                    source: Some(Source::Link),
                    status: 301,
                    ..Default::default()
                },
            ],
            site: SiteInfo {
                tls: vec![TlsCert {
                    host: "a.test".into(),
                    issuer: "Example Org, Root CA".into(),
                    subject: "a.test".into(),
                    valid_from: "2026-01-01T00:00:00Z".into(),
                    valid_to: "2027-01-01T00:00:00Z".into(),
                    names: vec!["a.test".into(), "www.a.test".into()],
                }],
                ..Default::default()
            },
            dns_info: vec![crate::dnsinfo::DnsInfo {
                host: "a.test".into(),
                a: vec!["192.0.2.1".into(), "192.0.2.2".into()],
                aaaa: vec!["2001:db8::1".into()],
                cname_chain: vec!["cdn.a.test".into()],
                ns: vec!["ns1.cloudflare.com".into()],
                mx: vec!["10 mail.a.test".into()],
                hosting_guess: "Cloudflare".into(),
                error: String::new(),
            }],
            ..Default::default()
        };

        let buf = hosts_csv_to(Vec::new(), &crawl).unwrap();
        let csv = String::from_utf8(buf).unwrap();
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 3, "{csv}");
        assert_eq!(
            lines[0],
            "host,pages_tried,pages_ok,top_error_class,first_error,first_error_url,rate_limited,bot_checked,tls_issuer,tls_valid_from,tls_valid_to,tls_names,tls_error_class,a,aaaa,cname_chain,ns,mx,hosting_guess,dns_error"
        );
        // Tie between rate_limited (id 3) and bot_checked (id 4): rate_limited was seen first.
        assert_eq!(
            lines[1],
            "a.test,2,0,rate_limited,Too Many Requests,https://a.test/rl,1,1,\"Example Org, Root CA\",2026-01-01T00:00:00Z,2027-01-01T00:00:00Z,a.test;www.a.test,,192.0.2.1;192.0.2.2,2001:db8::1,cdn.a.test,ns1.cloudflare.com,10 mail.a.test,Cloudflare,"
        );
        assert_eq!(lines[2], "b.test,1,1,,,,0,0,,,,,,,,,,,,");
    }

    #[test]
    fn rows_mark_missing_return() {
        use crate::model::{HtmlData, Page, Source};

        let en = Page {
            id: 1,
            url: "https://example.com/en".into(),
            source: Some(Source::Seed),
            is_internal: true,
            status: 200,
            html: Some(Box::new(HtmlData {
                canonicals: vec!["https://example.com/en".into()],
                hreflang: vec![
                    ("en".into(), "https://example.com/en".into()),
                    ("nl".into(), "https://example.com/nl".into()),
                    ("fr".into(), "https://example.com/fr".into()),
                    ("en-UK".into(), "https://example.com/unfetched".into()),
                ],
                ..Default::default()
            })),
            ..Default::default()
        };
        let nl = Page {
            id: 2,
            url: "https://example.com/nl".into(),
            source: Some(Source::Hreflang),
            is_internal: true,
            status: 200,
            html: Some(Box::new(HtmlData {
                canonicals: vec!["https://example.com/nl".into()],
                hreflang: vec![
                    ("en".into(), "https://example.com/en".into()),
                    ("nl".into(), "https://example.com/nl".into()),
                ],
                ..Default::default()
            })),
            ..Default::default()
        };
        let fr = Page {
            id: 3,
            url: "https://example.com/fr".into(),
            source: Some(Source::Hreflang),
            is_internal: true,
            status: 200,
            html: Some(Box::new(HtmlData {
                canonicals: vec!["https://example.com/other".into()],
                hreflang: vec![("fr".into(), "https://example.com/fr".into())],
                ..Default::default()
            })),
            ..Default::default()
        };

        let rows = hreflang_rows(&[en, nl, fr]);
        assert_eq!(rows.len(), 4, "only seed page rows, not alternate pages");

        assert_eq!(rows[0].hreflang, "en");
        assert_eq!(rows[0].return_link, "true");
        assert_eq!(rows[0].alt_status, "200");
        assert_eq!(rows[0].alt_indexable, "true");
        assert_eq!(rows[0].alt_self_canonical, "true");
        assert!(rows[0].code_valid);

        assert_eq!(rows[1].hreflang, "nl");
        assert_eq!(rows[1].return_link, "true");
        assert_eq!(rows[1].alt_status, "200");
        assert_eq!(rows[1].alt_indexable, "true");
        assert_eq!(rows[1].alt_self_canonical, "true");
        assert!(rows[1].code_valid);

        assert_eq!(rows[2].hreflang, "fr");
        assert_eq!(rows[2].return_link, "false");
        assert_eq!(rows[2].alt_status, "200");
        assert_eq!(rows[2].alt_indexable, "false");
        assert_eq!(rows[2].alt_self_canonical, "false");
        assert!(rows[2].code_valid);

        assert_eq!(rows[3].hreflang, "en-UK");
        assert_eq!(rows[3].return_link, "");
        assert_eq!(rows[3].alt_status, "");
        assert_eq!(rows[3].alt_indexable, "");
        assert_eq!(rows[3].alt_self_canonical, "");
        assert!(!rows[3].code_valid);
    }
}
