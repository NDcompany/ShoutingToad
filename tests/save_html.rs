//! `--save-html` and `reextract`: pages kept raw and gzipped, indexed, and re-read offline.

mod support;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use support::*;

fn run(args: &[&str]) -> (i32, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_shouting-toad"))
        .args(args)
        .output()
        .expect("binary runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    (o.status.code().unwrap_or(-1), text)
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("st-save-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn page(title: &str, links: &str) -> String {
    format!("<!doctype html><html><head><title>{title}</title></head><body><h1>{title}</h1>{links} toad toad</body></html>")
}

/// index.csv rows (header skipped), split on commas: the fixture has no commas in its cells.
fn index(dir: &Path) -> Vec<Vec<String>> {
    std::fs::read_to_string(dir.join("index.csv"))
        .unwrap()
        .lines()
        .skip(1)
        .map(|l| l.split(',').map(String::from).collect())
        .collect()
}

fn gunzip(path: &Path) -> String {
    let mut s = String::new();
    flate2::read::GzDecoder::new(std::fs::File::open(path).unwrap())
        .read_to_string(&mut s)
        .unwrap();
    s
}

fn site() -> Site {
    let mut s = Site::new();
    let links = r#"<a href="/about">About</a> <a href="/big">Big</a> <a href="/secret">Secret</a> <a href="/data.json">Data</a> <a href="/old">Old</a>"#;
    s.insert(
        "/".into(),
        Route::new(200, "text/html; charset=utf-8", page("Home toad", links)),
    );
    // Served gzipped: the kept copy must be the decompressed HTML.
    s.insert(
        "/about".into(),
        Route::new(200, "text/html", page("About toad", "")).gzip(true),
    );
    s.insert(
        "/big".into(),
        Route::new(200, "text/html", page(&"x".repeat(3000), "")),
    );
    s.insert(
        "/secret".into(),
        Route::new(200, "text/html", page("Secret toad", "")),
    );
    s.insert(
        "/data.json".into(),
        Route::new(200, "application/json", "{\"toad\":1}"),
    );
    s.insert(
        "/old".into(),
        Route::new(301, "", "").header("Location", "/about"),
    );
    s.insert(
        "/robots.txt".into(),
        Route::new(200, "text/plain", "User-agent: *\nDisallow: /secret\n"),
    );
    s
}

const QUIET: [&str; 4] = ["--no-ai-bots", "--no-sitemaps", "--no-external", "--quiet"];

#[test]
fn crawl_keeps_html_pages_and_reextract_reads_them() {
    let srv = Server::start(|_, _, _| site());
    let dir = tmp("crawl");
    let html = dir.join("html");
    let url = srv.url("/");
    let mut args = vec![
        "crawl",
        &url,
        "--out",
        dir.to_str().unwrap(),
        "--save-html",
        html.to_str().unwrap(),
        "--save-html-max-kb",
        "2",
    ];
    args.extend(QUIET);
    let (code, out) = run(&args);
    assert_eq!(code, 0, "{out}");

    let rows = index(&html);
    let finals: Vec<&str> = rows.iter().map(|r| r[1].as_str()).collect();
    assert!(finals.contains(&srv.url("/").as_str()), "{finals:?}");
    assert!(finals.contains(&srv.url("/about").as_str()), "{finals:?}");
    // Over the cap, robots-disallowed, not HTML, a redirect: none kept.
    for path in ["/big", "/secret", "/data.json", "/old", "/robots.txt"] {
        assert!(
            !finals.contains(&srv.url(path).as_str()),
            "{path} kept: {finals:?}"
        );
    }
    let about = rows.iter().find(|r| r[1] == srv.url("/about")).unwrap();
    // url is where the chain started: the crawler reached /about through a link, so itself
    // (or /old, if the redirect got there first).
    assert!(
        about[0] == srv.url("/about") || about[0] == srv.url("/old"),
        "{about:?}"
    );
    assert_eq!(about[2], "200");
    assert!(about[4].ends_with('Z'), "fetched_at in UTC: {about:?}");
    let body = gunzip(&html.join(&about[7]));
    assert_eq!(body, page("About toad", ""));
    assert_eq!(about[5], body.len().to_string());
    assert_eq!(about[6].len(), 64);
    assert!(
        about[7].starts_with(&about[7][3..5]),
        "file under its hash prefix: {}",
        about[7]
    );

    let csv = dir.join("titles.csv");
    let (code, out) = run(&[
        "reextract",
        html.to_str().unwrap(),
        "--extract",
        "<title>(.*?)</title>",
        "--search",
        "toad",
        "--out",
        csv.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{out}");
    let text = std::fs::read_to_string(&csv).unwrap();
    let mut lines = text.lines();
    assert_eq!(
        lines.next(),
        Some("url,final_url,status,fetched_at,search_hits,extract_count,extract")
    );
    let about_line = text
        .lines()
        .find(|l| l.contains("About toad"))
        .expect(&text);
    // "toad" in the title, the h1 and twice in the body.
    assert!(about_line.ends_with(",4,1,About toad"), "{about_line}");
    assert_eq!(text.lines().count(), 1 + rows.len());
}

#[test]
fn list_mode_records_where_a_redirect_chain_started() {
    let srv = Server::start(|_, _, _| site());
    let dir = tmp("list");
    let html = dir.join("html");
    let list = dir.join("urls.txt");
    std::fs::write(&list, format!("{}\n", srv.url("/old"))).unwrap();
    let mut args = vec![
        "list",
        list.to_str().unwrap(),
        "--out",
        dir.to_str().unwrap(),
        "--save-html",
        html.to_str().unwrap(),
    ];
    args.extend(QUIET);
    let (code, out) = run(&args);
    assert_eq!(code, 0, "{out}");
    let rows = index(&html);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0][0], srv.url("/old"));
    assert_eq!(rows[0][1], srv.url("/about"));

    // A second run into the same folder appends; reextract reports each page once.
    let (code, out) = run(&args);
    assert_eq!(code, 0, "{out}");
    assert_eq!(index(&html).len(), 2);
    let csv = dir.join("out.csv");
    let (code, out) = run(&[
        "reextract",
        html.to_str().unwrap(),
        "--extract",
        "<h1>(.*?)</h1>",
        "--out",
        csv.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{out}");
    let text = std::fs::read_to_string(&csv).unwrap();
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(
        text.lines().nth(1).unwrap().ends_with(",,1,About toad"),
        "{text}"
    );
}

#[test]
fn reextract_needs_a_regex_and_a_folder() {
    let dir = tmp("args");
    let out = dir.join("x.csv");
    let (code, text) = run(&[
        "reextract",
        dir.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
    ]);
    assert_eq!(code, 1);
    assert!(text.contains("--extract"), "{text}");
    let (code, text) = run(&[
        "reextract",
        dir.to_str().unwrap(),
        "--extract",
        "a",
        "--out",
        out.to_str().unwrap(),
    ]);
    assert_eq!(code, 1);
    assert!(text.contains("index.csv"), "{text}");
}
