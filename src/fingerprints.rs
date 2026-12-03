//! Built-in and user-supplied technology and tracker fingerprinting.

use crate::model::{BusinessInfo, TechHit};
use regex::{Regex, RegexBuilder, RegexSet, RegexSetBuilder};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::OnceLock;

const BUILTIN_TOML: &str = include_str!("../rules/fingerprints.toml");
const BUILTIN_LABEL: &str = "rules/fingerprints.toml";
const EVIDENCE_MAX_BYTES: usize = 80;

fn default_group() -> String {
    "tech".to_string()
}

#[derive(Clone, Deserialize)]
struct RawFile {
    #[serde(default)]
    version: String,
    #[serde(default)]
    fp: Vec<RawEntry>,
}

#[derive(Clone, Deserialize)]
struct RawEntry {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default = "default_group")]
    group: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    html: Vec<String>,
    #[serde(default)]
    header: BTreeMap<String, String>,
    #[serde(default)]
    cookie: Vec<String>,
    #[serde(default)]
    url: Vec<String>,
    #[cfg_attr(not(test), allow(dead_code))]
    #[serde(default)]
    sample: String,
    #[cfg_attr(not(test), allow(dead_code))]
    #[serde(default)]
    sample_header: String,
    #[cfg_attr(not(test), allow(dead_code))]
    #[serde(default)]
    sample_cookie: String,
    #[cfg_attr(not(test), allow(dead_code))]
    #[serde(default)]
    sample_url: String,
}

#[derive(Clone)]
struct CompiledEntry {
    id: String,
    name: String,
    group: String,
    category: String,
    html: Vec<(usize, Regex)>,
    header: Vec<(String, Regex)>,
    cookie: Vec<Regex>,
    url: Vec<Regex>,
}

/// Compiled fingerprint matcher set. Build once per crawl and share across workers.
#[derive(Clone)]
pub struct Fingerprints {
    version: String,
    html_set: RegexSet,
    entries: Vec<CompiledEntry>,
}

impl Fingerprints {
    /// Built-in fingerprints embedded from `rules/fingerprints.toml`.
    pub fn builtin() -> Self {
        static BUILTIN: OnceLock<Fingerprints> = OnceLock::new();
        BUILTIN
            .get_or_init(|| {
                let raw = parse_raw(BUILTIN_TOML, BUILTIN_LABEL)
                    .expect("built-in fingerprints.toml must be valid");
                let tagged: Vec<(RawEntry, &str)> =
                    raw.fp.into_iter().map(|e| (e, BUILTIN_LABEL)).collect();
                compile(&raw.version, tagged).expect("built-in fingerprints must compile")
            })
            .clone()
    }

    /// Built-in fingerprints extended (or overridden by matching `id`) with a TOML file.
    pub fn with_file(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref();
        let file_label = path.display().to_string();
        let extra_toml = std::fs::read_to_string(path)
            .map_err(|e| format!("could not read fingerprints file {file_label}: {e}"))?;
        let builtin = parse_raw(BUILTIN_TOML, BUILTIN_LABEL)?;
        let extra = parse_raw(&extra_toml, &file_label)?;

        let mut merged: Vec<(RawEntry, String)> = builtin
            .fp
            .into_iter()
            .map(|e| (e, BUILTIN_LABEL.to_string()))
            .collect();
        let mut positions: HashMap<String, usize> = merged
            .iter()
            .enumerate()
            .map(|(i, (e, _))| (e.id.clone(), i))
            .collect();

        for entry in extra.fp {
            if let Some(&idx) = positions.get(&entry.id) {
                merged[idx] = (entry, file_label.clone());
            } else {
                let idx = merged.len();
                positions.insert(entry.id.clone(), idx);
                merged.push((entry, file_label.clone()));
            }
        }

        let version = format!("{}+custom", builtin.version);
        let tagged: Vec<(RawEntry, &str)> = merged
            .iter()
            .map(|(e, l)| (e.clone(), l.as_str()))
            .collect();
        compile(&version, tagged)
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// Match `url`, response `headers` and raw `html` against all fingerprints.
    /// Hits are returned in file order, at most one hit per entry.
    pub fn detect(&self, url: &str, headers: &[(String, String)], html: &str) -> Vec<TechHit> {
        let html_matches = if html.is_empty() {
            None
        } else {
            Some(self.html_set.matches(html))
        };
        let cookies: Vec<&str> = headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
            .map(|(_, v)| cookie_name(v))
            .filter(|n| !n.is_empty())
            .collect();

        let mut hits = Vec::new();
        for entry in &self.entries {
            let mut evidence: Option<String> = None;
            let mut version = String::new();

            if let Some(matches) = &html_matches {
                for (idx, re) in &entry.html {
                    if !matches.matched(*idx) {
                        continue;
                    }
                    if evidence.is_some() && re.captures_len() <= 1 {
                        continue;
                    }
                    if let Some(caps) = re.captures(html) {
                        record_match(&caps, &mut evidence, &mut version);
                        if evidence.is_some() && !version.is_empty() {
                            break;
                        }
                    }
                }
            }

            if !(evidence.is_some() && !version.is_empty()) {
                'hdr: for (hdr_name, re) in &entry.header {
                    if evidence.is_some() && re.captures_len() <= 1 {
                        continue;
                    }
                    for (k, v) in headers {
                        if k.eq_ignore_ascii_case(hdr_name) {
                            if let Some(caps) = re.captures(v) {
                                record_match(&caps, &mut evidence, &mut version);
                                if evidence.is_some() && !version.is_empty() {
                                    break 'hdr;
                                }
                            }
                        }
                    }
                }
            }

            if !(evidence.is_some() && !version.is_empty()) && !cookies.is_empty() {
                'cookie: for re in &entry.cookie {
                    if evidence.is_some() && re.captures_len() <= 1 {
                        continue;
                    }
                    for c in &cookies {
                        if let Some(caps) = re.captures(c) {
                            record_match(&caps, &mut evidence, &mut version);
                            if evidence.is_some() && !version.is_empty() {
                                break 'cookie;
                            }
                        }
                    }
                }
            }

            if !(evidence.is_some() && !version.is_empty()) && !url.is_empty() {
                for re in &entry.url {
                    if evidence.is_some() && re.captures_len() <= 1 {
                        continue;
                    }
                    if let Some(caps) = re.captures(url) {
                        record_match(&caps, &mut evidence, &mut version);
                        if evidence.is_some() && !version.is_empty() {
                            break;
                        }
                    }
                }
            }

            if let Some(ev) = evidence {
                hits.push(TechHit {
                    id: entry.id.clone(),
                    name: entry.name.clone(),
                    group: entry.group.clone(),
                    category: entry.category.clone(),
                    version,
                    evidence: ev,
                });
            }
        }
        hits
    }
}

fn parse_raw(toml_str: &str, file_label: &str) -> Result<RawFile, String> {
    toml::from_str::<RawFile>(toml_str)
        .map_err(|e| format!("invalid fingerprints TOML in {file_label}: {e}"))
}

fn build_regex(pattern: &str, id: &str, file_label: &str) -> Result<Regex, String> {
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .map_err(|e| format!("invalid regex in {file_label} for fingerprint '{id}': {e}"))
}

fn compile(version: &str, raw_entries: Vec<(RawEntry, &str)>) -> Result<Fingerprints, String> {
    let mut html_patterns: Vec<String> = Vec::new();
    let mut entries = Vec::with_capacity(raw_entries.len());

    for (raw, file_label) in raw_entries {
        if raw.id.trim().is_empty() {
            return Err(format!("fingerprint entry missing id in {file_label}"));
        }
        let mut html = Vec::with_capacity(raw.html.len());
        for pat in raw.html {
            let re = build_regex(&pat, &raw.id, file_label)?;
            let idx = html_patterns.len();
            html_patterns.push(pat);
            html.push((idx, re));
        }
        let mut header = Vec::with_capacity(raw.header.len());
        for (name, pat) in raw.header {
            let re = build_regex(&pat, &raw.id, file_label)?;
            header.push((name.to_ascii_lowercase(), re));
        }
        let mut cookie = Vec::with_capacity(raw.cookie.len());
        for pat in raw.cookie {
            cookie.push(build_regex(&pat, &raw.id, file_label)?);
        }
        let mut url = Vec::with_capacity(raw.url.len());
        for pat in raw.url {
            url.push(build_regex(&pat, &raw.id, file_label)?);
        }
        let name = if raw.name.is_empty() {
            raw.id.clone()
        } else {
            raw.name
        };
        entries.push(CompiledEntry {
            id: raw.id,
            name,
            group: raw.group,
            category: raw.category,
            html,
            header,
            cookie,
            url,
        });
    }

    let html_set = RegexSetBuilder::new(&html_patterns)
        .case_insensitive(true)
        .build()
        .map_err(|e| format!("could not build fingerprint RegexSet: {e}"))?;

    Ok(Fingerprints {
        version: version.to_string(),
        html_set,
        entries,
    })
}

fn cookie_name(set_cookie: &str) -> &str {
    let pair = set_cookie.split(';').next().unwrap_or(set_cookie);
    pair.split('=').next().unwrap_or(pair).trim()
}

fn record_match(caps: &regex::Captures<'_>, evidence: &mut Option<String>, version: &mut String) {
    if evidence.is_none() {
        let matched = caps.get(0).map_or("", |m| m.as_str());
        *evidence = Some(truncate_evidence(matched));
    }
    if version.is_empty() {
        if let Some(v) = caps.get(1).map(|m| m.as_str()).filter(|s| !s.is_empty()) {
            *version = v.to_string();
        }
    }
}

fn truncate_evidence(s: &str) -> String {
    truncate_bytes(s, EVIDENCE_MAX_BYTES)
}

fn truncate_bytes(s: &str, max_bytes: usize) -> String {
    let mut end = 0;
    for (i, ch) in s.char_indices() {
        let next = i + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    s[..end].to_string()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => s[..idx].to_string(),
        None => s.to_string(),
    }
}

/// Extract business signals (booking, ordering, reviews, maps, messaging, tel links, prices, opening hours).
pub fn business(html: &str, hits: &[TechHit]) -> BusinessInfo {
    static TEL_RE: OnceLock<Regex> = OnceLock::new();
    static STRIP_RE: OnceLock<Regex> = OnceLock::new();
    static PRICE_PRE_RE: OnceLock<Regex> = OnceLock::new();
    static PRICE_RE: OnceLock<Regex> = OnceLock::new();
    static WEEKDAY_RE: OnceLock<Regex> = OnceLock::new();
    static TIME_RANGE_RE: OnceLock<Regex> = OnceLock::new();
    static HOURS_HEADING_RE: OnceLock<Regex> = OnceLock::new();

    let booking_tool = hits
        .iter()
        .find(|h| h.category == "booking")
        .map(|h| h.name.clone())
        .unwrap_or_default();
    let ordering_tool = hits
        .iter()
        .find(|h| h.category == "ordering")
        .map(|h| h.name.clone())
        .unwrap_or_default();
    let review_widget = hits
        .iter()
        .find(|h| h.category == "review")
        .map(|h| h.name.clone())
        .unwrap_or_default();
    let maps = if hits
        .iter()
        .any(|h| h.category == "maps" && !h.id.ends_with("-link"))
    {
        "embed".to_string()
    } else if hits.iter().any(|h| h.category == "maps") {
        "link".to_string()
    } else {
        String::new()
    };
    let messaging = hits
        .iter()
        .filter(|h| h.category == "messaging")
        .map(|h| h.name.as_str())
        .collect::<Vec<_>>()
        .join("; ");

    if html.is_empty() {
        return BusinessInfo {
            booking_tool,
            ordering_tool,
            review_widget,
            maps,
            messaging,
            ..Default::default()
        };
    }

    let tel_re = TEL_RE.get_or_init(|| Regex::new(r#"(?i)href\s*=\s*["']tel:"#).unwrap());
    let tel_links = tel_re.find_iter(html).count();

    let strip_re = STRIP_RE.get_or_init(|| {
        Regex::new(r"(?is)<script\b[^>]*>.*?</script>|<style\b[^>]*>.*?</style>|<noscript\b[^>]*>.*?</noscript>|<!--.*?-->|<[^>]+>")
            .unwrap()
    });
    let stripped = strip_re.replace_all(html, " ");
    let visible = stripped.split_whitespace().collect::<Vec<_>>().join(" ");

    let price_pre_re = PRICE_PRE_RE
        .get_or_init(|| Regex::new(r"(?i)[€$£₹]|rs|inr|eur|usd|gbp|aed|cad|aud|euro").unwrap());
    let mut prices_found = 0;
    let mut price_samples = Vec::new();
    if price_pre_re.is_match(html) {
        let price_re = PRICE_RE.get_or_init(|| {
            Regex::new(
                r"(?:(?:[€$£₹]|\b(?:Rs\.|Rs\b|INR\b|EUR\b|USD\b|GBP\b|AED\b|CAD\b|AUD\b))\s*\d+(?:[.,]\d+)*|\d+(?:[.,]\d+)*\s*(?:[€$£₹]|/-|(?i:euro)\b|(?:EUR|USD)\b))",
            )
            .unwrap()
        });
        for m in price_re.find_iter(&visible) {
            prices_found += 1;
            if price_samples.len() < 3 {
                price_samples.push(truncate_chars(m.as_str().trim(), 30));
            }
        }
    }

    let weekday_re = WEEKDAY_RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:monday|tuesday|wednesday|thursday|friday|saturday|sunday|mon|tue|tues|wed|thu|thur|thurs|fri|sat|sun|maandag|dinsdag|woensdag|donderdag|vrijdag|zaterdag|zondag|ma|di|wo|do|vr|za|zo|montag|dienstag|mittwoch|donnerstag|freitag|samstag|sonntag|mo|mi|fr|sa|so|lundi|mardi|mercredi|jeudi|vendredi|samedi|dimanche|lun|mar|mer|jeu|ven|sam|dim|lunes|martes|mi[eé]rcoles|jueves|viernes|s[aá]bado|domingo|mi[eé]|jue|vie|s[aá]b|dom|luned[iì]|marted[iì]|mercoled[iì]|gioved[iì]|venerd[iì]|sabato|domenica|gio)\b",
        )
        .unwrap()
    });
    let time_range_re = TIME_RANGE_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\b(?:[01]?\d|2[0-3])(?:[:.][0-5]\d|h(?:[0-5]\d)?|\s*(?:am|pm))\b\s*(?:-|–|—|to|tot|bis|à)\s*(?:[01]?\d|2[0-3])(?:[:.][0-5]\d|h(?:[0-5]\d)?|\s*(?:am|pm))?\b|\b(?:[01]?\d|2[0-3])\s+(?:to|tot|bis|à)\s+(?:[01]?\d|2[0-3])\b)",
        )
        .unwrap()
    });
    let hours_heading_re = HOURS_HEADING_RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:opening\s+hours|hours|openingstijden|öffnungszeiten|horaires|horario|orari)\b",
        )
        .unwrap()
    });

    let weekdays: Vec<(usize, usize)> = weekday_re
        .find_iter(&visible)
        .map(|m| (m.start(), m.end()))
        .collect();
    let has_table = !weekdays.is_empty()
        && time_range_re.find_iter(&visible).any(|tm| {
            weekdays.iter().any(|&(ws, we)| {
                let gap = if tm.start() >= we {
                    visible[we..tm.start()].chars().count()
                } else if ws >= tm.end() {
                    visible[tm.end()..ws].chars().count()
                } else {
                    0
                };
                gap <= 60
            })
        });

    let opening_hours = if has_table {
        "table".to_string()
    } else if hours_heading_re.is_match(&visible) {
        "mention".to_string()
    } else {
        String::new()
    };

    BusinessInfo {
        booking_tool,
        ordering_tool,
        review_widget,
        maps,
        messaging,
        tel_links,
        prices_found,
        price_samples,
        opening_hours,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_entry_matches_its_sample() {
        let fp = Fingerprints::builtin();
        let raw = parse_raw(BUILTIN_TOML, BUILTIN_LABEL).unwrap();
        assert!(!raw.fp.is_empty());
        for entry in &raw.fp {
            let has_sample = !entry.sample.is_empty()
                || !entry.sample_header.is_empty()
                || !entry.sample_cookie.is_empty()
                || !entry.sample_url.is_empty();
            assert!(has_sample, "entry '{}' has no sample", entry.id);

            let mut headers = Vec::new();
            if !entry.sample_header.is_empty() {
                let (k, v) = entry
                    .sample_header
                    .split_once(':')
                    .unwrap_or_else(|| panic!("bad sample_header in '{}'", entry.id));
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
            if !entry.sample_cookie.is_empty() {
                headers.push((
                    "set-cookie".to_string(),
                    format!("{}=1; Path=/", entry.sample_cookie),
                ));
            }
            let hits = fp.detect(&entry.sample_url, &headers, &entry.sample);
            assert!(
                hits.iter().any(|h| h.id == entry.id),
                "entry '{}' was not detected by its own sample (got {:?})",
                entry.id,
                hits.iter().map(|h| &h.id).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn ids_are_unique_and_groups_valid() {
        let raw = parse_raw(BUILTIN_TOML, BUILTIN_LABEL).unwrap();
        let mut seen = HashSet::new();
        for entry in &raw.fp {
            assert!(
                seen.insert(entry.id.as_str()),
                "duplicate fingerprint id '{}'",
                entry.id
            );
            assert!(
                matches!(entry.group.as_str(), "tech" | "business" | "hosting"),
                "invalid group '{}' on '{}'",
                entry.group,
                entry.id
            );
            assert!(!entry.name.is_empty(), "empty name on '{}'", entry.id);
            assert!(
                !entry.category.is_empty(),
                "empty category on '{}'",
                entry.id
            );
        }
    }

    #[test]
    fn version_and_evidence() {
        let fp = Fingerprints::builtin();

        let wp_html = format!(
            r#"<meta name="generator" content="WordPress 6.4.2" data-extra="{}">"#,
            "x".repeat(120)
        );
        let hits = fp.detect("https://example.test/", &[], &wp_html);
        let wp = hits.iter().find(|h| h.id == "wordpress").unwrap();
        assert_eq!(wp.version, "6.4.2");
        assert!(wp.evidence.chars().count() <= 80);
        assert!(wp.evidence.len() <= 80);

        let jq_hits = fp.detect(
            "https://example.test/",
            &[],
            r#"<script src="/jquery-3.7.1.min.js"></script>"#,
        );
        let jq = jq_hits.iter().find(|h| h.id == "jquery").unwrap();
        assert_eq!(jq.version, "3.7.1");

        let php_hits = fp.detect(
            "https://example.test/",
            &[("x-powered-by".into(), "PHP/8.2.12".into())],
            "",
        );
        let php = php_hits.iter().find(|h| h.id == "php").unwrap();
        assert_eq!(php.version, "8.2.12");
    }

    #[test]
    fn custom_file_replaces_and_adds() {
        let dir = std::env::temp_dir().join(format!("st-fp-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let custom = dir.join("custom.toml");
        std::fs::write(
            &custom,
            r#"
[[fp]]
id = "wordpress"
name = "Custom WordPress"
group = "tech"
category = "cms"
html = ['/custom-wp/']

[[fp]]
id = "my-custom-tool"
name = "My Custom Tool"
group = "tech"
category = "analytics"
html = ['my-custom-tool\.js']
"#,
        )
        .unwrap();

        let fp = Fingerprints::with_file(&custom).unwrap();
        assert!(fp.version().ends_with("+custom"), "{}", fp.version());
        let hits = fp.detect(
            "https://example.test/",
            &[],
            r#"<script src="/custom-wp/app.js"></script><script src="/my-custom-tool.js"></script>"#,
        );
        let wp = hits.iter().find(|h| h.id == "wordpress").unwrap();
        assert_eq!(wp.name, "Custom WordPress");
        assert!(hits.iter().any(|h| h.id == "my-custom-tool"));
        // Old wordpress pattern no longer triggers since wordpress was replaced
        let old_hits = fp.detect(
            "https://example.test/",
            &[],
            r#"<link href="/wp-content/a.css">"#,
        );
        assert!(!old_hits.iter().any(|h| h.id == "wordpress"));

        let bad = dir.join("bad.toml");
        std::fs::write(
            &bad,
            r#"
[[fp]]
id = "broken-entry"
html = ['[unclosed']
"#,
        )
        .unwrap();
        let err = Fingerprints::with_file(&bad).err().unwrap();
        assert!(err.contains("broken-entry"), "{err}");
        assert!(err.contains("bad.toml"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gtm_standard_snippet_is_detected() {
        let fp = Fingerprints::builtin();
        let snippet = "<script>(function(w,d,s,l,i){w[l]=w[l]||[];w[l].push({'gtm.start':new Date().getTime(),event:'gtm.js'});var f=d.getElementsByTagName(s)[0],j=d.createElement(s),dl=l!='dataLayer'?'&l='+l:'';j.async=true;j.src='https://www.googletagmanager.com/gtm.js?id='+i+dl;f.parentNode.insertBefore(j,f);})(window,document,'script','dataLayer','GTM-ABC123');</script>";
        let hits = fp.detect("https://example.test/", &[], snippet);
        let gtm = hits.iter().find(|h| h.id == "gtm").expect("gtm detected");
        assert_eq!(gtm.evidence, "GTM-ABC123");
    }

    #[test]
    fn business_extractors() {
        let fp = Fingerprints::builtin();
        let html = r#"
            <html><body>
                <a href="https://calendly.com/acme/30min">Book</a>
                <iframe src="https://www.google.com/maps/embed?pb=!1m18"></iframe>
                <a href="tel:+31201234567">Call us</a>
                <a HREF='tel:+31207654321'>Support</a>
                <p>Mon-Fri 9:00 - 17:30</p>
                <p>Haircut from € 45,50 and $1,299.00</p>
                <script>var config = { price: "$5" };</script>
            </body></html>
        "#;
        let hits = fp.detect("https://example.test/", &[], html);
        let info = business(html, &hits);
        assert_eq!(info.booking_tool, "Calendly");
        assert_eq!(info.maps, "embed");
        assert_eq!(info.tel_links, 2);
        assert_eq!(info.prices_found, 2);
        assert_eq!(info.price_samples, vec!["€ 45,50", "$1,299.00"]);
        assert_eq!(info.opening_hours, "table");

        let mention_html =
            "<html><body><h2>Opening hours</h2><p>Call for details.</p></body></html>";
        let mention = business(mention_html, &[]);
        assert_eq!(mention.opening_hours, "mention");

        let empty = business("", &[]);
        assert_eq!(empty, BusinessInfo::default());
    }
}
