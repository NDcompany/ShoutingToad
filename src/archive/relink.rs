//! Offline link rewriter for downloaded Wayback Machine mirrors.
//!
//! Reads `<dir>/index.csv` and rewrites links in HTML and CSS files to relative
//! filesystem paths while leaving unmatched, special-scheme and surrounding
//! bytes untouched.

use crate::archive::download::write_atomic;
use crate::migrate::csv_records;
use regex::Regex;
use std::collections::HashMap;
use std::fs;
use std::net::IpAddr;
use std::path::Path;
use std::sync::OnceLock;
use url::Url;

/// Summary returned by [`relink_dir`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RelinkSummary {
    /// Number of valid-UTF-8 HTML and CSS files inspected.
    pub files: usize,
    /// Number of files modified and written back to disk.
    pub rewritten: usize,
    /// Total number of link references changed across all rewritten files.
    pub links_changed: usize,
}

/// One parsed row from `<dir>/index.csv`.
#[derive(Clone, Debug)]
pub(crate) struct IndexRow {
    pub url: String,
    pub status: String,
    pub content_type: String,
    pub file: String,
    pub archive_timestamp: String,
}

/// Mapping from archived original URLs to local file paths relative to `<dir>`.
#[derive(Clone, Debug, Default)]
pub struct LinkMap {
    entries: HashMap<String, String>,
}

impl LinkMap {
    /// Build a [`LinkMap`] from `<dir>/index.csv`.
    ///
    /// Keeps status-200 rows with a valid relative `file` path; when the same
    /// URL appears multiple times, the row with the greatest `archive_timestamp`
    /// wins.
    pub fn from_index(dir: &Path) -> Result<LinkMap, String> {
        let rows = read_index_rows(dir)?;
        Ok(Self::from_rows(&rows))
    }

    pub(crate) fn from_rows(rows: &[IndexRow]) -> LinkMap {
        let mut best: HashMap<String, (String, String)> = HashMap::new();
        for row in rows {
            if row.status.trim() != "200" {
                continue;
            }
            let file = row.file.trim().replace('\\', "/");
            if file.is_empty() || !is_safe_rel_path(&file) {
                continue;
            }
            let url = row.url.trim();
            if url.is_empty() {
                continue;
            }
            let key = normalize_key(url);
            match best.get(&key) {
                Some((_, prev_ts)) if row.archive_timestamp.as_str() < prev_ts.as_str() => {}
                _ => {
                    best.insert(key, (file, row.archive_timestamp.clone()));
                }
            }
        }
        let entries = best.into_iter().map(|(k, (f, _))| (k, f)).collect();
        LinkMap { entries }
    }

    /// Look up the relative local path for `abs_url`.
    ///
    /// Strips any `#fragment` and tries the exact URL first, then the other
    /// scheme (`http` or `https`), with and without a leading `www.`, and with
    /// and without a trailing slash, in that order.
    pub fn lookup(&self, abs_url: &str) -> Option<&str> {
        let no_frag = strip_fragment(abs_url);
        let Ok(parsed) = Url::parse(no_frag) else {
            return self.entries.get(no_frag).map(String::as_str);
        };

        let orig_scheme = parsed.scheme().to_string();
        let other_scheme = match orig_scheme.as_str() {
            "http" => Some("https"),
            "https" => Some("http"),
            _ => None,
        };
        let orig_host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
        let other_host = toggle_www(&orig_host);
        let orig_path = parsed.path().to_string();
        let other_path = toggle_trailing_slash(&orig_path);

        for path in [Some(orig_path.as_str()), other_path.as_deref()] {
            let Some(path) = path else {
                continue;
            };
            for host in [Some(orig_host.as_str()), other_host.as_deref()] {
                let Some(host) = host else {
                    continue;
                };
                for scheme in [Some(orig_scheme.as_str()), other_scheme] {
                    let Some(scheme) = scheme else {
                        continue;
                    };
                    let mut candidate = parsed.clone();
                    candidate.set_fragment(None);
                    if scheme != orig_scheme && candidate.set_scheme(scheme).is_err() {
                        continue;
                    }
                    if host != orig_host && candidate.set_host(Some(host)).is_err() {
                        continue;
                    }
                    if path != orig_path {
                        candidate.set_path(path);
                    }
                    if let Some(found) = self.entries.get(candidate.as_str()) {
                        return Some(found.as_str());
                    }
                }
            }
        }
        None
    }
}

/// Rewrite links in a single HTML or CSS text for offline browsing.
///
/// Pure function: returns `(rewritten_text, links_changed)`. Only links that
/// match an entry in `map` and produce a different value are replaced; all
/// other bytes stay untouched.
pub fn relink_text(
    page_url: &str,
    page_rel: &str,
    text: &str,
    map: &LinkMap,
    is_css: bool,
) -> (String, usize) {
    let Ok(base) = Url::parse(page_url) else {
        return (text.to_string(), 0);
    };
    if is_css {
        rewrite_css(text, &base, page_rel, map, true)
    } else {
        rewrite_html(text, &base, page_rel, map)
    }
}

/// Rewrite links in all status-200 HTML and CSS files listed in `<dir>/index.csv`.
///
/// Files are modified in place atomically only when at least one link changes.
/// Non-UTF-8 files are skipped without counting.
pub fn relink_dir(dir: &Path) -> Result<RelinkSummary, String> {
    let rows = read_index_rows(dir)?;
    let map = LinkMap::from_rows(&rows);

    let mut targets: HashMap<String, (&str, &str, bool)> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for row in &rows {
        if row.status.trim() != "200" {
            continue;
        }
        let file = row.file.trim().replace('\\', "/");
        if file.is_empty() || !is_safe_rel_path(&file) {
            continue;
        }
        let Some(is_css) = classify_relink_ext(&file) else {
            continue;
        };
        match targets.get(&file) {
            Some((_, prev_ts, _)) if row.archive_timestamp.as_str() < *prev_ts => {}
            Some(_) => {
                targets.insert(
                    file,
                    (row.url.trim(), row.archive_timestamp.as_str(), is_css),
                );
            }
            None => {
                targets.insert(
                    file.clone(),
                    (row.url.trim(), row.archive_timestamp.as_str(), is_css),
                );
                order.push(file);
            }
        }
    }

    let mut summary = RelinkSummary::default();
    for file in order {
        let Some(&(page_url, _, is_css)) = targets.get(&file) else {
            continue;
        };
        let abs = dir.join(&file);
        let bytes = fs::read(&abs).map_err(|e| format!("could not read {}: {e}", abs.display()))?;
        let Ok(text) = std::str::from_utf8(&bytes) else {
            // Skip binary or non-UTF-8 files without counting anything.
            let _ = String::from_utf8_lossy(&bytes);
            continue;
        };
        summary.files += 1;
        let (rewritten, changed) = relink_text(page_url, &file, text, &map, is_css);
        if changed > 0 && rewritten != text {
            write_atomic(&abs, rewritten.as_bytes())
                .map_err(|e| format!("could not write {}: {e}", abs.display()))?;
            summary.rewritten += 1;
            summary.links_changed += changed;
        }
    }

    Ok(summary)
}

pub(crate) fn read_index_rows(dir: &Path) -> Result<Vec<IndexRow>, String> {
    let path = dir.join("index.csv");
    let text =
        fs::read_to_string(&path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let records = csv_records(text.trim_start_matches('\u{feff}'));
    let Some(first) = records.first() else {
        return Ok(Vec::new());
    };

    let has_header = first
        .first()
        .is_some_and(|c| c.trim().eq_ignore_ascii_case("url"));
    let (start_idx, col_url, col_status, col_ct, col_file, col_ts) = if has_header {
        let find_col = |name: &str| {
            first
                .iter()
                .position(|h| h.trim().eq_ignore_ascii_case(name))
        };
        (
            1usize,
            find_col("url").unwrap_or(0),
            find_col("status").unwrap_or(2),
            find_col("content_type").unwrap_or(3),
            find_col("file").unwrap_or(7),
            find_col("archive_timestamp"),
        )
    } else {
        (0usize, 0, 2, 3, 7, Some(8))
    };

    let mut out = Vec::with_capacity(records.len().saturating_sub(start_idx));
    for r in records.into_iter().skip(start_idx) {
        let get = |idx: usize| r.get(idx).cloned().unwrap_or_default();
        let url = get(col_url);
        let file = get(col_file);
        if url.trim().is_empty() && file.trim().is_empty() {
            continue;
        }
        let archive_timestamp = col_ts.map(get).unwrap_or_default();
        out.push(IndexRow {
            url,
            status: get(col_status),
            content_type: get(col_ct),
            file,
            archive_timestamp,
        });
    }
    Ok(out)
}

pub(crate) fn normalize_key(raw: &str) -> String {
    let no_frag = strip_fragment(raw);
    if let Ok(mut u) = Url::parse(no_frag) {
        u.set_fragment(None);
        u.into()
    } else {
        no_frag.to_string()
    }
}

pub(crate) fn strip_archive_prefix(raw: &str) -> &str {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:(?:https?:)?//web\.archive\.org)?/web/[0-9]+(?:[a-z]+_?)?/").unwrap()
    });
    if let Some(m) = re.find(raw) {
        &raw[m.end()..]
    } else {
        raw
    }
}

pub(crate) fn resolve_candidate(raw: &str, base: &Url) -> Option<(String, Option<String>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || is_special_scheme(trimmed) {
        return None;
    }
    let stripped = strip_archive_prefix(trimmed);
    if stripped.is_empty() || stripped.starts_with('#') || is_special_scheme(stripped) {
        return None;
    }
    let (url_part, frag) = match stripped.split_once('#') {
        Some((u, f)) => (u, Some(f.to_string())),
        None => (stripped, None),
    };
    if url_part.is_empty() {
        return None;
    }
    let mut joined = base.join(url_part).ok()?;
    if joined.scheme() != "http" && joined.scheme() != "https" {
        return None;
    }
    joined.set_fragment(None);
    Some((joined.into(), frag))
}

/// Byte spans `(start, end)` of each URL inside an HTML `srcset` attribute.
pub(crate) fn srcset_url_spans(val: &str) -> Vec<(usize, usize)> {
    let bytes = val.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut spans = Vec::new();

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let url_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut url_end = i;
        while url_end > url_start && bytes[url_end - 1] == b',' {
            url_end -= 1;
        }
        if url_end > url_start {
            spans.push((url_start, url_end));
        }
        if url_end < i {
            // Trailing comma terminated this candidate with no descriptor.
            continue;
        }
        let mut parens = 0usize;
        while i < len {
            match bytes[i] {
                b'(' => parens += 1,
                b')' => parens = parens.saturating_sub(1),
                b',' if parens == 0 => {
                    i += 1;
                    break;
                }
                _ => {}
            }
            i += 1;
        }
    }
    spans
}

/// Extract `(url, is_import)` items from CSS text.
pub(crate) fn extract_css_urls(css: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    for cap in css_url_re().captures_iter(css) {
        if let Some(m) = cap.get(1).or(cap.get(2)).or(cap.get(3)) {
            out.push((m.as_str().to_string(), false));
        }
    }
    for cap in css_import_re().captures_iter(css) {
        if let Some(m) = cap.get(1).or(cap.get(2)) {
            out.push((m.as_str().to_string(), true));
        }
    }
    out
}

fn rewrite_html(text: &str, base: &Url, page_rel: &str, map: &LinkMap) -> (String, usize) {
    static HTML_SCAN_RE: OnceLock<Regex> = OnceLock::new();
    let re = HTML_SCAN_RE.get_or_init(|| {
        Regex::new(
            r#"(?is)<!--[\s\S]*?-->|(<script\b)((?:[^>"']|"[^"]*"|'[^']*')*)(>)([\s\S]*?)(</script\s*>)|(<style\b)((?:[^>"']|"[^"]*"|'[^']*')*)(>)([\s\S]*?)(</style\s*>)|(<[a-zA-Z][a-zA-Z0-9:-]*(?:\s+(?:[^>"']|"[^"]*"|'[^']*')*)?\s*/?>)"#,
        )
        .unwrap()
    });

    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    let mut count = 0usize;

    for cap in re.captures_iter(text) {
        let Some(whole) = cap.get(0) else {
            continue;
        };
        out.push_str(&text[last..whole.start()]);
        last = whole.end();

        if let (Some(open), Some(attrs), Some(gt), Some(body), Some(close)) =
            (cap.get(1), cap.get(2), cap.get(3), cap.get(4), cap.get(5))
        {
            // <script ...>body</script>: rewrite attributes on opening tag, keep script body intact.
            let (new_attrs, n) = rewrite_html_attrs(attrs.as_str(), base, page_rel, map);
            count += n;
            out.push_str(open.as_str());
            out.push_str(&new_attrs);
            out.push_str(gt.as_str());
            out.push_str(body.as_str());
            out.push_str(close.as_str());
        } else if let (Some(open), Some(attrs), Some(gt), Some(body), Some(close)) =
            (cap.get(6), cap.get(7), cap.get(8), cap.get(9), cap.get(10))
        {
            // <style ...>body</style>: rewrite attributes and CSS URLs in body.
            let (new_attrs, n1) = rewrite_html_attrs(attrs.as_str(), base, page_rel, map);
            let (new_body, n2) = rewrite_css(body.as_str(), base, page_rel, map, true);
            count += n1 + n2;
            out.push_str(open.as_str());
            out.push_str(&new_attrs);
            out.push_str(gt.as_str());
            out.push_str(&new_body);
            out.push_str(close.as_str());
        } else if let Some(tag) = cap.get(11) {
            let (new_tag, n) = rewrite_html_attrs(tag.as_str(), base, page_rel, map);
            count += n;
            out.push_str(&new_tag);
        } else {
            // Comment <!-- ... -->
            out.push_str(whole.as_str());
        }
    }
    out.push_str(&text[last..]);
    (out, count)
}

fn rewrite_html_attrs(tag: &str, base: &Url, page_rel: &str, map: &LinkMap) -> (String, usize) {
    static ATTR_RE: OnceLock<Regex> = OnceLock::new();
    let re = ATTR_RE.get_or_init(|| {
        Regex::new(
            r#"(?is)(?:^|[\s/])(href|src|poster|data-src|action|srcset|style)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))"#,
        )
        .unwrap()
    });

    let mut out = String::with_capacity(tag.len());
    let mut last = 0usize;
    let mut count = 0usize;

    for cap in re.captures_iter(tag) {
        let Some(name_m) = cap.get(1) else {
            continue;
        };
        let Some(val_m) = cap.get(2).or(cap.get(3)).or(cap.get(4)) else {
            continue;
        };
        let attr_name = name_m.as_str().to_ascii_lowercase();
        let val = val_m.as_str();
        let (new_val, n) = match attr_name.as_str() {
            "srcset" => rewrite_srcset(val, base, page_rel, map),
            "style" => rewrite_css(val, base, page_rel, map, false),
            _ => match relink_value(val, base, page_rel, map) {
                Some(r) => (r, 1),
                None => continue,
            },
        };
        if n > 0 && new_val != val {
            out.push_str(&tag[last..val_m.start()]);
            out.push_str(&new_val);
            last = val_m.end();
            count += n;
        }
    }
    if count == 0 {
        return (tag.to_string(), 0);
    }
    out.push_str(&tag[last..]);
    (out, count)
}

fn rewrite_srcset(val: &str, base: &Url, page_rel: &str, map: &LinkMap) -> (String, usize) {
    let spans = srcset_url_spans(val);
    if spans.is_empty() {
        return (val.to_string(), 0);
    }
    let mut out = String::with_capacity(val.len());
    let mut last = 0usize;
    let mut count = 0usize;
    for (s, e) in spans {
        let raw = &val[s..e];
        if let Some(new_u) = relink_value(raw, base, page_rel, map) {
            out.push_str(&val[last..s]);
            out.push_str(&new_u);
            last = e;
            count += 1;
        }
    }
    if count == 0 {
        return (val.to_string(), 0);
    }
    out.push_str(&val[last..]);
    (out, count)
}

fn rewrite_css(
    css: &str,
    base: &Url,
    page_rel: &str,
    map: &LinkMap,
    include_imports: bool,
) -> (String, usize) {
    let mut replacements: Vec<(usize, usize, String)> = Vec::new();
    for cap in css_url_re().captures_iter(css) {
        if let Some(m) = cap.get(1).or(cap.get(2)).or(cap.get(3)) {
            if let Some(new_u) = relink_value(m.as_str(), base, page_rel, map) {
                replacements.push((m.start(), m.end(), new_u));
            }
        }
    }
    if include_imports {
        for cap in css_import_re().captures_iter(css) {
            if let Some(m) = cap.get(1).or(cap.get(2)) {
                if let Some(new_u) = relink_value(m.as_str(), base, page_rel, map) {
                    replacements.push((m.start(), m.end(), new_u));
                }
            }
        }
    }
    if replacements.is_empty() {
        return (css.to_string(), 0);
    }
    replacements.sort_by_key(|(s, _, _)| *s);
    let mut out = String::with_capacity(css.len());
    let mut last = 0usize;
    let mut count = 0usize;
    for (s, e, new_u) in replacements {
        if s < last {
            continue;
        }
        out.push_str(&css[last..s]);
        out.push_str(&new_u);
        last = e;
        count += 1;
    }
    out.push_str(&css[last..]);
    (out, count)
}

fn css_url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?is)\burl\(\s*(?:"([^"]*)"|'([^']*)'|([^)"'\s][^)]*?))\s*\)"#).unwrap()
    })
}

fn css_import_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?is)@import\s+(?:"([^"]*)"|'([^']*)')"#).unwrap())
}

fn relink_value(raw: &str, base: &Url, page_rel: &str, map: &LinkMap) -> Option<String> {
    let (abs_url, frag) = resolve_candidate(raw, base)?;
    let target_rel = map.lookup(&abs_url)?;
    let mut rel = relative_path(page_rel, target_rel);
    if let Some(f) = frag {
        rel.push('#');
        rel.push_str(&f);
    }
    if rel == raw {
        None
    } else {
        Some(rel)
    }
}

fn relative_path(page_rel: &str, target_rel: &str) -> String {
    let page_norm = page_rel.replace('\\', "/");
    let target_norm = target_rel.replace('\\', "/");

    let page_parts: Vec<&str> = page_norm.split('/').filter(|s| !s.is_empty()).collect();
    let from_dir = if page_parts.is_empty() {
        &[][..]
    } else {
        &page_parts[..page_parts.len() - 1]
    };
    let to_parts: Vec<&str> = target_norm.split('/').filter(|s| !s.is_empty()).collect();
    if to_parts.is_empty() {
        return String::new();
    }

    let max_common = from_dir.len().min(to_parts.len().saturating_sub(1));
    let mut common = 0usize;
    while common < max_common && from_dir[common] == to_parts[common] {
        common += 1;
    }

    let mut segments: Vec<String> =
        Vec::with_capacity(from_dir.len() - common + to_parts.len() - common);
    for _ in common..from_dir.len() {
        segments.push("..".to_string());
    }
    for &seg in &to_parts[common..] {
        segments.push(encode_segment(seg));
    }
    segments.join("/")
}

fn encode_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for ch in seg.chars() {
        match ch {
            ' ' => out.push_str("%20"),
            '#' => out.push_str("%23"),
            '?' => out.push_str("%3F"),
            _ => out.push(ch),
        }
    }
    out
}

fn strip_fragment(s: &str) -> &str {
    s.split('#').next().unwrap_or(s)
}

fn is_special_scheme(s: &str) -> bool {
    let lower = s.as_bytes();
    starts_with_ci(lower, b"data:")
        || starts_with_ci(lower, b"mailto:")
        || starts_with_ci(lower, b"tel:")
        || starts_with_ci(lower, b"javascript:")
}

fn starts_with_ci(haystack: &[u8], prefix: &[u8]) -> bool {
    haystack.len() >= prefix.len() && haystack[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn toggle_www(host: &str) -> Option<String> {
    if host.is_empty() || host.starts_with('[') || host.parse::<IpAddr>().is_ok() {
        return None;
    }
    if let Some(rest) = host.strip_prefix("www.") {
        if rest.is_empty() {
            None
        } else {
            Some(rest.to_string())
        }
    } else {
        Some(format!("www.{host}"))
    }
}

fn toggle_trailing_slash(path: &str) -> Option<String> {
    if path == "/" || path.is_empty() {
        None
    } else if let Some(stripped) = path.strip_suffix('/') {
        Some(stripped.to_string())
    } else {
        Some(format!("{path}/"))
    }
}

fn classify_relink_ext(file: &str) -> Option<bool> {
    let lower = file.to_ascii_lowercase();
    if lower.ends_with(".css") {
        Some(true)
    } else if lower.ends_with(".html") || lower.ends_with(".htm") || lower.ends_with(".xhtml") {
        Some(false)
    } else {
        None
    }
}

pub(crate) fn is_safe_rel_path(rel: &str) -> bool {
    use std::path::Component;
    let p = Path::new(rel);
    !p.is_absolute() && p.components().all(|c| matches!(c, Component::Normal(_)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn map_from(pairs: &[(&str, &str, &str)]) -> LinkMap {
        let rows: Vec<IndexRow> = pairs
            .iter()
            .map(|(url, file, ts)| IndexRow {
                url: (*url).to_string(),
                status: "200".to_string(),
                content_type: String::new(),
                file: (*file).to_string(),
                archive_timestamp: (*ts).to_string(),
            })
            .collect();
        LinkMap::from_rows(&rows)
    }

    fn test_dir(name: &str) -> std::path::PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("st-relink-{}-{n}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn rewrites_href_and_src_relative() {
        let map = map_from(&[
            (
                "https://example.com/",
                "example.com/index.html",
                "20230101000000",
            ),
            (
                "https://example.com/about",
                "example.com/about/index.html",
                "20230101000000",
            ),
            (
                "https://example.com/img/logo.png",
                "example.com/img/logo.png",
                "20230101000000",
            ),
            (
                "https://example.com/app.js",
                "example.com/app.js",
                "20230101000000",
            ),
            (
                "https://example.com/poster.jpg",
                "example.com/poster.jpg",
                "20230101000000",
            ),
            (
                "https://example.com/search",
                "example.com/search/index.html",
                "20230101000000",
            ),
        ]);
        let html = r#"<a href="https://example.com/about">About</a><img src="/img/logo.png" data-src="/img/logo.png"><video poster="/poster.jpg"></video><form action="/search"></form><script src="/app.js"></script>"#;
        let (out, n) = relink_text(
            "https://example.com/",
            "example.com/index.html",
            html,
            &map,
            false,
        );
        assert_eq!(n, 6);
        assert_eq!(
            out,
            r#"<a href="about/index.html">About</a><img src="img/logo.png" data-src="img/logo.png"><video poster="poster.jpg"></video><form action="search/index.html"></form><script src="app.js"></script>"#
        );
    }

    #[test]
    fn resolves_relative_links_against_page_url() {
        let map = map_from(&[
            (
                "https://example.com/blog/post",
                "example.com/blog/post/index.html",
                "20230101000000",
            ),
            (
                "https://example.com/blog/next",
                "example.com/blog/next/index.html",
                "20230101000000",
            ),
            (
                "https://example.com/css/site.css",
                "example.com/css/site.css",
                "20230101000000",
            ),
        ]);
        let html = r#"<link rel="stylesheet" href="../css/site.css"><a href="next">Next</a>"#;
        let (out, n) = relink_text(
            "https://example.com/blog/post",
            "example.com/blog/post/index.html",
            html,
            &map,
            false,
        );
        assert_eq!(n, 2);
        assert_eq!(
            out,
            r#"<link rel="stylesheet" href="../../css/site.css"><a href="../next/index.html">Next</a>"#
        );
    }

    #[test]
    fn strips_archive_prefix() {
        let map = map_from(&[
            (
                "https://example.com/style.css",
                "example.com/style.css",
                "20230101000000",
            ),
            (
                "https://example.com/img/a.png",
                "example.com/img/a.png",
                "20230101000000",
            ),
        ]);
        let html = r#"<link href="https://web.archive.org/web/20230101120000cs_/https://example.com/style.css"><img src="/web/20230101120000im_/https://example.com/img/a.png">"#;
        let (out, n) = relink_text(
            "https://example.com/",
            "example.com/index.html",
            html,
            &map,
            false,
        );
        assert_eq!(n, 2);
        assert_eq!(out, r#"<link href="style.css"><img src="img/a.png">"#);
    }

    #[test]
    fn srcset_and_css_url() {
        let map = map_from(&[
            (
                "https://example.com/img/a-1x.png",
                "example.com/img/a-1x.png",
                "20230101000000",
            ),
            (
                "https://example.com/img/a-2x.png",
                "example.com/img/a-2x.png",
                "20230101000000",
            ),
            (
                "https://example.com/img/bg.png",
                "example.com/img/bg.png",
                "20230101000000",
            ),
            (
                "https://example.com/css/base.css",
                "example.com/css/base.css",
                "20230101000000",
            ),
        ]);
        let html = r#"<style>.hero{background:url(/img/bg.png)}</style><div style="background: url('/img/bg.png')"></div><img srcset="/img/a-1x.png 1x, https://example.com/img/a-2x.png 2x, /img/missing.png 3x">"#;
        let (out, n) = relink_text(
            "https://example.com/",
            "example.com/index.html",
            html,
            &map,
            false,
        );
        assert_eq!(n, 4);
        assert_eq!(
            out,
            r#"<style>.hero{background:url(img/bg.png)}</style><div style="background: url('img/bg.png')"></div><img srcset="img/a-1x.png 1x, img/a-2x.png 2x, /img/missing.png 3x">"#
        );

        let css = r#"@import "base.css"; body { background: url("../img/bg.png"); }"#;
        let (css_out, css_n) = relink_text(
            "https://example.com/css/main.css",
            "example.com/css/main.css",
            css,
            &map,
            true,
        );
        assert_eq!(css_n, 0);
        assert_eq!(css_out, css);

        let css2 = r#"@import "/css/base.css"; body { background: url("/img/bg.png"); }"#;
        let (css2_out, css2_n) = relink_text(
            "https://example.com/css/main.css",
            "example.com/css/main.css",
            css2,
            &map,
            true,
        );
        assert_eq!(css2_n, 2);
        assert_eq!(
            css2_out,
            r#"@import "base.css"; body { background: url("../img/bg.png"); }"#
        );
    }

    #[test]
    fn leaves_unknown_and_special_links() {
        let map = map_from(&[(
            "https://example.com/ok.html",
            "example.com/ok.html",
            "20230101000000",
        )]);
        let html = concat!(
            r#"<a href="https://other.org/x">ext</a>"#,
            r#"<a href="data:text/plain,hi">d</a>"#,
            r#"<a href="mailto:a@b.c">m</a>"#,
            r#"<a href="tel:+1234">t</a>"#,
            r#"<a href="javascript:void(0)">j</a>"#,
            r##"<a href="#section">f</a>"##,
            r#"<!-- <a href="/ok.html">commented</a> -->"#,
            r#"<script>var s='<a href="/ok.html">';</script>"#,
        );
        let (out, n) = relink_text(
            "https://example.com/",
            "example.com/index.html",
            html,
            &map,
            false,
        );
        assert_eq!(n, 0);
        assert_eq!(out, html);
    }

    #[test]
    fn keeps_fragment() {
        let map = map_from(&[(
            "https://example.com/about",
            "example.com/about/index.html",
            "20230101000000",
        )]);
        let html = r##"<a href="https://example.com/about#team">Team</a>"##;
        let (out, n) = relink_text(
            "https://example.com/",
            "example.com/index.html",
            html,
            &map,
            false,
        );
        assert_eq!(n, 1);
        assert_eq!(out, r##"<a href="about/index.html#team">Team</a>"##);
    }

    #[test]
    fn www_and_scheme_variants_match() {
        let map = map_from(&[
            (
                "http://www.example.com/page/",
                "www.example.com/page/index.html",
                "20220101000000",
            ),
            (
                "https://example.com/dup",
                "example.com/dup_old.html",
                "20200101000000",
            ),
            (
                "https://example.com/dup",
                "example.com/dup_new.html",
                "20230101000000",
            ),
        ]);
        assert_eq!(
            map.lookup("https://example.com/page"),
            Some("www.example.com/page/index.html")
        );
        assert_eq!(
            map.lookup("https://example.com/dup"),
            Some("example.com/dup_new.html")
        );
    }

    #[test]
    fn idempotent() {
        let map = map_from(&[
            (
                "https://example.com/a/b/index.html",
                "example.com/a/b/index.html",
                "20230101000000",
            ),
            (
                "https://example.com/img/x.png",
                "example.com/img/x.png",
                "20230101000000",
            ),
            (
                "https://example.com/style.css",
                "example.com/style.css",
                "20230101000000",
            ),
        ]);
        let html = r#"<link rel="stylesheet" href="/style.css"><img src="/img/x.png">"#;
        let (first, n1) = relink_text(
            "https://example.com/a/b/index.html",
            "example.com/a/b/index.html",
            html,
            &map,
            false,
        );
        assert_eq!(n1, 2);
        let (second, n2) = relink_text(
            "https://example.com/a/b/index.html",
            "example.com/a/b/index.html",
            &first,
            &map,
            false,
        );
        assert_eq!(n2, 0);
        assert_eq!(first, second);
    }

    #[test]
    fn relative_path_between_dirs() {
        let map = map_from(&[(
            "https://example.com/img/x.png",
            "example.com/img/x.png",
            "20230101000000",
        )]);
        let html = r#"<img src="https://example.com/img/x.png">"#;
        let (out, n) = relink_text(
            "https://example.com/a/b/index.html",
            "example.com/a/b/index.html",
            html,
            &map,
            false,
        );
        assert_eq!(n, 1);
        assert_eq!(out, r#"<img src="../../img/x.png">"#);
    }

    #[test]
    fn relink_dir_skips_non_utf8_and_percent_encodes_segments() {
        let dir = test_dir("dir");
        fs::create_dir_all(dir.join("example.com/img")).unwrap();
        fs::write(
            dir.join("example.com/index.html"),
            r#"<img src="/img/my%20pic%231.png">"#,
        )
        .unwrap();
        fs::write(dir.join("example.com/bad.html"), [0xffu8, 0xfe, 0x00]).unwrap();
        fs::write(dir.join("example.com/img/my pic#1.png"), b"PNG").unwrap();
        fs::write(
            dir.join("index.csv"),
            concat!(
                "url,final_url,status,content_type,fetched_at,bytes,sha256,file,archive_timestamp\n",
                "https://example.com/,https://example.com/,200,text/html,2026-01-01T00:00:00Z,30,a,example.com/index.html,20230101000000\n",
                "https://example.com/bad.html,https://example.com/bad.html,200,text/html,2026-01-01T00:00:00Z,3,b,example.com/bad.html,20230101000000\n",
                "https://example.com/img/my%20pic%231.png,https://example.com/img/my%20pic%231.png,200,image/png,2026-01-01T00:00:00Z,3,c,example.com/img/my pic#1.png,20230101000000\n",
            ),
        )
        .unwrap();

        let s1 = relink_dir(&dir).unwrap();
        assert_eq!(s1.files, 1);
        assert_eq!(s1.rewritten, 1);
        assert_eq!(s1.links_changed, 1);
        assert_eq!(
            fs::read_to_string(dir.join("example.com/index.html")).unwrap(),
            r#"<img src="img/my%20pic%231.png">"#
        );

        let s2 = relink_dir(&dir).unwrap();
        assert_eq!(s2.files, 1);
        assert_eq!(s2.rewritten, 0);
        assert_eq!(s2.links_changed, 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
