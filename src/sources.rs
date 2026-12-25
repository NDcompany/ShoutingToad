//! `check-sources`: are the quotes and numbers in a text really on the pages it links to?
//!
//! For every sentence with a link to another site, the quotes and numbers are looked up on the
//! linked page. "Not found" means a person should look, not that the text is wrong: the figure can
//! sit in a chart, a PDF or a part of the page that needs JavaScript.

use crate::crawler::{self, Config};
use crate::model::{Crawl, Page};
use crate::net::ErrorClass;
use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use url::Url;

#[derive(Clone, Debug, PartialEq)]
pub enum What {
    Quote(String),
    Number(Figure),
}

/// `text` as written; `value` with "million" and the like applied.
#[derive(Clone, Debug, PartialEq)]
pub struct Figure {
    pub text: String,
    value: f64,
    /// Digits after the decimal point, in the unit it was written in.
    decimals: i32,
    scale: f64,
    percent: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Claim {
    pub sentence: String,
    pub what: What,
    /// The links of the sentence. Finding it on one of them is enough.
    pub links: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    Yes,
    /// The source has a more exact figure that rounds to this one.
    Rounded(String),
    No,
    /// Why the page could not be read.
    Unread(String),
}

// ------------------------------------------------------------------ reading a text

const BLOCKS: &str = "p,li,td,th,dd,blockquote,figcaption,h1,h2,h3,h4,h5,h6";
static BLOCK: LazyLock<Selector> = LazyLock::new(|| Selector::parse(BLOCKS).unwrap());
static BODY: LazyLock<Selector> = LazyLock::new(|| Selector::parse("body").unwrap());

static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\d+(?:[,\u{a0}\u{202f}]\d{2,3})*(?:\.\d+)?(\s?%|\s?percent\b|\s?per cent\b|\s?(?:thousand|million|billion|trillion|bn|k|m)\b)?").unwrap()
});
/// "9 to 15%" states 9% as well.
static RANGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(\d[\d,]*(?:\.\d+)?)\s?(?:-|\u{2013}|\u{2014}|to|and)\s?\d[\d,]*(?:\.\d+)?(\s?%|\s?percent\b|\s?per cent\b|\s?(?:thousand|million|billion|trillion|bn|k|m)\b)").unwrap()
});
static QUOTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[\"“„«]([^\"“”„«»]{12,600})[\"”“»]").unwrap());
static GAP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.{3,}|…|\[[^\]]*\]").unwrap());
static MONTH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s?(?:st|nd|rd|th)?\s?(?:of\s)?(?:jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\b").unwrap()
});
static AFTER_MONTH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?\s$").unwrap()
});

fn skip(name: &str) -> bool {
    matches!(
        name,
        "script" | "style" | "noscript" | "template" | "svg" | "nav" | "footer" | "header" | "form"
    )
}

/// The block's own text (not that of a block inside it), with the links and where each one ends.
fn block_text(el: ElementRef, base: Option<&Url>) -> (String, Vec<(usize, String)>) {
    fn walk(
        el: ElementRef,
        base: Option<&Url>,
        text: &mut String,
        links: &mut Vec<(usize, String)>,
    ) {
        for c in el.children() {
            match c.value() {
                Node::Text(t) => text.push_str(t),
                Node::Element(e) => {
                    let Some(child) = ElementRef::wrap(c) else {
                        continue;
                    };
                    if skip(e.name()) || BLOCK.matches(&child) {
                        text.push(' ');
                        continue;
                    }
                    if e.name() == "br" {
                        text.push(' ');
                    }
                    walk(child, base, text, links);
                    if e.name() == "a" {
                        if let Some(u) = e.attr("href").and_then(|h| outside(h, base)) {
                            links.push((text.len(), u));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let (mut text, mut links) = (String::new(), Vec::new());
    walk(el, base, &mut text, &mut links);
    (text, links)
}

/// A link to another site, without its #fragment.
fn outside(href: &str, base: Option<&Url>) -> Option<String> {
    let mut u = match base {
        Some(b) => b.join(href.trim()).ok()?,
        None => Url::parse(href.trim()).ok()?,
    };
    let site = |u: &Url| {
        u.host_str()
            .map(|h| h.trim_start_matches("www.").to_string())
    };
    if !matches!(u.scheme(), "http" | "https") || base.is_some_and(|b| site(b) == site(&u)) {
        return None;
    }
    u.set_fragment(None);
    Some(u.to_string())
}

/// Byte ranges of the sentences. "3.5" and "e.g. this" stay whole.
fn sentences(t: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    let chars: Vec<(usize, char)> = t.char_indices().collect();
    for (n, &(_, c)) in chars.iter().enumerate() {
        if !matches!(c, '.' | '!' | '?') {
            continue;
        }
        let mut m = n + 1;
        while chars
            .get(m)
            .is_some_and(|x| matches!(x.1, '"' | '”' | '»' | '\'' | '’' | ')' | ']'))
        {
            m += 1;
        }
        let gap = chars.get(m).is_some_and(|x| x.1.is_whitespace());
        let next = chars[m.min(chars.len())..]
            .iter()
            .find(|x| !x.1.is_whitespace());
        if gap && next.is_some_and(|x| !x.1.is_lowercase()) {
            out.push(start..chars[m].0);
            start = chars[m].0;
        }
    }
    out.push(start..t.len());
    out
}

fn squeeze(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn figure(m: &regex::Captures) -> Option<Figure> {
    let all = m[0].trim();
    let unit = m.get(1).map_or("", |u| u.as_str()).trim().to_lowercase();
    let digits: String = all
        .chars()
        .take_while(|c| c.is_ascii_digit() || matches!(c, ',' | '.' | '\u{a0}' | '\u{202f}'))
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let scale = match unit.as_str() {
        "thousand" | "k" => 1e3,
        "million" | "m" => 1e6,
        "billion" | "bn" => 1e9,
        "trillion" => 1e12,
        _ => 1.0,
    };
    Some(Figure {
        text: all.to_string(),
        value: digits.parse::<f64>().ok()? * scale,
        decimals: digits.split_once('.').map_or(0, |(_, d)| d.len() as i32),
        scale,
        percent: unit == "%" || unit.starts_with("per"),
    })
}

/// The numbers of a sentence worth checking: no years, days of a month, "2 ways" or "GPT-4".
fn figures(s: &str) -> Vec<Figure> {
    let mut out: Vec<Figure> = Vec::new();
    for m in NUMBER.captures_iter(s) {
        let r = m.get(0).unwrap();
        let (before, after) = (&s[..r.start()], &s[r.end()..]);
        // Part of a word, a version, a range of dates or an address: "H2", "1.4.1", "GPT-4".
        if before
            .ends_with(|c: char| c.is_alphanumeric() || matches!(c, '.' | '-' | '/' | '#' | '_'))
            && !before.ends_with("US")
            || after.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '/'))
            || after
                .strip_prefix('.')
                .is_some_and(|a| a.starts_with(|c: char| c.is_ascii_digit()))
        {
            continue;
        }
        let Some(f) = figure(&m) else { continue };
        let money = before.trim_end().ends_with(['$', '€', '£', '₹', '¥']);
        let bare = !f.percent && !money && f.scale == 1.0 && f.decimals == 0;
        let year = f.text.len() == 4 && (1900.0..2100.0).contains(&f.value);
        let day = f.value <= 31.0 && (MONTH.is_match(after) || AFTER_MONTH.is_match(before));
        if f.value == 0.0 || bare && (f.value < 10.0 || year || day) {
            continue;
        }
        if !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

/// Every quote and number in a sentence that links to another site. When the linked sentence
/// states nothing ("Source: the 2026 report."), the sentence before it is checked, also on the
/// links of the sentence before that one.
pub fn claims(html: &str, base: Option<&Url>) -> Vec<Claim> {
    let doc = Html::parse_document(&crate::parse::cap_nesting(html));
    let mut out: Vec<Claim> = Vec::new();
    for el in doc.select(&BLOCK) {
        if el
            .ancestors()
            .any(|a| a.value().as_element().is_some_and(|e| skip(e.name())))
        {
            continue;
        }
        let (text, links) = block_text(el, base);
        if links.is_empty() {
            continue;
        }
        let parts = sentences(&text);
        // The sentence before, when it has no link, with the links of the one before that.
        let mut before: Option<(&str, Vec<String>)> = None;
        let mut last: Vec<String> = Vec::new();
        for r in parts {
            let s = &text[r.clone()];
            let mine: Vec<String> = links
                .iter()
                .filter(|(at, _)| *at > r.start && *at <= r.end)
                .map(|(_, u)| u.clone())
                .collect();
            if !mine.is_empty() {
                let mut found = stated(s);
                let mut from = s;
                let mut sources = mine.clone();
                if found.is_empty() {
                    if let Some((b, earlier)) = before.take() {
                        (found, from) = (stated(b), b);
                        // Between two links, either can be its source.
                        sources.extend(earlier.into_iter().filter(|u| !mine.contains(u)));
                    }
                }
                for what in found {
                    let c = Claim {
                        sentence: squeeze(from),
                        what,
                        links: sources.clone(),
                    };
                    if !out.contains(&c) {
                        out.push(c);
                    }
                }
                before = None; // it had its own source
                last = mine;
            } else {
                before = Some((s, std::mem::take(&mut last)));
            }
        }
    }
    out
}

fn stated(s: &str) -> Vec<What> {
    let mut rest = s.to_string();
    let mut out = Vec::new();
    for q in QUOTE.captures_iter(s) {
        // Three words or more: shorter ones are names and scare quotes.
        if words(&q[1]).split(' ').count() >= 3 {
            out.push(What::Quote(squeeze(&q[1])));
            rest = rest.replace(&q[0], " ");
        }
    }
    out.extend(figures(&rest).into_iter().map(What::Number));
    out
}

// ------------------------------------------------------------------ looking it up

/// Lower-case words only, so quote marks, dashes and markup inside a sentence make no difference.
fn words(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !matches!(c, '\'' | '’' | '\u{ad}') && !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out.trim().to_string()
}

/// Text as a reader sees it: "<td>40</td><td>50</td>" is "40 50", "Mc<b>Donald</b>" is one word.
fn visible(el: ElementRef, text: &mut String) {
    for c in el.children() {
        match c.value() {
            Node::Text(t) => text.push_str(t),
            Node::Element(e) => {
                let Some(child) = ElementRef::wrap(c) else {
                    continue;
                };
                if matches!(e.name(), "script" | "style" | "noscript" | "template") {
                    continue;
                }
                let inline = matches!(
                    e.name(),
                    "a" | "b"
                        | "i"
                        | "em"
                        | "strong"
                        | "span"
                        | "mark"
                        | "u"
                        | "sup"
                        | "sub"
                        | "small"
                        | "abbr"
                );
                if !inline {
                    text.push(' ');
                }
                visible(child, text);
                if !inline {
                    text.push(' ');
                }
            }
            _ => {}
        }
    }
}

/// What a source page says, ready to look things up in.
pub struct Source {
    words: String,
    figures: Vec<Figure>,
}

impl Source {
    pub fn new(html: &str) -> Source {
        let doc = Html::parse_document(&crate::parse::cap_nesting(html));
        let mut text = String::new();
        if let Some(b) = doc.select(&BODY).next() {
            visible(b, &mut text);
        }
        Source {
            words: format!(" {} ", words(&text)),
            figures: NUMBER
                .captures_iter(&text)
                .filter_map(|m| figure(&m))
                .chain(
                    RANGE
                        .captures_iter(&text)
                        .filter_map(|m| figure(&NUMBER.captures(&format!("{}{}", &m[1], &m[2]))?)),
                )
                .collect(),
        }
    }

    /// A page that builds itself with JavaScript has next to nothing in its HTML.
    fn empty(&self) -> bool {
        self.words.len() < 200
    }

    pub fn look(&self, w: &What) -> Found {
        match w {
            What::Quote(q) => {
                // "It was […] good": each part must be there.
                let mut parts = GAP.split(q).map(words).filter(|p| !p.is_empty());
                if parts.all(|p| self.words.contains(&format!(" {p} "))) {
                    Found::Yes
                } else {
                    Found::No
                }
            }
            What::Number(f) => {
                let same_kind = |s: &&Figure| !f.percent || s.percent;
                let close = |a: f64, b: f64| (a - b).abs() <= a.abs().max(1.0) * 1e-9;
                let mut all = self.figures.iter().filter(same_kind);
                if all.any(|s| close(s.value, f.value)) {
                    return Found::Yes;
                }
                // 39.9% written as 40%, 1,482,000 as 1.5 million, 1,234 as 1,200.
                let step = f.scale * 10f64.powi(-f.decimals);
                let whole = f.scale == 1.0 && f.decimals == 0 && !f.percent;
                let (step, near) = if whole {
                    let t = f.value.to_string();
                    let zeros = t.len() - t.trim_end_matches('0').len();
                    // 100 is not a rounded 90.
                    (10f64.powi(zeros as i32), 0.04)
                } else {
                    (step, 0.1)
                };
                self.figures
                    .iter()
                    .filter(same_kind)
                    // Only a figure close in size can be the unrounded one.
                    .find(|s| {
                        (s.value - f.value).abs() <= step / 2.0 * 1.000001
                            && (s.value - f.value).abs() <= f.value * near
                    })
                    .map_or(Found::No, |s| Found::Rounded(s.text.clone()))
            }
        }
    }
}

// ------------------------------------------------------------------ the command

#[derive(Clone, Debug)]
pub struct Row {
    pub page: String,
    pub claim: Claim,
    pub source: String,
    pub result: Found,
}

fn fetch(urls: Vec<String>, timeout: u64) -> Result<Vec<Page>, String> {
    let mut pages = fetch_once(urls.clone(), timeout)?;
    // A link that redirects to another site: the crawler only checks that the page is there,
    // so read it in a second round.
    let moved: Vec<String> = {
        let by_url: HashMap<&str, &Page> = pages.iter().map(|p| (p.url.as_str(), p)).collect();
        let mut seen = HashSet::new();
        urls.iter()
            .filter_map(|u| end(&by_url, u).filter(|p| p.url != *u))
            .filter(|p| p.status == 200 && p.custom_extract.is_empty())
            .filter(|p| p.content_type.to_ascii_lowercase().contains("html"))
            .map(|p| p.url.clone())
            .filter(|u| seen.insert(u.clone()))
            .collect()
    };
    for p in fetch_once(moved, timeout)? {
        match pages.iter_mut().find(|o| o.url == p.url) {
            Some(o) => *o = p,
            None => pages.push(p),
        }
    }
    Ok(pages)
}

fn fetch_once(urls: Vec<String>, timeout: u64) -> Result<Vec<Page>, String> {
    if urls.is_empty() {
        return Ok(Vec::new());
    }
    let cfg = Config {
        check_external: false,
        check_resources: false,
        ai_bots: false,
        crawl_sitemaps: false,
        tech: false,
        delay_ms: 500,
        timeout_secs: timeout,
        // Hands over the whole HTML of each page.
        custom_extract: "(?s).+".into(),
        extract_max: 1,
        ..Config::default()
    };
    let mut crawl = Crawl::default();
    let handle = crawler::start(urls, true, cfg)?;
    crate::cli::collect_events(handle, &mut crawl, true, |_| Ok(true))?;
    Ok(crawl.pages)
}

/// The page a URL ends on, after redirects.
fn end<'a>(pages: &HashMap<&str, &'a Page>, url: &str) -> Option<&'a Page> {
    let mut p = *pages.get(url)?;
    for _ in 0..10 {
        match p.redirect_to.as_deref().and_then(|t| pages.get(t)) {
            Some(n) => p = n,
            None => break,
        }
    }
    Some(p)
}

fn unread(p: Option<&Page>) -> Option<String> {
    let Some(p) = p else {
        return Some("not fetched".into());
    };
    if p.blocked_by_robots {
        Some("its robots.txt does not allow it".into())
    } else if p.error_class == Some(ErrorClass::BotCheck) {
        Some("it answers with a bot check".into())
    } else if p.status == 0 {
        Some(p.status_text.clone())
    } else if p.status != 200 {
        Some(format!("HTTP {}", p.status))
    } else if p.custom_extract.is_empty() {
        Some(format!("not a web page ({})", p.content_type))
    } else {
        None
    }
}

/// Looks up each claim on the pages it links to. The best answer of several links wins.
pub fn check(texts: &[(String, Vec<Claim>)], timeout: u64) -> Result<Vec<Row>, String> {
    let norm =
        |u: &str| crawler::normalize_url(u).map_or_else(|_| u.to_string(), |u| u.to_string());
    let mut urls: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for l in texts.iter().flat_map(|t| &t.1).flat_map(|c| &c.links) {
        let u = norm(l);
        if seen.insert(u.clone()) {
            urls.push(u);
        }
    }
    let pages = fetch(urls, timeout)?;
    let by_url: HashMap<&str, &Page> = pages.iter().map(|p| (p.url.as_str(), p)).collect();
    let mut read: HashMap<&str, Source> = HashMap::new();
    let mut rows = Vec::new();
    for (page, list) in texts {
        for c in list {
            let mut best: Option<(u8, String, Found)> = None;
            for l in &c.links {
                let p = end(&by_url, &norm(l));
                let result = match (unread(p), p) {
                    (None, Some(p)) => {
                        let s = read
                            .entry(p.url.as_str())
                            .or_insert_with(|| Source::new(&p.custom_extract[0]));
                        match s.look(&c.what) {
                            Found::No if p.status_text.ends_with(crate::backend::INCOMPLETE) => {
                                Found::Unread("its download broke off".into())
                            }
                            Found::No if s.empty() => {
                                Found::Unread("almost no text without JavaScript".into())
                            }
                            r => r,
                        }
                    }
                    (why, _) => Found::Unread(why.unwrap_or_default()),
                };
                let rank = match result {
                    Found::Yes => 3,
                    Found::Rounded(_) => 2,
                    // One unread link of two: it may be on that one.
                    Found::Unread(_) => 1,
                    Found::No => 0,
                };
                if best.as_ref().is_none_or(|b| rank > b.0) {
                    best = Some((rank, l.clone(), result));
                }
            }
            if let Some((_, source, result)) = best {
                rows.push(Row {
                    page: page.clone(),
                    claim: c.clone(),
                    source,
                    result,
                });
            }
        }
    }
    Ok(rows)
}

pub fn cli(args: &[String]) -> Result<i32, String> {
    let (mut out, mut timeout, mut inputs) = (
        PathBuf::from("source_check.csv"),
        20u64,
        Vec::<String>::new(),
    );
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        let mut val = || {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{a} needs a value"))
        };
        match a.as_str() {
            "--out" => out = val()?.into(),
            "--timeout" => timeout = val()?.parse().map_err(|_| "--timeout needs a number")?,
            s if s.starts_with('-') => {
                return Err(format!("unknown option '{s}' for check-sources"))
            }
            s => inputs.push(s.to_string()),
        }
    }
    if inputs.is_empty() {
        return Err("check-sources needs a page address or an HTML file".into());
    }
    let (files, urls): (Vec<_>, Vec<_>) = inputs.into_iter().partition(|i| Path::new(i).is_file());
    let mut texts = Vec::new();
    for f in files {
        let html = std::fs::read(&f).map_err(|e| format!("could not read {f}: {e}"))?;
        texts.push((f, claims(&crate::parse::decode_body(&html, ""), None)));
    }
    let urls: Vec<String> = urls
        .iter()
        .map(|u| crawler::normalize_url(u).map(|u| u.to_string()))
        .collect::<Result<_, _>>()?;
    let pages = fetch(urls.clone(), timeout)?;
    let by_url: HashMap<&str, &Page> = pages.iter().map(|p| (p.url.as_str(), p)).collect();
    for u in urls {
        let p = end(&by_url, &u);
        if let Some(why) = unread(p) {
            return Err(format!("could not read {u}: {why}"));
        }
        let p = p.unwrap();
        texts.push((
            u,
            claims(&p.custom_extract[0], Url::parse(&p.url).ok().as_ref()),
        ));
    }
    let rows = check(&texts, timeout)?;
    std::fs::write(&out, crate::report::sources_csv(&rows))
        .map_err(|e| format!("could not write {}: {e}", out.display()))?;
    let count = |f: fn(&Found) -> bool| rows.iter().filter(|r| f(&r.result)).count();
    println!(
        "{} quotes and numbers next to a link: {} found on the linked page, {} rounded, {} not found, {} on pages that could not be read",
        rows.len(),
        count(|f| *f == Found::Yes),
        count(|f| matches!(f, Found::Rounded(_))),
        count(|f| *f == Found::No),
        count(|f| matches!(f, Found::Unread(_)))
    );
    for r in rows.iter().filter(|r| r.result == Found::No).take(20) {
        println!("  look at: {} ({})", r.what(), r.source);
    }
    println!("All of them: {}", out.display());
    Ok(0)
}

impl Row {
    pub fn what(&self) -> String {
        match &self.claim.what {
            What::Quote(q) => format!("\"{q}\""),
            What::Number(f) => f.text.clone(),
        }
    }

    pub fn answer(&self) -> String {
        match &self.result {
            Found::Yes => "Found".into(),
            Found::Rounded(s) => format!("Rounded (the page says {s})"),
            Found::No => "Not found".into(),
            Found::Unread(w) => format!("Page not read: {w}"),
        }
    }
}
