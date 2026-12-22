//! Extraction of published role email addresses, social profile links, and company IDs.
//!
//! Only business-published contact channels are extracted. Personal email addresses
//! (anything whose local part is not an explicit role name) are dropped immediately
//! and are never stored, counted, or logged.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use url::Url;

/// Maximum raw HTML length processed per page (2 MiB).
const MAX_HTML_BYTES: usize = 2 * 1024 * 1024;
/// Maximum role email addresses kept per page.
const MAX_ROLE_EMAILS: usize = 5;
/// Maximum social profile links kept per network per page.
const MAX_SOCIAL_PER_NETWORK: usize = 3;
/// Character window before or after a company ID in which its scheme label must appear.
const LABEL_WINDOW_CHARS: usize = 40;
/// Maximum character length of the surrounding context snippet for company IDs.
const EVIDENCE_MAX_CHARS: usize = 80;

/// Role names permitted before `@` (after stripping any trailing `+tag`).
const ROLE_NAMES: &[&str] = &[
    "info",
    "contact",
    "contacts",
    "hello",
    "hi",
    "hey",
    "office",
    "mail",
    "enquiries",
    "enquiry",
    "inquiries",
    "inquiry",
    "sales",
    "support",
    "help",
    "service",
    "services",
    "admin",
    "team",
    "booking",
    "bookings",
    "reservations",
    "reservation",
    "orders",
    "order",
    "press",
    "media",
    "jobs",
    "careers",
    "hr",
    "billing",
    "accounts",
    "finance",
    "marketing",
    "studio",
    "shop",
    "store",
    "webmaster",
    "post",
    "kontakt",
    "contacto",
    "contatto",
    "contato",
    "bestellen",
    "afspraak",
    "boekingen",
    "verkoop",
    "klantenservice",
];

const PLACEHOLDER_DOMAINS: &[&str] = &[
    "example.com",
    "example.org",
    "example.net",
    "example.edu",
    "domain.com",
    "email.com",
];

const ASSET_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "svg", "avif", "ico", "bmp", "tiff", "tif", "pdf", "css",
    "js", "mjs", "json", "xml", "woff", "woff2", "ttf", "eot", "mp4", "mp3", "wav", "zip", "gz",
];

/// A published contact address, social profile URL, or company registration ID.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContactHit {
    /// Hit category: `"role_email"`, `"social"`, or `"company_id"`.
    pub kind: String,
    /// Extracted value: lower-case email, query-stripped social URL, or ID without spaces.
    pub value: String,
    /// `"email"` for role addresses, network name for social links, or scheme name for company IDs.
    pub label: String,
    /// Short surrounding text snippet (at most 80 characters) for company IDs; empty otherwise.
    pub evidence: String,
}

/// Extract role email addresses, social profile links, and labelled company IDs from an HTML page.
///
/// Pages larger than 2 MiB are skipped. Content inside `<script>` and `<style>` elements
/// (as well as HTML comments) is ignored.
pub fn extract(html_text: &str, links: &[String]) -> Vec<ContactHit> {
    if html_text.len() > MAX_HTML_BYTES {
        return Vec::new();
    }

    let cleaned_html = strip_scripts_styles_comments(html_text);
    let mut hrefs = extract_hrefs(&cleaned_html);
    for link in links {
        hrefs.push(link.as_str());
    }

    let visible = visible_text(&cleaned_html);

    let mut out = Vec::new();
    collect_role_emails(&hrefs, &visible, &mut out);
    collect_social_profiles(&hrefs, &mut out);
    let safe_visible = redact_non_role_emails(&visible);
    collect_company_ids(&safe_visible, &mut out);
    out
}

fn strip_scripts_styles_comments(html: &str) -> String {
    static STRIP_RE: OnceLock<Regex> = OnceLock::new();
    let re = STRIP_RE.get_or_init(|| {
        Regex::new(
            r"(?is)<script\b[^>]*>.*?</script>|<script\b[^>]*>.*|<style\b[^>]*>.*?</style>|<style\b[^>]*>.*|<!--.*?-->",
        )
        .unwrap()
    });
    re.replace_all(html, " ").into_owned()
}

fn extract_hrefs(html: &str) -> Vec<&str> {
    static HREF_RE: OnceLock<Regex> = OnceLock::new();
    let re = HREF_RE.get_or_init(|| {
        Regex::new(r#"(?is)\bhref\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#).unwrap()
    });
    re.captures_iter(html)
        .filter_map(|c| c.get(1).or_else(|| c.get(2)).or_else(|| c.get(3)))
        .map(|m| m.as_str().trim())
        .filter(|s| !s.is_empty())
        .collect()
}

fn visible_text(cleaned_html: &str) -> String {
    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    let re = TAG_RE.get_or_init(|| Regex::new(r"(?s)<[^>]+>").unwrap());
    let stripped = re.replace_all(cleaned_html, " ");
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn email_regex() -> &'static Regex {
    static EMAIL_RE: OnceLock<Regex> = OnceLock::new();
    EMAIL_RE
        .get_or_init(|| Regex::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,24}").unwrap())
}

fn redact_non_role_emails(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('@') {
        return std::borrow::Cow::Borrowed(text);
    }
    let re = email_regex();
    let mut out = String::new();
    let mut last = 0;
    for m in re.find_iter(text) {
        if normalize_role_email(m.as_str()).is_none() {
            out.push_str(&text[last..m.start()]);
            out.push(' ');
            last = m.end();
        }
    }
    if last == 0 {
        std::borrow::Cow::Borrowed(text)
    } else {
        out.push_str(&text[last..]);
        std::borrow::Cow::Owned(out.split_whitespace().collect::<Vec<_>>().join(" "))
    }
}

fn collect_role_emails(hrefs: &[&str], visible: &str, out: &mut Vec<ContactHit>) {
    let mut seen = HashSet::new();

    let mut try_add = |candidate: &str| -> bool {
        if seen.len() >= MAX_ROLE_EMAILS {
            return false;
        }
        let Some(email) = normalize_role_email(candidate) else {
            return true;
        };
        if seen.insert(email.clone()) {
            out.push(ContactHit {
                kind: "role_email".to_string(),
                value: email,
                label: "email".to_string(),
                evidence: String::new(),
            });
        }
        seen.len() < MAX_ROLE_EMAILS
    };

    let re = email_regex();
    'hrefs: for &href in hrefs {
        let trimmed = href.trim();
        if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("mailto:") {
            let body = trimmed[7..]
                .split(['?', '#'])
                .next()
                .unwrap_or("")
                .replace("%40", "@")
                .replace("%2B", "+")
                .replace("%2b", "+");
            for part in body.split([',', ';']) {
                for m in re.find_iter(part) {
                    if !try_add(m.as_str()) {
                        break 'hrefs;
                    }
                }
            }
        } else {
            let unescaped = trimmed.replace("&amp;", "&");
            for m in re.find_iter(&unescaped) {
                if !try_add(m.as_str()) {
                    break 'hrefs;
                }
            }
        }
    }

    for m in re.find_iter(visible) {
        if !try_add(m.as_str()) {
            break;
        }
    }
}

fn normalize_role_email(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    let (local, domain) = lower.split_once('@')?;
    if local.is_empty() || local.starts_with('.') || local.ends_with('.') || local.contains("..") {
        return None;
    }

    let role = local.split('+').next().unwrap_or("");
    if !ROLE_NAMES.contains(&role) {
        return None;
    }

    if domain.is_empty()
        || domain.starts_with('.')
        || domain.ends_with('.')
        || domain.starts_with('-')
        || domain.ends_with('-')
        || domain.contains("..")
        || !domain.contains('.')
    {
        return None;
    }
    if PLACEHOLDER_DOMAINS.contains(&domain)
        || domain.contains("yourdomain")
        || domain.ends_with(".example")
        || domain.ends_with(".invalid")
        || domain.ends_with(".localhost")
    {
        return None;
    }

    let tld = domain.rsplit('.').next()?;
    if !(2..=24).contains(&tld.len())
        || !tld.bytes().all(|b| b.is_ascii_alphabetic())
        || ASSET_EXTENSIONS.contains(&tld)
    {
        return None;
    }

    Some(lower)
}

fn collect_social_profiles(hrefs: &[&str], out: &mut Vec<ContactHit>) {
    let mut seen = HashSet::new();
    let mut per_network: HashMap<&'static str, usize> = HashMap::new();

    for &raw in hrefs {
        let cleaned_raw = raw.trim().replace("&amp;", "&");
        let Ok(mut url) = Url::parse(&cleaned_raw) else {
            continue;
        };
        if url.scheme() != "http" && url.scheme() != "https" {
            continue;
        }
        let Some(host) = url.host_str().map(|h| h.to_ascii_lowercase()) else {
            continue;
        };
        url.set_query(None);
        url.set_fragment(None);

        let segments: Vec<&str> = url
            .path_segments()
            .map(|it| it.filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();

        let Some(network) = classify_social(&host, &segments) else {
            continue;
        };

        let count = per_network.entry(network).or_insert(0);
        if *count >= MAX_SOCIAL_PER_NETWORK {
            continue;
        }

        let value = url.to_string();
        let dedup_key = value.trim_end_matches('/').to_ascii_lowercase();
        if seen.insert(dedup_key) {
            *count += 1;
            out.push(ContactHit {
                kind: "social".to_string(),
                value,
                label: network.to_string(),
                evidence: String::new(),
            });
        }
    }
}

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

fn is_pinterest_host(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() >= 2 && (parts[0] == "pinterest" || (parts.len() >= 3 && parts[1] == "pinterest"))
}

fn classify_social(host: &str, segs: &[&str]) -> Option<&'static str> {
    if segs.is_empty() {
        return None;
    }
    let first = segs[0].to_ascii_lowercase();
    let has_seg = |needle: &str| segs.iter().any(|s| s.eq_ignore_ascii_case(needle));

    if host_matches(host, "facebook.com") {
        const SKIP: &[&str] = &[
            "sharer",
            "sharer.php",
            "share.php",
            "share",
            "dialog",
            "plugins",
            "login",
            "login.php",
            "reg",
            "recover",
            "policies",
            "privacy",
            "terms",
            "help",
            "watch",
            "reel",
            "reels",
            "stories",
            "events",
            "marketplace",
            "gaming",
            "hashtag",
            "search",
            "photo",
            "photo.php",
            "video.php",
            "permalink.php",
            "l.php",
            "tr",
        ];
        if SKIP.contains(&first.as_str())
            || has_seg("posts")
            || has_seg("photos")
            || has_seg("videos")
            || has_seg("reel")
            || has_seg("permalink")
        {
            return None;
        }
        return Some("facebook");
    }

    if host_matches(host, "instagram.com") {
        const SKIP: &[&str] = &[
            "p",
            "reel",
            "reels",
            "tv",
            "stories",
            "explore",
            "accounts",
            "about",
            "developer",
            "legal",
            "privacy",
            "terms",
            "direct",
            "share",
            "oauth",
        ];
        if SKIP.contains(&first.as_str()) {
            return None;
        }
        return Some("instagram");
    }

    if host_matches(host, "linkedin.com") {
        if (first == "company" || first == "in")
            && segs.len() >= 2
            && !has_seg("posts")
            && !has_seg("recent-activity")
        {
            return Some("linkedin");
        }
        return None;
    }

    if host_matches(host, "x.com") || host_matches(host, "twitter.com") {
        const SKIP: &[&str] = &[
            "intent",
            "share",
            "i",
            "home",
            "explore",
            "search",
            "hashtag",
            "notifications",
            "messages",
            "settings",
            "compose",
            "login",
            "signup",
            "tos",
            "privacy",
            "about",
            "help",
        ];
        if SKIP.contains(&first.as_str()) || has_seg("status") || has_seg("statuses") {
            return None;
        }
        return Some("x");
    }

    if host_matches(host, "youtube.com") {
        let ok = first.starts_with('@') && first.len() > 1
            || (matches!(first.as_str(), "channel" | "c" | "user") && segs.len() >= 2);
        return ok.then_some("youtube");
    }

    if host_matches(host, "tiktok.com") {
        let ok =
            first.starts_with('@') && first.len() > 1 && !has_seg("video") && !has_seg("photo");
        return ok.then_some("tiktok");
    }

    if is_pinterest_host(host) {
        const SKIP: &[&str] = &[
            "pin", "pin-it", "search", "ideas", "today", "explore", "login", "signup", "settings",
            "business", "about", "_",
        ];
        if SKIP.contains(&first.as_str()) {
            return None;
        }
        return Some("pinterest");
    }

    if host_matches(host, "threads.net") {
        const SKIP: &[&str] = &["intent", "share", "search", "login", "privacy", "terms"];
        if SKIP.contains(&first.as_str()) || has_seg("post") {
            return None;
        }
        return Some("threads");
    }

    if host == "github.com" || host == "www.github.com" {
        const SKIP: &[&str] = &[
            "about",
            "features",
            "enterprise",
            "pricing",
            "login",
            "signup",
            "join",
            "explore",
            "topics",
            "trending",
            "collections",
            "events",
            "sponsors",
            "marketplace",
            "settings",
            "notifications",
            "pulls",
            "issues",
            "codespaces",
            "copilot",
            "security",
            "solutions",
            "resources",
            "customer-stories",
            "readme",
            "git-guides",
            "apps",
            "orgs",
            "users",
            "search",
            "site",
            "contact",
            "team",
        ];
        if segs.len() == 1 && !SKIP.contains(&first.as_str()) {
            return Some("github");
        }
        return None;
    }

    if host == "wa.me" {
        if first == "share" {
            return None;
        }
        return Some("whatsapp");
    }

    if host == "t.me" || host == "www.t.me" {
        const SKIP: &[&str] = &[
            "share",
            "iv",
            "proxy",
            "socks",
            "addstickers",
            "addtheme",
            "setlanguage",
            "confirm",
        ];
        if SKIP.contains(&first.as_str()) {
            return None;
        }
        if segs.len() >= 2
            && segs
                .last()
                .is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        return Some("telegram");
    }

    None
}

struct CompanyScheme {
    label: &'static str,
    value_re: &'static OnceLock<Regex>,
    value_pat: &'static str,
    label_re: Option<(&'static OnceLock<Regex>, &'static str)>,
    validate: fn(&str) -> bool,
}

fn accept_all(_: &str) -> bool {
    true
}

fn validate_vat(stripped: &str) -> bool {
    let body = &stripped[2..];
    (8..=12).contains(&body.len()) && body.bytes().filter(u8::is_ascii_digit).count() >= 5
}

fn validate_abn(stripped: &str) -> bool {
    stripped.len() == 11 && stripped.bytes().all(|b| b.is_ascii_digit())
}

fn validate_siret(stripped: &str) -> bool {
    stripped.len() == 14 && stripped.bytes().all(|b| b.is_ascii_digit())
}

fn validate_siren(stripped: &str) -> bool {
    stripped.len() == 9 && stripped.bytes().all(|b| b.is_ascii_digit())
}

fn collect_company_ids(visible: &str, out: &mut Vec<ContactHit>) {
    static KVK_VAL: OnceLock<Regex> = OnceLock::new();
    static KVK_LBL: OnceLock<Regex> = OnceLock::new();
    static VAT_VAL: OnceLock<Regex> = OnceLock::new();
    static VAT_LBL: OnceLock<Regex> = OnceLock::new();
    static CIN_VAL: OnceLock<Regex> = OnceLock::new();
    static CIN_LBL: OnceLock<Regex> = OnceLock::new();
    static GSTIN_VAL: OnceLock<Regex> = OnceLock::new();
    static GSTIN_LBL: OnceLock<Regex> = OnceLock::new();
    static ABN_VAL: OnceLock<Regex> = OnceLock::new();
    static ABN_LBL: OnceLock<Regex> = OnceLock::new();
    static CH_VAL: OnceLock<Regex> = OnceLock::new();
    static CH_LBL: OnceLock<Regex> = OnceLock::new();
    static HRB_VAL: OnceLock<Regex> = OnceLock::new();
    static SIRET_VAL: OnceLock<Regex> = OnceLock::new();
    static SIRET_LBL: OnceLock<Regex> = OnceLock::new();
    static SIREN_VAL: OnceLock<Regex> = OnceLock::new();
    static SIREN_LBL: OnceLock<Regex> = OnceLock::new();

    let schemes = [
        CompanyScheme {
            label: "KvK",
            value_re: &KVK_VAL,
            value_pat: r"\b\d{8}\b",
            label_re: Some((
                &KVK_LBL,
                r"(?i)(?:^|[^a-z0-9])(?:k\.?v\.?k\.?|kamer\s+van\s+koophandel)(?:$|[^a-z0-9])",
            )),
            validate: accept_all,
        },
        CompanyScheme {
            label: "VAT",
            value_re: &VAT_VAL,
            value_pat: r"\b(?:[A-Z]{2} ?[A-Z0-9]*\d[A-Z0-9]*(?: [A-Z0-9]*\d[A-Z0-9]*)+|[A-Z]{2} ?[A-Z0-9]{8,12})\b",
            label_re: Some((
                &VAT_LBL,
                r"(?i)(?:^|[^a-z0-9])(?:vat|btw|ust-?id-?nr|ust-?id|tva|iva|nif)(?:$|[^a-z0-9])",
            )),
            validate: validate_vat,
        },
        CompanyScheme {
            label: "CIN",
            value_re: &CIN_VAL,
            value_pat: r"\b[LU]\d{5}[A-Z]{2}\d{4}[A-Z]{3}\d{6}\b",
            label_re: Some((
                &CIN_LBL,
                r"(?i)(?:^|[^a-z0-9])(?:cin|corporate\s+identit(?:y|ification)\s+number)(?:$|[^a-z0-9])",
            )),
            validate: accept_all,
        },
        CompanyScheme {
            label: "GSTIN",
            value_re: &GSTIN_VAL,
            value_pat: r"\b\d{2}[A-Z]{5}\d{4}[A-Z]\d[Z][A-Z0-9]\b",
            label_re: Some((
                &GSTIN_LBL,
                r"(?i)(?:^|[^a-z0-9])(?:gstin|gst)(?:$|[^a-z0-9])",
            )),
            validate: accept_all,
        },
        CompanyScheme {
            label: "ABN",
            value_re: &ABN_VAL,
            value_pat: r"\b(?:\d ?){10}\d\b",
            label_re: Some((&ABN_LBL, r"(?i)(?:^|[^a-z0-9])abn(?:$|[^a-z0-9])")),
            validate: validate_abn,
        },
        CompanyScheme {
            label: "CompaniesHouse",
            value_re: &CH_VAL,
            value_pat: r"\b(?:[A-Z]{2}\d{6}|[A-Z]\d{7}|\d{8})\b",
            label_re: Some((
                &CH_LBL,
                r"(?i)(?:^|[^a-z0-9])(?:company\s+(?:number|no\.?)|registered\s+in\s+england)(?:$|[^a-z0-9])",
            )),
            validate: accept_all,
        },
        CompanyScheme {
            label: "HRB",
            value_re: &HRB_VAL,
            value_pat: r"\bHR[AB] ?\d{3,6}\b",
            label_re: None,
            validate: accept_all,
        },
        CompanyScheme {
            label: "SIRET",
            value_re: &SIRET_VAL,
            value_pat: r"\b(?:\d ?){13}\d\b",
            label_re: Some((&SIRET_LBL, r"(?i)(?:^|[^a-z0-9])siret(?:$|[^a-z0-9])")),
            validate: validate_siret,
        },
        CompanyScheme {
            label: "SIREN",
            value_re: &SIREN_VAL,
            value_pat: r"\b(?:\d ?){8}\d\b",
            label_re: Some((&SIREN_LBL, r"(?i)(?:^|[^a-z0-9])siren(?:$|[^a-z0-9])")),
            validate: validate_siren,
        },
    ];

    let mut seen = HashSet::new();

    for scheme in schemes {
        let val_re = scheme
            .value_re
            .get_or_init(|| Regex::new(scheme.value_pat).unwrap());
        let lbl_re = scheme
            .label_re
            .map(|(cell, pat)| cell.get_or_init(|| Regex::new(pat).unwrap()));

        for m in val_re.find_iter(visible) {
            let value: String = m.as_str().chars().filter(|c| !c.is_whitespace()).collect();
            if !(scheme.validate)(&value) {
                continue;
            }
            if let Some(lre) = lbl_re {
                let before = slice_before_chars(visible, m.start(), LABEL_WINDOW_CHARS);
                let after = slice_after_chars(visible, m.end(), LABEL_WINDOW_CHARS);
                if !lre.is_match(before) && !lre.is_match(after) {
                    continue;
                }
            }
            if seen.insert((scheme.label, value.clone())) {
                out.push(ContactHit {
                    kind: "company_id".to_string(),
                    value,
                    label: scheme.label.to_string(),
                    evidence: snippet_around(visible, m.start(), m.end(), EVIDENCE_MAX_CHARS),
                });
            }
        }
    }
}

fn slice_before_chars(s: &str, byte_end: usize, max_chars: usize) -> &str {
    let prefix = &s[..byte_end];
    let start = match prefix.char_indices().rev().nth(max_chars.saturating_sub(1)) {
        Some((idx, _)) if max_chars > 0 => idx,
        _ => 0,
    };
    &s[start..byte_end]
}

fn slice_after_chars(s: &str, byte_start: usize, max_chars: usize) -> &str {
    let suffix = &s[byte_start..];
    let end = match suffix.char_indices().nth(max_chars) {
        Some((idx, _)) => byte_start + idx,
        None => s.len(),
    };
    &s[byte_start..end]
}

fn snippet_around(s: &str, byte_start: usize, byte_end: usize, max_chars: usize) -> String {
    let match_chars = s[byte_start..byte_end].chars().count();
    if match_chars >= max_chars {
        return s[byte_start..byte_end].chars().take(max_chars).collect();
    }
    let budget = max_chars - match_chars;
    let before_chars = s[..byte_start].chars().count();
    let after_chars = s[byte_end..].chars().count();

    let mut take_before = (budget / 2).min(before_chars);
    let mut take_after = (budget - take_before).min(after_chars);
    if take_after < budget - take_before {
        take_before = (budget - take_after).min(before_chars);
    }
    if take_before < budget / 2 {
        take_after = (budget - take_before).min(after_chars);
    }

    let start = if take_before == 0 {
        byte_start
    } else {
        s[..byte_start]
            .char_indices()
            .rev()
            .nth(take_before - 1)
            .map(|(i, _)| i)
            .unwrap_or(0)
    };
    let end = match s[byte_end..].char_indices().nth(take_after) {
        Some((i, _)) => byte_end + i,
        None => s.len(),
    };
    s[start..end].trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_role_addresses_only() {
        let html = r#"
            <p>Reach us at info@x.nl or Sales@x.com.</p>
            <p>Personal: john@x.com and j.smith@x.com and john.info@x.com.</p>
        "#;
        let hits = extract(html, &[]);
        let emails: Vec<&str> = hits
            .iter()
            .filter(|h| h.kind == "role_email")
            .map(|h| h.value.as_str())
            .collect();
        assert_eq!(emails, vec!["info@x.nl", "sales@x.com"]);
        for h in &hits {
            assert_eq!(h.label, "email");
            assert!(!h.value.contains("john@"));
            assert!(!h.evidence.contains("john@"));
        }
    }

    #[test]
    fn ignores_placeholder_and_image_names() {
        let html = r#"
            <p>info@example.com sales@domain.com hello@email.com contact@yourdomain.com</p>
            <img src="logo@2x.png" alt="info@2x.png">
            <a href="mailto:support@realbiz.nl">Support</a>
        "#;
        let hits = extract(html, &[]);
        let emails: Vec<&str> = hits
            .iter()
            .filter(|h| h.kind == "role_email")
            .map(|h| h.value.as_str())
            .collect();
        assert_eq!(emails, vec!["support@realbiz.nl"]);
    }

    #[test]
    fn finds_mailto_and_text() {
        let html = r#"
            <a href="mailto:Info+VIP@X.NL?subject=Quote">Mail</a>
            <p>Or write support@x.nl</p>
        "#;
        let hits = extract(
            html,
            &["https://x.nl/contact?email=office@x.nl".to_string()],
        );
        let emails: Vec<&str> = hits
            .iter()
            .filter(|h| h.kind == "role_email")
            .map(|h| h.value.as_str())
            .collect();
        assert_eq!(emails, vec!["info+vip@x.nl", "office@x.nl", "support@x.nl"]);
    }

    #[test]
    fn social_profiles_not_share_links() {
        let html = r#"
            <a href="https://www.facebook.com/sharer/sharer.php?u=https://example.com">Share</a>
            <a href="https://www.facebook.com/acme?ref=footer#top">FB</a>
            <a href="https://twitter.com/intent/tweet?text=hi">Tweet</a>
            <a href="https://x.com/acme?s=20">X</a>
            <a href="https://www.linkedin.com/company/acme/?trk=1">LI</a>
            <a href="https://www.linkedin.com/shareArticle?url=x">LI Share</a>
            <a href="https://github.com/NDcompany/ShoutingToad">Repo</a>
            <a href="https://github.com/NDcompany?tab=repositories">Org</a>
            <a href="https://wa.me/31612345678?text=hi">WA</a>
            <a href="https://t.me/acmebiz?start=1">TG</a>
        "#;
        let hits = extract(html, &[]);
        let socials: Vec<(&str, &str)> = hits
            .iter()
            .filter(|h| h.kind == "social")
            .map(|h| (h.label.as_str(), h.value.as_str()))
            .collect();
        assert_eq!(
            socials,
            vec![
                ("facebook", "https://www.facebook.com/acme"),
                ("x", "https://x.com/acme"),
                ("linkedin", "https://www.linkedin.com/company/acme/"),
                ("github", "https://github.com/NDcompany"),
                ("whatsapp", "https://wa.me/31612345678"),
                ("telegram", "https://t.me/acmebiz"),
            ]
        );
    }

    #[test]
    fn kvk_and_vat_need_a_label_nearby() {
        let no_label = "<p>Order reference 12345678 and code NL123456789B01.</p>";
        assert!(extract(no_label, &[]).is_empty());

        let too_far = format!("<p>KvK: {} 12345678</p>", "padding ".repeat(8));
        assert!(extract(&too_far, &[]).is_empty());

        let with_labels = "<p>KvK: 12345678 | BTW: NL 123456789 B01</p>";
        let hits = extract(with_labels, &[]);
        let ids: Vec<(&str, &str)> = hits
            .iter()
            .filter(|h| h.kind == "company_id")
            .map(|h| (h.label.as_str(), h.value.as_str()))
            .collect();
        assert_eq!(ids, vec![("KvK", "12345678"), ("VAT", "NL123456789B01")]);
        assert!(hits.iter().all(|h| h.evidence.chars().count() <= 80));
    }

    #[test]
    fn cin_gstin_abn_patterns() {
        let html = r#"
            <p>CIN: L12345MH2020PLC123456</p>
            <p>GSTIN: 27AABCU9603R1ZM</p>
            <p>ABN 51 824 753 556</p>
            <p>Company number: SC123456</p>
            <p>Amtsgericht Berlin HRB 123456</p>
            <p>SIRET 123 456 789 00012</p>
            <p>SIREN 123 456 789</p>
        "#;
        let hits = extract(html, &[]);
        let ids: Vec<(&str, &str)> = hits
            .iter()
            .filter(|h| h.kind == "company_id")
            .map(|h| (h.label.as_str(), h.value.as_str()))
            .collect();
        assert_eq!(
            ids,
            vec![
                ("CIN", "L12345MH2020PLC123456"),
                ("GSTIN", "27AABCU9603R1ZM"),
                ("ABN", "51824753556"),
                ("CompaniesHouse", "SC123456"),
                ("HRB", "HRB123456"),
                ("SIRET", "12345678900012"),
                ("SIREN", "123456789"),
            ]
        );
    }

    #[test]
    fn caps_per_page() {
        let html = r#"
            <p>
                info@a.com contact@a.com sales@a.com support@a.com help@a.com
                billing@a.com jobs@a.com
            </p>
            <a href="https://facebook.com/one">1</a>
            <a href="https://facebook.com/two">2</a>
            <a href="https://facebook.com/three">3</a>
            <a href="https://facebook.com/four">4</a>
            <a href="https://x.com/alpha">x1</a>
        "#;
        let hits = extract(html, &[]);
        let email_count = hits.iter().filter(|h| h.kind == "role_email").count();
        let fb_count = hits
            .iter()
            .filter(|h| h.kind == "social" && h.label == "facebook")
            .count();
        let x_count = hits
            .iter()
            .filter(|h| h.kind == "social" && h.label == "x")
            .count();
        assert_eq!(email_count, 5);
        assert_eq!(fb_count, 3);
        assert_eq!(x_count, 1);
    }

    #[test]
    fn skips_script_and_style_text() {
        let html = r#"
            <head>
                <style>/* info@style.nl https://facebook.com/style KvK 11112222 */</style>
                <script>const e = "sales@script.nl"; const u = "https://x.com/script"; const k = "KvK 33334444";</script>
            </head>
            <body><p>Hello world</p></body>
        "#;
        assert!(extract(html, &[]).is_empty());
    }
}
