//! The `shouting-toad` binary end to end: exit codes, report files and saved crawls.

mod support;

use shouting_toad::checks::catalogue;
use shouting_toad::model::{Crawl, Page, Source};
use std::path::PathBuf;
use std::process::Command;
use support::*;

const FILES: [&str; 9] = [
    "report.html",
    "issues.csv",
    "issue_urls.csv",
    "internal.csv",
    "inlinks.csv",
    "outlinks.csv",
    "images.csv",
    "redirects.csv",
    "crawl.shoutingtoad",
];

fn out_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("st-e2e-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn run(args: &[&str]) -> (i32, String, String) {
    run_env(args, &[])
}

fn run_env(args: &[&str], env: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_shouting-toad"));
    cmd.args(args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let o = cmd.output().expect("binary runs");
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

/// Three mutually linked pages with robots.txt and a sitemap: nothing to report but plain HTTP.
fn clean_site(b: &str) -> Site {
    let nav = r#"<nav><a href="/">Toad Shop home page</a> <a href="/about">About the Toad Shop</a> <a href="/contact">Contact the Toad Shop</a></nav>"#;
    let mut s = Site::new();
    for (path, topic) in [
        ("/", "Toad Shop home"),
        ("/about", "About our pond shop"),
        ("/contact", "Contact our pond team"),
    ] {
        s.insert(
            path.into(),
            Doc::good(b, path, topic).drop("<nav").body(nav).route(),
        );
    }
    s.insert(
        "/robots.txt".into(),
        Route::new(
            200,
            "text/plain",
            format!("User-agent: *\nAllow: /\nSitemap: {b}/sitemap.xml\n"),
        ),
    );
    s.insert("/sitemap.xml".into(), Route::new(200, "application/xml", format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9"><url><loc>{b}/</loc><lastmod>2026-11-01</lastmod></url><url><loc>{b}/about</loc></url><url><loc>{b}/contact</loc></url></urlset>"#)));
    s
}

#[test]
fn broken_site_fails_the_build_and_writes_every_report() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        s.insert(
            "/".into(),
            Doc::good(b, "/", "Broken home")
                .drop("<title")
                .body(r#"<a href="/missing">Missing toad page</a>"#)
                .route(),
        );
        s
    });
    let dir = out_dir("broken");
    let url = srv.url("/");
    let (code, stdout, stderr) = run(&[
        "crawl",
        &url,
        "--out",
        dir.to_str().unwrap(),
        "--fail-on",
        "high",
        "--quiet",
    ]);
    assert_eq!(
        code, 2,
        "--fail-on high must fail on a broken site\n{stdout}\n{stderr}"
    );
    assert!(stdout.contains("Health score"), "{stdout}");
    for f in FILES {
        let meta = std::fs::metadata(dir.join(f)).unwrap_or_else(|_| panic!("{f} was not written"));
        assert!(meta.len() > 0, "{f} is empty");
    }
    let crawl = Crawl::load(&dir.join("crawl.shoutingtoad")).expect("saved crawl reloads");
    assert!(crawl.pages.iter().any(|p| p.url == url && p.status == 200));
    assert!(crawl
        .pages
        .iter()
        .any(|p| p.url == srv.url("/missing") && p.status == 404));
    let issues = std::fs::read_to_string(dir.join("issues.csv")).unwrap();
    assert!(
        issues.contains("titles.missing") && issues.contains("response.internal_404"),
        "{issues}"
    );
    let urls = std::fs::read_to_string(dir.join("issue_urls.csv")).unwrap();
    assert!(
        urls.lines()
            .any(|l| l.starts_with("response.internal_404,") && l.ends_with(&srv.url("/missing"))),
        "{urls}"
    );
    let report = std::fs::read_to_string(dir.join("report.html")).unwrap();
    assert!(
        report.contains("Page Titles") && report.contains(&srv.url("/missing")),
        "report.html lists the findings"
    );

    let (code, ..) = run(&[
        "crawl",
        &url,
        "--out",
        dir.to_str().unwrap(),
        "--fail-on-check",
        "titles.missing",
        "--quiet",
    ]);
    assert_eq!(code, 2, "--fail-on-check fails when the check fires");
    let (code, ..) = run(&[
        "crawl",
        &url,
        "--out",
        dir.to_str().unwrap(),
        "--fail-on-check",
        "no.such.check",
        "--quiet",
    ]);
    assert_eq!(code, 1, "unknown check ids are an error");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn clean_site_passes_and_reports_nothing_but_plain_http() {
    let srv = Server::start(|b, _, _| clean_site(b));
    let dir = out_dir("clean");
    let url = srv.url("/");
    let (code, stdout, stderr) = run(&[
        "crawl",
        &url,
        "--out",
        dir.to_str().unwrap(),
        "--fail-on-check",
        "titles.missing",
        "--fail-on-check",
        "response.internal_404",
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let crawl = Crawl::load(&dir.join("crawl.shoutingtoad")).expect("saved crawl reloads");
    let a = Audited::new(crawl, &srv.base);
    for path in ["/", "/about", "/contact"] {
        a.expect(
            a.find(path).is_some_and(|p| p.status == 200),
            &format!("{path} crawled"),
        );
        a.only(path, &["security.http_url", "performance.no_http2"]);
    }
    a.expect(
        a.triggered()
            .iter()
            .all(|id| id == "security.http_url" || id == "performance.no_http2"),
        &format!("clean site triggered {:?}", a.triggered()),
    );
    a.finish();

    // security.http_url is a High issue, so --fail-on high always fails a plain-HTTP site.
    let (code, ..) = run(&[
        "crawl",
        &url,
        "--out",
        dir.to_str().unwrap(),
        "--fail-on",
        "high",
        "--quiet",
    ]);
    assert_eq!(code, 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn list_command_and_misc_commands() {
    let srv = Server::start(|b, _, _| clean_site(b));
    let dir = out_dir("list");
    std::fs::create_dir_all(&dir).unwrap();
    let list = dir.join("urls.txt");
    std::fs::write(&list, format!("# comment\n{}\n\n", srv.url("/about"))).unwrap();
    let out = dir.join("out");
    let (code, stdout, stderr) = run(&[
        "list",
        list.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let crawl = Crawl::load(&out.join("crawl.shoutingtoad")).unwrap();
    assert!(crawl.pages.iter().any(|p| p.url == srv.url("/about")));
    assert!(!srv.requested("/contact"), "list mode follows no links");

    let (code, stdout, _) = run(&["checks"]);
    assert_eq!(code, 0);
    assert_eq!(stdout.lines().count(), catalogue().len() + 1);
    assert!(stdout.contains("titles.missing"));
    let (code, stdout, _) = run(&["--version"]);
    assert!(code == 0 && stdout.contains(env!("CARGO_PKG_VERSION")));
    assert_eq!(run(&["crawl"]).0, 1, "crawl without a URL is an error");
    assert_eq!(
        run(&["crawl", &srv.url("/"), "--bogus"]).0,
        1,
        "unknown options are an error"
    );
    assert_eq!(run(&["frobnicate"]).0, 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn max_local_errors_exits_3() {
    use shouting_toad::net::{classify, ErrorClass};

    let bad = "http://127.0.0.1:0/";
    let probe = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .unwrap()
        .get(bad)
        .send();
    let class = probe.err().map(|e| classify(&e));
    if class != Some(ErrorClass::LocalIo) {
        eprintln!("note: {bad} classified as {class:?} on this OS, skipping");
        return;
    }

    let srv = Server::start(|b, _, _| clean_site(b));
    let dir = out_dir("max_local_errors");
    std::fs::create_dir_all(&dir).unwrap();
    let list = dir.join("urls.txt");
    std::fs::write(&list, format!("{bad}\n{}\n", srv.url("/about"))).unwrap();

    let out_fail = dir.join("out_fail");
    let (code, stdout, stderr) = run(&[
        "list",
        list.to_str().unwrap(),
        "--out",
        out_fail.to_str().unwrap(),
        "--max-local-errors",
        "10",
        "--no-retry-pass",
        "--quiet",
    ]);
    assert_eq!(code, 3, "{stdout}\n{stderr}");
    assert!(
        std::fs::metadata(out_fail.join("internal.csv")).is_ok_and(|m| m.len() > 0),
        "internal.csv must still be written on exit 3"
    );

    let out_ok = dir.join("out_ok");
    let (code, stdout, stderr) = run(&[
        "list",
        list.to_str().unwrap(),
        "--out",
        out_ok.to_str().unwrap(),
        "--max-local-errors",
        "60",
        "--no-retry-pass",
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn run_json_is_written() {
    let srv = Server::start(|b, _, _| clean_site(b));
    let dir = out_dir("run_json");
    let url = srv.url("/");
    let (code, stdout, stderr) = run(&["crawl", &url, "--out", dir.to_str().unwrap()]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let raw = std::fs::read_to_string(dir.join("run.json")).expect("run.json was written");
    let v: serde_json::Value = serde_json::from_str(&raw).expect("run.json parses");
    assert_eq!(v["shoutingtoad"], env!("CARGO_PKG_VERSION"));
    assert!(v["command"].is_array(), "{v}");
    assert!(v["settings"]["threads"].is_number(), "{v}");
    assert!(v["finished"].is_string(), "{v}");
    assert_eq!(v["exit_code"], 0, "{v}");
    assert!(v["error_classes"].is_object(), "{v}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn baseline_last() {
    let srv = Server::start(|b, _, _| clean_site(b));
    let root = out_dir("baseline_last");
    let state = root.join("state");
    let out1 = root.join("out1");
    let url = srv.url("/");

    let o1 = Command::new(env!("CARGO_BIN_EXE_shouting-toad"))
        .env("SHOUTINGTOAD_STATE_DIR", &state)
        .args(["crawl", &url, "--out", out1.to_str().unwrap(), "--quiet"])
        .output()
        .expect("first crawl runs");
    assert_eq!(
        o1.status.code(),
        Some(0),
        "{}\n{}",
        String::from_utf8_lossy(&o1.stdout),
        String::from_utf8_lossy(&o1.stderr)
    );

    let o2 = Command::new(env!("CARGO_BIN_EXE_shouting-toad"))
        .env("SHOUTINGTOAD_STATE_DIR", &state)
        .args([
            "crawl",
            &url,
            "--out",
            out1.to_str().unwrap(),
            "--baseline",
            "last",
            "--quiet",
        ])
        .output()
        .expect("second crawl runs");
    let stdout2 = String::from_utf8_lossy(&o2.stdout);
    let stderr2 = String::from_utf8_lossy(&o2.stderr);
    assert_eq!(o2.status.code(), Some(0), "{stdout2}\n{stderr2}");
    assert!(
        !stderr2.contains("does not exist yet"),
        "must find previous crawl: {stderr2}"
    );
    assert!(
        std::fs::metadata(out1.join("comparison.html")).is_ok_and(|m| m.len() > 0),
        "comparison.html must be written"
    );
    assert!(
        stdout2.contains("new: 0 issues"),
        "unchanged site must have zero new issues: {stdout2}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn every_subcommand_accepts_help() {
    let dir = out_dir("subcommand_help");
    std::fs::create_dir_all(&dir).unwrap();
    for cmd in [
        "crawl",
        "list",
        "compare",
        "migrate",
        "validate-redirects",
        "reextract",
        "checks",
        "rules",
        "wayback",
    ] {
        for flag in ["--help", "-h"] {
            for args in [vec![cmd, flag], vec![cmd, "extra", flag]] {
                let o = Command::new(env!("CARGO_BIN_EXE_shouting-toad"))
                    .current_dir(&dir)
                    .args(&args)
                    .output()
                    .expect("binary runs");
                let stdout = String::from_utf8_lossy(&o.stdout);
                let stderr = String::from_utf8_lossy(&o.stderr);
                assert_eq!(
                    o.status.code(),
                    Some(0),
                    "{args:?} failed:\nstdout: {stdout}\nstderr: {stderr}"
                );
                assert!(
                    stdout.contains(cmd),
                    "{args:?} output missing '{cmd}':\n{stdout}"
                );
                assert_eq!(
                    std::fs::read_dir(&dir).unwrap().count(),
                    0,
                    "{args:?} created files in cwd"
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn extract_max_caps_matches() {
    let body: String = (0..80).map(|i| format!("<span>x{i}</span> ")).collect();
    let srv = Server::start(move |b, _, _| {
        let mut s = Site::new();
        s.insert(
            "/".into(),
            Doc::good(b, "/", "Extract test").body(&body).route(),
        );
        s
    });
    let dir = out_dir("extract_max");
    std::fs::create_dir_all(&dir).unwrap();
    let list = dir.join("urls.txt");
    std::fs::write(&list, format!("{}\n", srv.url("/"))).unwrap();

    let extract_cell = |out: &std::path::Path, extra: &[&str]| -> Vec<String> {
        let mut args = vec![
            "list",
            list.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--extract",
            r"(x\d+)",
            "--quiet",
        ];
        args.extend_from_slice(extra);
        let (code, stdout, stderr) = run(&args);
        assert_eq!(code, 0, "{stdout}\n{stderr}");
        let csv = std::fs::read_to_string(out.join("internal.csv")).unwrap();
        let mut lines = csv.lines();
        let header: Vec<&str> = lines.next().unwrap().split(',').collect();
        let col = header
            .iter()
            .position(|&h| h == "Custom Extraction")
            .expect("Custom Extraction column");
        let target_url = srv.url("/");
        let line = lines
            .find(|l| l.starts_with(&format!("{target_url},")))
            .expect("target page row in internal.csv");
        let (mut cells, mut cur, mut quoted) = (Vec::new(), String::new(), false);
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            match (c, quoted) {
                ('"', true) if chars.peek() == Some(&'"') => {
                    cur.push('"');
                    chars.next();
                }
                ('"', _) => quoted = !quoted,
                (',', false) => cells.push(std::mem::take(&mut cur)),
                _ => cur.push(c),
            }
        }
        cells.push(cur);
        cells[col].split(" | ").map(str::to_string).collect()
    };

    let default_vals = extract_cell(&dir.join("default"), &[]);
    assert_eq!(default_vals.len(), 50);
    assert_eq!(default_vals[0], "x0");
    assert_eq!(default_vals[49], "x49");

    let custom_vals = extract_cell(&dir.join("max70"), &["--extract-max", "70"]);
    assert_eq!(custom_vals.len(), 70);
    assert_eq!(custom_vals[0], "x0");
    assert_eq!(custom_vals[69], "x69");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ndjson_has_one_line_per_url() {
    let srv = Server::start(|b, _, _| clean_site(b));
    let dir = out_dir("ndjson_both");
    std::fs::create_dir_all(&dir).unwrap();
    let list = dir.join("urls.txt");
    std::fs::write(
        &list,
        format!(
            "{}\n{}\n{}\n",
            srv.url("/"),
            srv.url("/about"),
            srv.url("/contact")
        ),
    )
    .unwrap();
    let out = dir.join("out");
    let (code, stdout, stderr) = run(&[
        "list",
        list.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--format",
        "both",
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let ndjson = std::fs::read_to_string(out.join("pages.ndjson")).expect("pages.ndjson written");
    let pages: Vec<Page> = ndjson
        .lines()
        .map(|l| serde_json::from_str::<Page>(l).expect("each line parses as Page"))
        .collect();
    let internal = std::fs::read_to_string(out.join("internal.csv")).expect("internal.csv written");
    let csv_urls: Vec<&str> = internal
        .lines()
        .skip(1)
        .map(|l| l.split(',').next().unwrap())
        .collect();
    assert_eq!(pages.len(), csv_urls.len());
    let mut ndjson_urls: Vec<&str> = pages.iter().map(|p| p.url.as_str()).collect();
    let mut csv_sorted = csv_urls;
    ndjson_urls.sort();
    csv_sorted.sort();
    assert_eq!(ndjson_urls, csv_sorted);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn format_ndjson_skips_csv() {
    let srv = Server::start(|b, _, _| clean_site(b));
    let dir = out_dir("ndjson_only");
    std::fs::create_dir_all(&dir).unwrap();
    let list = dir.join("urls.txt");
    std::fs::write(&list, format!("{}\n", srv.url("/"))).unwrap();
    let out = dir.join("out");
    let (code, stdout, stderr) = run(&[
        "list",
        list.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--format",
        "ndjson",
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(out.join("pages.ndjson").is_file());
    assert!(out.join("crawl.shoutingtoad").is_file());
    assert!(out.join("run.json").is_file());
    assert!(!out.join("internal.csv").exists());
    assert!(!out.join("report.html").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resume_skips_done_urls() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        s.insert(
            "/robots.txt".into(),
            Route::new(200, "text/plain", "User-agent: *\nAllow: /\n"),
        );
        for i in 1..=5 {
            let path = format!("/p{i}");
            s.insert(
                path.clone(),
                Doc::good(b, &path, &format!("Page {i}")).route(),
            );
        }
        s
    });
    let dir = out_dir("resume");
    std::fs::create_dir_all(&dir).unwrap();
    let list = dir.join("urls.txt");
    std::fs::write(
        &list,
        format!(
            "{}\n{}\n{}\n",
            srv.url("/p1"),
            srv.url("/p2"),
            srv.url("/p3")
        ),
    )
    .unwrap();
    let out = dir.join("out");
    let (code, stdout, stderr) = run(&[
        "list",
        list.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--format",
        "ndjson",
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let page_reqs = || -> usize { (1..=5).map(|i| srv.requests_to(&format!("/p{i}"))).sum() };
    assert_eq!(page_reqs(), 3);

    // Delete the last line of pages.ndjson and append a torn line.
    let spool_path = out.join("pages.ndjson");
    let raw = std::fs::read_to_string(&spool_path).unwrap();
    let mut lines: Vec<&str> = raw.lines().collect();
    assert_eq!(lines.len(), 4, "1 robots.txt + 3 listed URLs");
    lines.pop();
    let mut torn = lines.join("\n");
    torn.push_str("\n{\"id\":");
    std::fs::write(&spool_path, torn).unwrap();

    // Add 2 more URLs and resume.
    std::fs::write(
        &list,
        format!(
            "{}\n{}\n{}\n{}\n{}\n",
            srv.url("/p1"),
            srv.url("/p2"),
            srv.url("/p3"),
            srv.url("/p4"),
            srv.url("/p5")
        ),
    )
    .unwrap();
    let (code, stdout, stderr) = run(&[
        "list",
        list.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--resume",
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(
        stderr.contains("Resuming: 3 pages already done, 3 URLs left"),
        "{stderr}"
    );
    assert_eq!(page_reqs(), 6, "3 initial + 3 new page requests");

    let resumed_raw = std::fs::read_to_string(&spool_path).unwrap();
    let parsed: Vec<Page> = resumed_raw
        .lines()
        .map(|l| serde_json::from_str::<Page>(l).expect("no torn line remains"))
        .collect();
    let non_robots: Vec<&Page> = parsed
        .iter()
        .filter(|p| p.source != Some(Source::Robots))
        .collect();
    assert_eq!(non_robots.len(), 5, "all 5 listed URLs in pages.ndjson");
    assert_eq!(
        parsed
            .iter()
            .filter(|p| p.source == Some(Source::Robots))
            .count(),
        1,
        "robots.txt must not be duplicated in pages.ndjson"
    );

    let crawl = Crawl::load(&out.join("crawl.shoutingtoad")).unwrap();
    assert_eq!(crawl.pages.len(), parsed.len());
    let mut ids: Vec<usize> = crawl.pages.iter().map(|p| p.id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), crawl.pages.len(), "page ids must stay unique");
    assert_eq!(
        crawl
            .pages
            .iter()
            .filter(|p| p.source != Some(Source::Robots))
            .count(),
        5
    );

    // Resuming again when all URLs are done skips the crawl and goes straight to reports.
    let (code, stdout, stderr) = run(&[
        "list",
        list.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--resume",
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(
        stderr.contains("Resuming: 6 pages already done, 0 URLs left"),
        "{stderr}"
    );
    assert_eq!(
        page_reqs(),
        6,
        "no new page requests when all URLs are done"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resume_crawl_cli() {
    use shouting_toad::crawler::Checkpoint;
    use std::collections::HashSet;

    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        s.insert(
            "/robots.txt".into(),
            Route::new(200, "text/plain", "User-agent: *\nAllow: /\n"),
        );
        for i in 0..30usize {
            let path = if i == 0 {
                "/".to_string()
            } else {
                format!("/p{i}")
            };
            let mut nav = String::from("<nav>");
            for child in [2 * i + 1, 2 * i + 2] {
                if child < 30 {
                    nav.push_str(&format!(r#"<a href="/p{child}">Page {child}</a> "#));
                }
            }
            nav.push_str("</nav>");
            s.insert(
                path.clone(),
                Doc::good(b, &path, &format!("Page {i}"))
                    .drop("<nav")
                    .body(&nav)
                    .route(),
            );
        }
        s
    });

    let dir = out_dir("resume_crawl");
    let empty_dir = dir.join("empty");
    std::fs::create_dir_all(&empty_dir).unwrap();
    let url = srv.url("/");

    let (code, _, stderr) = run(&[
        "crawl",
        &url,
        "--resume",
        "--out",
        empty_dir.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 1);
    assert!(
        stderr.contains("nothing to resume in") && stderr.contains("no checkpoint.json"),
        "{stderr}"
    );

    let out = dir.join("out");
    let (code, stdout, stderr) = run(&[
        "crawl",
        &url,
        "--format",
        "ndjson",
        "--out",
        out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(out.join("checkpoint.json").is_file());
    assert!(out.join("pages.ndjson").is_file());

    let (code, stdout, stderr) = run(&[
        "crawl",
        &url,
        "--resume",
        "--out",
        out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let crawl = Crawl::load(&out.join("crawl.shoutingtoad")).unwrap();
    let mut seen_urls = HashSet::new();
    for p in &crawl.pages {
        assert!(
            seen_urls.insert(p.url.clone()),
            "duplicate URL in crawl.shoutingtoad: {}",
            p.url
        );
    }
    assert!(seen_urls.contains(&srv.url("/")));
    for i in 1..30usize {
        assert!(
            seen_urls.contains(&srv.url(&format!("/p{i}"))),
            "missing /p{i}"
        );
    }

    // Re-queue an already-spooled URL in checkpoint.json and add a torn trailing line to pages.ndjson:
    // the torn line is dropped and the spooled copy wins over the re-crawled copy.
    let orig_p1_id = crawl
        .pages
        .iter()
        .find(|p| p.url == srv.url("/p1"))
        .unwrap()
        .id;
    let cp_path = out.join("checkpoint.json");
    let mut cp: Checkpoint =
        serde_json::from_str(&std::fs::read_to_string(&cp_path).unwrap()).unwrap();
    cp.queue.push((srv.url("/p1"), 1, Source::Link));
    std::fs::write(&cp_path, serde_json::to_vec(&cp).unwrap()).unwrap();
    let spool_path = out.join("pages.ndjson");
    let mut spool = std::fs::read_to_string(&spool_path).unwrap();
    spool.push_str("{\"id\":");
    std::fs::write(&spool_path, spool).unwrap();

    let (code, stdout, stderr) = run(&[
        "crawl",
        &url,
        "--resume",
        "--out",
        out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let crawl2 = Crawl::load(&out.join("crawl.shoutingtoad")).unwrap();
    let p1_matches: Vec<&Page> = crawl2
        .pages
        .iter()
        .filter(|p| p.url == srv.url("/p1"))
        .collect();
    assert_eq!(p1_matches.len(), 1);
    assert_eq!(p1_matches[0].id, orig_p1_id, "spooled copy must win");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn exports_filter() {
    let srv = Server::start(|b, _, _| clean_site(b));
    let dir = out_dir("exports_filter");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_file = dir.join("urls.txt");
    std::fs::write(
        &urls_file,
        format!("{}\n{}\n", srv.url("/"), srv.url("/about")),
    )
    .unwrap();

    let out = dir.join("out");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--exports",
        "internal,hosts",
        "--timings",
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(out.join("internal.csv").is_file());
    assert!(out.join("hosts.csv").is_file());
    assert!(out.join("run.json").is_file());
    for skipped in [
        "report.html",
        "issues.csv",
        "outlinks.csv",
        "crawl.shoutingtoad",
    ] {
        assert!(!out.join(skipped).exists(), "{skipped} must not be written");
    }
    assert!(stdout.contains("  internal.csv "), "{stdout}");
    assert!(stdout.contains("  hosts.csv "), "{stdout}");

    let (code, _, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--exports",
        "bogus",
    ]);
    assert_eq!(code, 1, "{stderr}");
    for valid in ["report", "internal", "hosts", "accessibility", "all"] {
        assert!(stderr.contains(valid), "missing '{valid}' in: {stderr}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn per_site_pages_fetches_key_pages() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        s.insert(
            "/".into(),
            Doc::good(b, "/", "Home")
                .body(r#"<nav><a href="/pricing">Pricing</a> <a href="/contact">Contact</a> <a href="/blog">Blog</a></nav>"#)
                .route(),
        );
        s.insert(
            "/other-home".into(),
            Doc::good(b, "/other-home", "Other Home")
                .body(r#"<nav><a href="/book">Book now</a></nav>"#)
                .route(),
        );
        s.insert(
            "/pricing".into(),
            Doc::good(b, "/pricing", "Pricing").route(),
        );
        s.insert(
            "/contact".into(),
            Doc::good(b, "/contact", "Contact").route(),
        );
        s.insert("/book".into(), Doc::good(b, "/book", "Book").route());
        s.insert("/blog".into(), Doc::good(b, "/blog", "Blog").route());
        s
    });

    let dir = out_dir("per_site_pages");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_file = dir.join("urls.txt");
    std::fs::write(
        &urls_file,
        format!("{}\n{}\n", srv.url("/"), srv.url("/other-home")),
    )
    .unwrap();

    // Without --per-site-pages: none of /pricing, /contact, /book are fetched.
    let out_plain = dir.join("plain");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--out",
        out_plain.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let plain_crawl = Crawl::load(&out_plain.join("crawl.shoutingtoad")).unwrap();
    for path in ["/pricing", "/contact", "/book"] {
        assert!(
            !plain_crawl.pages.iter().any(|p| p.url == srv.url(path)),
            "plain list must not fetch {path}"
        );
    }

    // With --per-site-pages 2: fetches /pricing, /contact, /book with From Seed set.
    let out_psp = dir.join("psp");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--per-site-pages",
        "2",
        "--out",
        out_psp.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let psp_crawl = Crawl::load(&out_psp.join("crawl.shoutingtoad")).unwrap();
    for path in ["/pricing", "/contact", "/book"] {
        assert!(
            psp_crawl
                .pages
                .iter()
                .any(|p| p.url == srv.url(path) && p.status == 200),
            "missing key page {path}"
        );
    }
    assert!(
        !psp_crawl.pages.iter().any(|p| p.url == srv.url("/blog")),
        "must not fetch /blog"
    );

    let parse_row = |line: &str| -> Vec<String> {
        let (mut cells, mut cur, mut quoted) = (Vec::new(), String::new(), false);
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            match (c, quoted) {
                ('"', true) if chars.peek() == Some(&'"') => {
                    cur.push('"');
                    chars.next();
                }
                ('"', _) => quoted = !quoted,
                (',', false) => cells.push(std::mem::take(&mut cur)),
                _ => cur.push(c),
            }
        }
        cells.push(cur);
        cells
    };
    let csv = std::fs::read_to_string(out_psp.join("internal.csv")).unwrap();
    let mut lines = csv.lines();
    let headers = parse_row(lines.next().unwrap());
    let from_seed_idx = headers
        .iter()
        .position(|h| h == "From Seed")
        .expect("internal.csv must have From Seed column");
    let mut from_seed_by_url = std::collections::HashMap::new();
    for line in lines {
        let cols = parse_row(line);
        from_seed_by_url.insert(
            cols[0].clone(),
            cols.get(from_seed_idx).cloned().unwrap_or_default(),
        );
    }
    assert_eq!(
        from_seed_by_url.get(&srv.url("/")).map(String::as_str),
        Some("")
    );
    assert_eq!(
        from_seed_by_url
            .get(&srv.url("/other-home"))
            .map(String::as_str),
        Some("")
    );
    assert_eq!(
        from_seed_by_url
            .get(&srv.url("/pricing"))
            .map(String::as_str),
        Some(srv.url("/").as_str())
    );
    assert_eq!(
        from_seed_by_url
            .get(&srv.url("/contact"))
            .map(String::as_str),
        Some(srv.url("/").as_str())
    );
    assert_eq!(
        from_seed_by_url.get(&srv.url("/book")).map(String::as_str),
        Some(srv.url("/other-home").as_str())
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn per_site_pages_rejects_crawl_and_bad_regex() {
    let dir = out_dir("per_site_pages_err");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_file = dir.join("urls.txt");
    std::fs::write(&urls_file, "http://127.0.0.1:1/\n").unwrap();

    let (code, _, stderr) = run(&["crawl", "http://127.0.0.1:1/", "--per-site-pages", "2"]);
    assert_eq!(code, 1, "{stderr}");
    assert!(
        stderr.contains("--per-site-pages works with list only"),
        "{stderr}"
    );

    let (code, _, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--per-site-pages",
        "2",
        "--page-match",
        "(",
    ]);
    assert_eq!(code, 1, "{stderr}");
    assert!(
        stderr.contains("--page-match is not a valid regex"),
        "{stderr}"
    );

    let (code, _, stderr) = run(&["list", urls_file.to_str().unwrap(), "--page-match", "price"]);
    assert_eq!(code, 1, "{stderr}");
    assert!(
        stderr.contains("--page-match needs --per-site-pages"),
        "{stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tech_csv_lists_hits() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        let body = format!(
            r#"<!DOCTYPE html><html lang="en"><head><meta name="generator" content="WordPress 6.4.2"><title>WP Site</title><script>(function(w,d,s,l,i){{w[l]=w[l]||[];var f=d.getElementsByTagName(s)[0],j=d.createElement(s);j.src='https://www.googletagmanager.com/gtm.js?id='+i;f.parentNode.insertBefore(j,f);}})(window,document,'script','dataLayer','GTM-ABC123');</script></head><body><h1>Hello</h1><p>Test {b}</p><div id="custom-marker">ok</div></body></html>"#
        );
        s.insert("/".into(), html(body).header("X-Powered-By", "PHP/8.1.2"));
        s
    });

    let dir = out_dir("tech_csv");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_file = dir.join("urls.txt");
    let url = srv.url("/");
    std::fs::write(&urls_file, format!("{url}\n")).unwrap();

    // Default run: writes tech.csv and Tech column in internal.csv.
    let out1 = dir.join("out1");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--out",
        out1.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let tech_csv = std::fs::read_to_string(out1.join("tech.csv")).expect("tech.csv written");
    let mut lines = tech_csv.lines();
    assert_eq!(
        lines.next(),
        Some("url,group,id,name,category,version,evidence")
    );
    let rows: Vec<Vec<&str>> = lines.map(|l| l.split(',').collect()).collect();
    let wp = rows
        .iter()
        .find(|r| r.get(2) == Some(&"wordpress"))
        .expect("wordpress row");
    assert_eq!(wp[5], "6.4.2");
    assert!(rows.iter().any(|r| r.get(2) == Some(&"gtm")));
    let php = rows
        .iter()
        .find(|r| r.get(2) == Some(&"php"))
        .expect("php row");
    assert_eq!(php[5], "8.1.2");

    let internal = std::fs::read_to_string(out1.join("internal.csv")).unwrap();
    let mut int_lines = internal.lines();
    let int_header: Vec<&str> = int_lines.next().unwrap().split(',').collect();
    let tech_idx = int_header
        .iter()
        .position(|&h| h == "Tech")
        .expect("Tech column");
    let int_row = int_lines
        .find(|l| l.starts_with(&format!("{url},")))
        .unwrap();
    let tech_cell = int_row.split(',').nth(tech_idx).unwrap();
    for id in ["wordpress", "gtm", "php"] {
        assert!(
            tech_cell.contains(id),
            "missing {id} in Tech cell: {tech_cell}"
        );
    }

    let run_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out1.join("run.json")).unwrap()).unwrap();
    assert!(run_json["fingerprints"]
        .as_str()
        .is_some_and(|v| !v.is_empty()));

    // --no-tech: writes no tech.csv.
    let out2 = dir.join("out2");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--no-tech",
        "--out",
        out2.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(
        !out2.join("tech.csv").exists(),
        "tech.csv must not be written with --no-tech"
    );

    // --fingerprints <file>: custom entry appears in tech.csv.
    let custom_toml = dir.join("custom.toml");
    std::fs::write(
        &custom_toml,
        r#"
[[fp]]
id = "custom-widget"
name = "Custom Widget"
group = "tech"
category = "widget"
html = ['id="custom-marker"']
"#,
    )
    .unwrap();
    let out3 = dir.join("out3");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--fingerprints",
        custom_toml.to_str().unwrap(),
        "--out",
        out3.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let tech3 = std::fs::read_to_string(out3.join("tech.csv")).unwrap();
    assert!(tech3.contains(",custom-widget,"), "{tech3}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn business_columns_in_internal_csv() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        let body = format!(
            r#"<!DOCTYPE html><html lang="en"><head><title>Local Biz {b}</title><script src="https://cdn.trustindex.io/loader.js?123"></script></head><body><a href="https://calendly.com/acme/30min">Book</a><a href="https://wa.me/31612345678">WhatsApp</a><iframe src="https://www.google.com/maps/embed?pb=!1m18"></iframe><a href="tel:+31201234567">Call</a><p>Consultation from $45</p></body></html>"#
        );
        s.insert("/".into(), html(body));
        s
    });

    let dir = out_dir("business_cols");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_file = dir.join("urls.txt");
    let url = srv.url("/");
    std::fs::write(&urls_file, format!("{url}\n")).unwrap();

    let out1 = dir.join("out1");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--out",
        out1.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let tech_csv = std::fs::read_to_string(out1.join("tech.csv")).unwrap();
    assert!(
        tech_csv.lines().any(|l| l.contains(",business,")),
        "expected business group rows in tech.csv:\n{tech_csv}"
    );

    let internal = std::fs::read_to_string(out1.join("internal.csv")).unwrap();
    let mut lines = internal.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let row: Vec<&str> = lines
        .find(|l| l.starts_with(&format!("{url},")))
        .unwrap()
        .split(',')
        .collect();
    let cell = |name: &str| {
        let idx = header
            .iter()
            .position(|&h| h == name)
            .unwrap_or_else(|| panic!("missing column {name}"));
        row[idx]
    };
    assert_eq!(cell("Has Booking"), "true");
    assert_eq!(cell("Booking Tool"), "Calendly");
    assert_eq!(cell("Ordering Tool"), "");
    assert_eq!(cell("Review Widget"), "Trustindex");
    assert_eq!(cell("Maps"), "embed");
    assert_eq!(cell("Messaging"), "WhatsApp");
    assert_eq!(cell("Tel Links"), "1");
    assert_eq!(cell("Prices Found"), "1");
    assert_eq!(cell("Price Samples"), "$45");
    assert_eq!(cell("Opening Hours"), "");

    let out2 = dir.join("out2");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--no-tech",
        "--out",
        out2.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let internal2 = std::fs::read_to_string(out2.join("internal.csv")).unwrap();
    let mut lines2 = internal2.lines();
    let header2: Vec<&str> = lines2.next().unwrap().split(',').collect();
    let row2: Vec<&str> = lines2
        .find(|l| l.starts_with(&format!("{url},")))
        .unwrap()
        .split(',')
        .collect();
    let cell2 = |name: &str| {
        let idx = header2
            .iter()
            .position(|&h| h == name)
            .unwrap_or_else(|| panic!("missing column {name}"));
        row2[idx]
    };
    assert_eq!(cell2("Has Booking"), "false");
    for col in [
        "Booking Tool",
        "Ordering Tool",
        "Review Widget",
        "Maps",
        "Messaging",
        "Tel Links",
        "Prices Found",
        "Price Samples",
        "Opening Hours",
    ] {
        assert_eq!(
            cell2(col),
            "",
            "column {col} should be empty with --no-tech"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn schema_csv_and_types() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        let biz_body = format!(
            r#"<!DOCTYPE html><html lang="en"><head><title>Utrecht Shop {b}</title><script type="application/ld+json">{{"@context":"https://schema.org","@type":"LocalBusiness","name":"Utrecht Bike Shop","telephone":"+31 30 555 0100","address":{{"@type":"PostalAddress","streetAddress":"Domplein 1","addressLocality":"Utrecht","addressRegion":"UT","postalCode":"3511","addressCountry":"NL"}}}}</script></head><body><p>Hello</p></body></html>"#
        );
        let plain_body = format!(
            r#"<!DOCTYPE html><html lang="en"><head><title>Plain {b}</title></head><body><p>No schema here</p></body></html>"#
        );
        s.insert("/biz".into(), html(biz_body));
        s.insert("/plain".into(), html(plain_body));
        s
    });

    let dir = out_dir("schema_csv");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_file = dir.join("urls.txt");
    let biz_url = srv.url("/biz");
    let plain_url = srv.url("/plain");
    std::fs::write(&urls_file, format!("{biz_url}\n{plain_url}\n")).unwrap();

    let out = dir.join("out");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--format",
        "both",
        "--out",
        out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let schema_csv = std::fs::read_to_string(out.join("schema.csv")).unwrap();
    let schema_lines: Vec<&str> = schema_csv.lines().collect();
    assert_eq!(
        schema_lines.len(),
        2,
        "expected header + 1 entity row:\n{schema_csv}"
    );
    assert_eq!(
        schema_lines[0],
        "url,block,type,name,telephone,street,locality,region,postal_code,country,opening_hours,price_range,same_as"
    );
    assert!(
        schema_lines[1].starts_with(&format!("{biz_url},0,LocalBusiness,Utrecht Bike Shop,+31 30 555 0100,Domplein 1,Utrecht,UT,3511,NL")),
        "unexpected schema.csv row:\n{}",
        schema_lines[1]
    );
    assert!(!schema_csv.contains(&plain_url), "{schema_csv}");

    let internal = std::fs::read_to_string(out.join("internal.csv")).unwrap();
    let mut lines = internal.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let schema_col = header
        .iter()
        .position(|&h| h == "Schema Types")
        .expect("Schema Types column missing");
    let biz_row: Vec<&str> = lines
        .clone()
        .find(|l| l.starts_with(&format!("{biz_url},")))
        .unwrap()
        .split(',')
        .collect();
    assert!(
        biz_row[schema_col].contains("LocalBusiness"),
        "expected LocalBusiness in Schema Types, got {:?}",
        biz_row[schema_col]
    );

    let ndjson = std::fs::read_to_string(out.join("pages.ndjson")).unwrap();
    let biz_json: serde_json::Value = ndjson
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|v| v["url"] == biz_url)
        .expect("biz page missing from pages.ndjson");
    let arr = biz_json["schema"]
        .as_array()
        .expect("schema array missing on biz page");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], "Utrecht Bike Shop");
    assert_eq!(arr[0]["locality"], "Utrecht");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wayback_list_prints_csv() {
    let page1 = r#"[
        ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
        ["com,example)/","20230101120000","https://example.com/","text/html","200","D1","100"],
        [],
        ["KEY1"]
    ]"#;
    let page2 = r#"[
        ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
        ["com,example)/about","20230201120000","https://example.com/about","text/html","200","D2","200"]
    ]"#;

    let srv_csv = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/cdx/search/cdx".into(),
            sequence(vec![
                Route::new(200, "application/json", page1),
                Route::new(200, "application/json", page2),
            ]),
        );
        s
    });
    let (code, stdout, stderr) = run_env(
        &[
            "wayback",
            "list",
            "https://example.com/",
            "--match",
            "prefix",
        ],
        &[("SHOUTINGTOAD_ARCHIVE_BASE", &srv_csv.base)],
    );
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "{stdout}");
    assert_eq!(
        lines[0],
        "timestamp,original,mimetype,status,digest,length,archive_url"
    );
    assert_eq!(
        lines[1],
        format!(
            "20230101120000,https://example.com/,text/html,200,D1,100,{}/web/20230101120000id_/https://example.com/",
            srv_csv.base
        )
    );
    assert_eq!(
        lines[2],
        format!(
            "20230201120000,https://example.com/about,text/html,200,D2,200,{}/web/20230201120000id_/https://example.com/about",
            srv_csv.base
        )
    );
    assert!(stderr.contains("CDX page 1, 1 rows"), "{stderr}");
    assert!(stderr.contains("CDX page 2, 2 rows"), "{stderr}");

    let srv_json = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/cdx/search/cdx".into(),
            sequence(vec![
                Route::new(200, "application/json", page1),
                Route::new(200, "application/json", page2),
            ]),
        );
        s
    });
    let (code, stdout, stderr) = run_env(
        &[
            "wayback",
            "list",
            "https://example.com/",
            "--json",
            "--quiet",
        ],
        &[("SHOUTINGTOAD_ARCHIVE_BASE", &srv_json.base)],
    );
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let jlines: Vec<&str> = stdout.lines().collect();
    assert_eq!(jlines.len(), 2, "{stdout}");
    let v0: serde_json::Value = serde_json::from_str(jlines[0]).unwrap();
    let v1: serde_json::Value = serde_json::from_str(jlines[1]).unwrap();
    assert_eq!(v0["timestamp"], "20230101120000");
    assert_eq!(v0["status"], 200);
    assert_eq!(
        v0["archive_url"],
        format!(
            "{}/web/20230101120000id_/https://example.com/",
            srv_json.base
        )
    );
    assert_eq!(v1["original"], "https://example.com/about");
    assert!(stderr.is_empty(), "quiet mode wrote stderr: {stderr}");

    let srv_429 = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/cdx/search/cdx".into(),
            sequence(vec![
                Route::new(200, "application/json", page1),
                Route::new(429, "text/plain", "rate limited"),
                Route::new(429, "text/plain", "rate limited"),
                Route::new(429, "text/plain", "rate limited"),
            ]),
        );
        s
    });
    let (code, stdout, stderr) = run_env(
        &[
            "wayback",
            "list",
            "https://example.com/",
            "--cdx-rate",
            "40",
            "--quiet",
        ],
        &[
            ("SHOUTINGTOAD_ARCHIVE_BASE", &srv_429.base),
            ("SHOUTINGTOAD_ARCHIVE_PAUSE_MS", "20"),
        ],
    );
    assert_eq!(code, 4, "{stdout}\n{stderr}");
    assert!(
        stderr.contains("Stopped by archive.org rate limits. Resume with: shouting-toad wayback list https://example.com/ --cdx-rate 40 --quiet --resume-key KEY1"),
        "unexpected resume advice:\n{stderr}"
    );

    let (code, _, stderr) = run(&["wayback", "list", "https://example.com/", "--from", "20xx"]);
    assert_eq!(code, 1);
    assert!(stderr.contains("--from"), "{stderr}");

    let (code, _, stderr) = run(&["wayback"]);
    assert_eq!(code, 1);
    assert!(stderr.contains("wayback list"), "{stderr}");

    let (code, stdout, _) = run(&["wayback", "list", "--help"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("one reader at a time"), "{stdout}");
    assert!(stdout.contains("sites you may ask about"), "{stdout}");
}

#[test]
fn from_store_audits_without_network() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        s.insert("/a".into(), Doc::good(b, "/a", "Page A").route());
        s.insert("/b".into(), Doc::good(b, "/b", "Page B").route());
        s
    });
    let dir = out_dir("from_store");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_file = dir.join("urls.txt");
    let url_a = srv.url("/a");
    let url_b = srv.url("/b");
    std::fs::write(&urls_file, format!("{url_a}\n{url_b}\n")).unwrap();

    let store = dir.join("store");
    let out1 = dir.join("out1");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--save-html",
        store.to_str().unwrap(),
        "--out",
        out1.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let reqs_a = srv.requests_to("/a");
    let reqs_b = srv.requests_to("/b");
    let total_reqs = srv.request_count();

    let out2 = dir.join("out2");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--from-store",
        store.to_str().unwrap(),
        "--out",
        out2.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert_eq!(srv.requests_to("/a"), reqs_a);
    assert_eq!(srv.requests_to("/b"), reqs_b);
    assert_eq!(srv.request_count(), total_reqs);

    let internal = std::fs::read_to_string(out2.join("internal.csv")).unwrap();
    let mut lines = internal.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let status_col = header
        .iter()
        .position(|&h| h == "Status Code")
        .expect("Status Code column");
    for u in [&url_a, &url_b] {
        let row: Vec<&str> = lines
            .clone()
            .find(|l| l.starts_with(&format!("{u},")))
            .unwrap_or_else(|| panic!("missing {u} in internal.csv:\n{internal}"))
            .split(',')
            .collect();
        assert_eq!(row[status_col], "200", "{u}");
    }

    let run_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out2.join("run.json")).unwrap()).unwrap();
    assert_eq!(run_json["backend"], "saved-html");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wayback_list_mode_with_mock() {
    let orig_url = "https://example.com/page";
    let ts = "20190515120000";
    let cdx_body = format!(
        r#"[["urlkey","timestamp","original","mimetype","statuscode","digest","length"],["com,example)/page","{ts}","{orig_url}","text/html","200","D1","120"]]"#
    );
    let srv = Server::start(move |_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/cdx/search/cdx".into(),
            Route::new(200, "application/json", cdx_body),
        );
        s.insert(
            format!("/web/{ts}id_/{orig_url}"),
            Doc::good("https://example.com", "/page", "Archived Page")
                .route()
                .header("X-Archive-Orig-Content-Type", "text/html; charset=utf-8"),
        );
        s
    });

    let dir = out_dir("wayback_list_mode");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_file = dir.join("urls.txt");
    std::fs::write(&urls_file, format!("{orig_url}\n")).unwrap();

    let out = dir.join("out");
    let (code, stdout, stderr) = run_env(
        &[
            "list",
            urls_file.to_str().unwrap(),
            "--wayback",
            "2019",
            "--out",
            out.to_str().unwrap(),
            "--quiet",
        ],
        &[("SHOUTINGTOAD_ARCHIVE_BASE", &srv.base)],
    );
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let internal = std::fs::read_to_string(out.join("internal.csv")).unwrap();
    let mut lines = internal.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let status_col = header
        .iter()
        .position(|&h| h == "Status Code")
        .expect("Status Code column");
    let ts_col = header
        .iter()
        .position(|&h| h == "Archive Timestamp")
        .expect("Archive Timestamp column");
    let row: Vec<&str> = lines
        .find(|l| l.starts_with(&format!("{orig_url},")))
        .unwrap_or_else(|| panic!("missing {orig_url} in internal.csv:\n{internal}"))
        .split(',')
        .collect();
    assert_eq!(row[status_col], "200");
    // The description holds commas, so Archive Timestamp is read by its offset from the end.
    assert_eq!(row[row.len() - (header.len() - ts_col)], ts);

    let run_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out.join("run.json")).unwrap()).unwrap();
    assert_eq!(run_json["backend"], "wayback");
    assert_eq!(run_json["settings"]["threads"], 1);

    let (code, _, _) = run(&["list", urls_file.to_str().unwrap(), "--wayback", "abc"]);
    assert_eq!(code, 1);

    let (code, _, _) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--from-store",
        "x",
        "--wayback",
        "2019",
    ]);
    assert_eq!(code, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wayback_download_writes_mirror() {
    let url1 = "https://example.com/";
    let url2 = "https://example.com/about";
    let ts1 = "20230101120000";
    let ts2 = "20230201120000";
    let cdx_body = format!(
        r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/","{ts1}","{url1}","text/html","200","D1","120"],
            ["com,example)/about","{ts2}","{url2}","text/html","200","D2","130"]
        ]"#
    );
    let srv = Server::start(move |_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/cdx/search/cdx".into(),
            Route::new(200, "application/json", cdx_body),
        );
        s.insert(
            format!("/web/{ts1}id_/{url1}"),
            Doc::good("https://example.com", "/", "Archived Home")
                .route()
                .header("X-Archive-Orig-Content-Type", "text/html; charset=utf-8"),
        );
        s.insert(
            format!("/web/{ts2}id_/{url2}"),
            Doc::good("https://example.com", "/about", "Archived About")
                .route()
                .header("X-Archive-Orig-Content-Type", "text/html; charset=utf-8"),
        );
        s
    });

    let dir = out_dir("wayback_dl_mirror");
    let (code, stdout, stderr) = run_env(
        &[
            "wayback",
            "download",
            "https://example.com/",
            "--dir",
            dir.to_str().unwrap(),
            "--cdx-rate",
            "40",
            "--capture-rate",
            "240",
        ],
        &[("SHOUTINGTOAD_ARCHIVE_BASE", &srv.base)],
    );
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(dir.join("example.com/index.html").is_file());
    assert!(dir.join("example.com/about/index.html").is_file());
    assert!(dir.join("index.csv").is_file());
    assert!(dir.join("captures.csv").is_file());
    assert!(dir.join("run.json").is_file());
    assert!(!dir.join(".wayback-state.json").exists());

    let run_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("run.json")).unwrap()).unwrap();
    assert_eq!(run_json["unit"], "wayback download");
    assert_eq!(run_json["summary"]["downloaded"], 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wayback_download_dry_run() {
    let cdx_body = r#"[
        ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
        ["com,example)/","20230101120000","https://example.com/","text/html","200","D1","100"],
        ["com,example)/a","20230201120000","https://example.com/a","text/html","200","D2","250"]
    ]"#;
    let srv = Server::start(move |_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/cdx/search/cdx".into(),
            Route::new(200, "application/json", cdx_body),
        );
        s
    });

    let dir = out_dir("wayback_dl_dry");
    let (code, stdout, stderr) = run_env(
        &[
            "wayback",
            "download",
            "https://example.com/",
            "--dir",
            dir.to_str().unwrap(),
            "--dry-run",
        ],
        &[("SHOUTINGTOAD_ARCHIVE_BASE", &srv.base)],
    );
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(!dir.exists(), "dry-run must not write files");
    assert!(
        stderr.contains("2 listed, 2 selected (350 bytes"),
        "{stderr}"
    );
    assert_eq!(srv.request_count(), 1);
}

#[test]
fn wayback_download_bad_regex_exits_1() {
    let (code, _, stderr) = run(&["wayback", "download", "https://example.com/", "--only", "("]);
    assert_eq!(code, 1);
    assert!(stderr.contains("--only"), "{stderr}");

    let (code, _, stderr) = run(&[
        "wayback",
        "download",
        "https://example.com/",
        "--exclude",
        "/[/",
    ]);
    assert_eq!(code, 1);
    assert!(stderr.contains("--exclude"), "{stderr}");

    let (code, stdout, _) = run(&["wayback", "download", "--help"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("one reader"), "{stdout}");
    assert!(stdout.contains("Ctrl+C is safe"), "{stdout}");
    assert!(stdout.contains("original bytes"), "{stdout}");
    assert!(stdout.contains("sites you may ask about"), "{stdout}");
}

#[test]
fn from_store_replays_a_download() {
    let url1 = "https://example.com/";
    let url2 = "https://example.com/about";
    let ts1 = "20230101120000";
    let ts2 = "20230201120000";
    let cdx_body = format!(
        r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/","{ts1}","{url1}","text/html","200","D1","120"],
            ["com,example)/about","{ts2}","{url2}","text/html","200","D2","130"]
        ]"#
    );
    let srv = Server::start(move |_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/cdx/search/cdx".into(),
            Route::new(200, "application/json", cdx_body),
        );
        s.insert(
            format!("/web/{ts1}id_/{url1}"),
            Doc::good("https://example.com", "/", "Archived Home")
                .route()
                .header("X-Archive-Orig-Content-Type", "text/html; charset=utf-8"),
        );
        s.insert(
            format!("/web/{ts2}id_/{url2}"),
            Doc::good("https://example.com", "/about", "Archived About")
                .route()
                .header("X-Archive-Orig-Content-Type", "text/html; charset=utf-8"),
        );
        s
    });

    let root = out_dir("from_store_dl");
    let dl_dir = root.join("mirror");
    let (code, stdout, stderr) = run_env(
        &[
            "wayback",
            "download",
            "https://example.com/",
            "--dir",
            dl_dir.to_str().unwrap(),
            "--cdx-rate",
            "40",
            "--capture-rate",
            "240",
            "--quiet",
        ],
        &[("SHOUTINGTOAD_ARCHIVE_BASE", &srv.base)],
    );
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let reqs_after_dl = srv.request_count();

    let urls_file = root.join("urls.txt");
    std::fs::write(&urls_file, format!("{url1}\n{url2}\n")).unwrap();
    let audit_out = root.join("audit");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--from-store",
        dl_dir.to_str().unwrap(),
        "--out",
        audit_out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert_eq!(srv.request_count(), reqs_after_dl);

    let internal = std::fs::read_to_string(audit_out.join("internal.csv")).unwrap();
    let mut lines = internal.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let status_col = header
        .iter()
        .position(|&h| h == "Status Code")
        .expect("Status Code column");
    for u in [url1, url2] {
        let row: Vec<&str> = lines
            .clone()
            .find(|l| l.starts_with(&format!("{u},")))
            .unwrap_or_else(|| panic!("missing {u} in internal.csv:\n{internal}"))
            .split(',')
            .collect();
        assert_eq!(row[status_col], "200", "{u}");
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn wayback_history_prints_yearly_rows() {
    let url = "https://example.com/page";
    let cdx_body = format!(
        r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/page","20190115000000","{url}","text/html","200","D1","100"],
            ["com,example)/page","20190625000000","{url}","text/html","301","D2","110"],
            ["com,example)/page","20191101000000","{url}","text/html","200","D2","100"],
            ["com,example)/page","20200201000000","{url}","text/html","200","D3","120"],
            ["com,example)/page","20200801000000","{url}","text/html","-","D3","0"]
        ]"#
    );
    let srv = Server::start(move |_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/cdx/search/cdx".into(),
            Route::new(200, "application/json", cdx_body),
        );
        s
    });

    let (code, stdout, stderr) = run_env(
        &["wayback", "history", url, "--cdx-rate", "40"],
        &[("SHOUTINGTOAD_ARCHIVE_BASE", &srv.base)],
    );
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(stderr.contains("CDX page 1, 5 rows"), "{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "{stdout}");
    assert_eq!(
        lines[0],
        "url,year,captures,first,last,statuses,changes,nearest_timestamp,nearest_status,nearest_digest,archive_url"
    );
    assert_eq!(
        lines[1],
        format!(
            "{url},2019,3,20190115000000,20191101000000,200:2 301:1,1,20190625000000,301,D2,{}/web/20190625000000id_/{url}",
            srv.base
        )
    );
    assert_eq!(
        lines[2],
        format!(
            "{url},2020,2,20200201000000,20200801000000,200:1 revisit:1,1,20200801000000,,D3,{}/web/20200801000000id_/{url}",
            srv.base
        )
    );

    let (code, stdout, _) = run(&["wayback", "history", "--help"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("archive index"), "{stdout}");
    assert!(stdout.contains("one request at"), "{stdout}");
    assert!(stdout.contains("sites you may ask about"), "{stdout}");

    let (code, stdout, _) = run(&["wayback", "--help"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("wayback history"), "{stdout}");

    let (code, stdout, _) = run(&["--help"]);
    assert_eq!(code, 0);
    assert!(stdout.contains("wayback history"), "{stdout}");
}

#[test]
fn wayback_history_json() {
    let url = "https://example.com/item";
    let cdx_body = format!(
        r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/item","20210301000000","{url}","text/html","200","D1","100"],
            ["com,example)/item","20210702000000","{url}","text/html","-","D1","0"]
        ]"#
    );
    let srv = Server::start(move |_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/cdx/search/cdx".into(),
            Route::new(200, "application/json", cdx_body),
        );
        s
    });

    let (code, stdout, stderr) = run_env(
        &["wayback", "history", url, "--json", "--quiet"],
        &[("SHOUTINGTOAD_ARCHIVE_BASE", &srv.base)],
    );
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(stderr.is_empty(), "quiet mode wrote stderr: {stderr}");
    let jlines: Vec<&str> = stdout.lines().collect();
    assert_eq!(jlines.len(), 1, "{stdout}");
    let v: serde_json::Value = serde_json::from_str(jlines[0]).unwrap();
    assert_eq!(v["url"], url);
    assert_eq!(v["year"], 2021);
    assert_eq!(v["captures"], 2);
    assert_eq!(v["first"], "20210301000000");
    assert_eq!(v["last"], "20210702000000");
    assert_eq!(v["statuses"], "200:1 revisit:1");
    assert_eq!(v["changes"], 0);
    assert_eq!(v["nearest_timestamp"], "20210702000000");
    assert!(v["nearest_status"].is_null(), "{v}");
    assert_eq!(v["nearest_digest"], "D1");
    assert_eq!(
        v["archive_url"],
        format!("{}/web/20210702000000id_/{url}", srv.base)
    );
}

#[test]
fn wayback_history_rate_limited_exits_4() {
    let srv = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/cdx/search/cdx".into(),
            sequence(vec![
                Route::new(429, "text/plain", "rate limited"),
                Route::new(429, "text/plain", "rate limited"),
                Route::new(429, "text/plain", "rate limited"),
            ]),
        );
        s
    });

    let (code, stdout, stderr) = run_env(
        &[
            "wayback",
            "history",
            "https://example.com/",
            "--cdx-rate",
            "40",
            "--quiet",
        ],
        &[
            ("SHOUTINGTOAD_ARCHIVE_BASE", &srv.base),
            ("SHOUTINGTOAD_ARCHIVE_PAUSE_MS", "20"),
        ],
    );
    assert_eq!(code, 4, "{stdout}\n{stderr}");
    assert!(
        stderr.contains("Stopped by archive.org rate limits. Run the same command again later."),
        "{stderr}"
    );
    assert!(!stderr.contains("--resume-key"), "{stderr}");
}

#[test]
fn wayback_download_local_rewrites_links() {
    let url1 = "https://example.com/";
    let url2 = "https://example.com/about";
    let ts1 = "20230101120000";
    let ts2 = "20230201120000";
    let cdx_body = format!(
        r#"[
            ["urlkey","timestamp","original","mimetype","statuscode","digest","length"],
            ["com,example)/","{ts1}","{url1}","text/html","200","D1","120"],
            ["com,example)/about","{ts2}","{url2}","text/html","200","D2","130"]
        ]"#
    );
    let srv = Server::start(move |_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/cdx/search/cdx".into(),
            Route::new(200, "application/json", cdx_body),
        );
        s.insert(
            format!("/web/{ts1}id_/{url1}"),
            Route::new(
                200,
                "text/html",
                r#"<html><body><a href="https://example.com/about">About</a></body></html>"#,
            )
            .header("X-Archive-Orig-Content-Type", "text/html; charset=utf-8"),
        );
        s.insert(
            format!("/web/{ts2}id_/{url2}"),
            Route::new(
                200,
                "text/html",
                r#"<html><body><a href="/">Home</a></body></html>"#,
            )
            .header("X-Archive-Orig-Content-Type", "text/html; charset=utf-8"),
        );
        s
    });

    let dir = out_dir("wayback_dl_local");
    let (code, stdout, stderr) = run_env(
        &[
            "wayback",
            "download",
            "https://example.com/",
            "--dir",
            dir.to_str().unwrap(),
            "--local",
            "--cdx-rate",
            "40",
            "--capture-rate",
            "240",
        ],
        &[("SHOUTINGTOAD_ARCHIVE_BASE", &srv.base)],
    );
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let home = std::fs::read_to_string(dir.join("example.com/index.html")).unwrap();
    assert!(
        home.contains(r#"href="about/index.html""#),
        "expected relative link to about/index.html:\n{home}"
    );
    let about = std::fs::read_to_string(dir.join("example.com/about/index.html")).unwrap();
    assert!(
        about.contains(r#"href="../index.html""#),
        "expected relative link to ../index.html:\n{about}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wayback_relink_command() {
    let dir = out_dir("wayback_relink");
    std::fs::create_dir_all(dir.join("example.com/about")).unwrap();
    std::fs::write(
        dir.join("example.com/index.html"),
        r#"<html><body><a href="/about">About</a></body></html>"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("example.com/about/index.html"),
        r#"<html><body><a href="https://example.com/">Home</a></body></html>"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("index.csv"),
        concat!(
            "url,final_url,status,content_type,fetched_at,bytes,sha256,file,archive_timestamp\n",
            "https://example.com/,https://example.com/,200,text/html,2026-01-01T00:00:00Z,50,a,example.com/index.html,20230101000000\n",
            "https://example.com/about,https://example.com/about,200,text/html,2026-01-01T00:00:00Z,50,b,example.com/about/index.html,20230101000000\n",
        ),
    )
    .unwrap();

    let (code, stdout, stderr) = run(&["wayback", "relink", dir.to_str().unwrap()]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(
        stdout.contains("Rewrote 2 links in 2 files."),
        "unexpected stdout: {stdout}"
    );

    let (code, stdout2, stderr2) = run(&["wayback", "relink", dir.to_str().unwrap()]);
    assert_eq!(code, 0, "{stdout2}\n{stderr2}");
    assert!(
        stdout2.contains("Rewrote 0 links in 0 files."),
        "second run must report 0 links: {stdout2}"
    );

    let (code, stdout_h, _) = run(&["wayback", "relink", "--help"]);
    assert_eq!(code, 0);
    assert!(stdout_h.contains("heuristic"), "{stdout_h}");
    assert!(stdout_h.contains("JavaScript"), "{stdout_h}");
    assert!(stdout_h.contains("in place"), "{stdout_h}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wayback_relink_without_index_exits_1() {
    let dir = out_dir("wayback_relink_no_idx");
    std::fs::create_dir_all(&dir).unwrap();
    let (code, stdout, stderr) = run(&["wayback", "relink", dir.to_str().unwrap()]);
    assert_eq!(code, 1, "{stdout}\n{stderr}");
    assert!(stderr.contains("index.csv"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

struct UdpDnsResponder {
    port: u16,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl UdpDnsResponder {
    fn start() -> Self {
        use std::net::UdpSocket;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::time::Duration;

        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = sock.local_addr().unwrap().port();
        sock.set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let s = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            while !s.load(Ordering::Relaxed) {
                let (len, peer) = match sock.recv_from(&mut buf) {
                    Ok(r) => r,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => break,
                };
                let pkt = &buf[..len];
                if pkt.len() < 12 {
                    continue;
                }
                let mut pos = 12usize;
                let mut labels = Vec::new();
                let mut ok = true;
                loop {
                    let Some(&l) = pkt.get(pos) else {
                        ok = false;
                        break;
                    };
                    pos += 1;
                    if l == 0 {
                        break;
                    }
                    let l = l as usize;
                    if l & 0xC0 != 0 || pos + l > pkt.len() {
                        ok = false;
                        break;
                    }
                    let Ok(lbl) = std::str::from_utf8(&pkt[pos..pos + l]) else {
                        ok = false;
                        break;
                    };
                    labels.push(lbl.to_ascii_lowercase());
                    pos += l;
                }
                if !ok || pos + 4 > pkt.len() {
                    continue;
                }
                let qtype = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
                let q_end = pos + 4;
                let name = labels.join(".");
                let is_nx = name.starts_with("nx.");
                let answer_a = !is_nx && qtype == 1;
                let mut resp = Vec::with_capacity(q_end + 16);
                resp.extend_from_slice(&pkt[0..2]);
                resp.push(0x84 | (pkt[2] & 0x79));
                resp.push(if is_nx { 0x83 } else { 0x80 });
                resp.extend_from_slice(&[0, 1]);
                resp.extend_from_slice(&[0, if answer_a { 1 } else { 0 }]);
                resp.extend_from_slice(&[0, 0, 0, 0]);
                resp.extend_from_slice(&pkt[12..q_end]);
                if answer_a {
                    resp.extend_from_slice(&[0xC0, 0x0C]);
                    resp.extend_from_slice(&1u16.to_be_bytes());
                    resp.extend_from_slice(&1u16.to_be_bytes());
                    resp.extend_from_slice(&60u32.to_be_bytes());
                    resp.extend_from_slice(&4u16.to_be_bytes());
                    resp.extend_from_slice(&[127, 0, 0, 1]);
                }
                let _ = sock.send_to(&resp, peer);
            }
        });
        Self {
            port,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for UdpDnsResponder {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn crawl_with_custom_dns() {
    let srv = Server::start(|b, _, _| clean_site(b));
    let dns = UdpDnsResponder::start();
    let dir = out_dir("custom_dns");
    let url = format!("http://site.test:{}/", srv.port);
    let dns_arg = format!("127.0.0.1:{}", dns.port);

    let (code, stdout, stderr) = run(&[
        "crawl",
        &url,
        "--dns",
        &dns_arg,
        "--max-urls",
        "1",
        "--no-sitemaps",
        "--no-ai-bots",
        "--no-external",
        "--out",
        dir.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let internal = std::fs::read_to_string(dir.join("internal.csv")).unwrap();
    let expected = format!("{url},HTML,200,");
    assert!(
        internal.lines().any(|l| l.starts_with(&expected)),
        "internal.csv missing 200 row for {url}:\n{internal}"
    );

    let raw_run = std::fs::read_to_string(dir.join("run.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw_run).unwrap();
    let lookups = v["dns"]["lookups"].as_u64().unwrap_or(0);
    assert!(lookups >= 1, "expected dns.lookups >= 1 in {v}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dns_bad_server_exits_1() {
    let (code, stdout, stderr) = run(&["crawl", "http://example.com/", "--dns", "bad-dns-server"]);
    assert_eq!(code, 1, "{stdout}\n{stderr}");
    assert!(stderr.contains("bad-dns-server"), "{stderr}");
}

#[test]
fn dns_and_doh_together_exit_1() {
    let (code, stdout, stderr) = run(&[
        "crawl",
        "http://example.com/",
        "--dns",
        "127.0.0.1",
        "--doh",
        "https://1.1.1.1/dns-query",
    ]);
    assert_eq!(code, 1, "{stdout}\n{stderr}");
    assert!(
        stderr.contains("--dns") && stderr.contains("--doh"),
        "{stderr}"
    );
}

#[test]
fn hosts_csv_has_dns_columns_with_flag() {
    let srv = Server::start(|b, _, _| clean_site(b));
    let dns = UdpDnsResponder::start();
    let dir = out_dir("hosts_dns_with_flag");
    let url = format!("http://site.test:{}/", srv.port);
    let dns_arg = format!("127.0.0.1:{}", dns.port);

    let (code, stdout, stderr) = run(&[
        "crawl",
        &url,
        "--dns",
        &dns_arg,
        "--dns-records",
        "--max-urls",
        "1",
        "--no-sitemaps",
        "--no-ai-bots",
        "--no-external",
        "--out",
        dir.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let hosts_csv = std::fs::read_to_string(dir.join("hosts.csv")).unwrap();
    let mut lines = hosts_csv.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    for col in [
        "a",
        "aaaa",
        "cname_chain",
        "ns",
        "mx",
        "hosting_guess",
        "dns_error",
    ] {
        assert!(header.contains(&col), "missing column {col} in {header:?}");
    }
    let a_idx = header.iter().position(|&c| c == "a").unwrap();
    let row: Vec<&str> = lines.next().expect("host row").split(',').collect();
    assert_eq!(
        row[a_idx], "127.0.0.1",
        "expected A=127.0.0.1 in {hosts_csv}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hosts_csv_dns_columns_empty_without_flag() {
    let srv = Server::start(|b, _, _| clean_site(b));
    let dns = UdpDnsResponder::start();
    let dir = out_dir("hosts_dns_without_flag");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_file = dir.join("urls.txt");
    let url = format!("http://site.test:{}/", srv.port);
    std::fs::write(&urls_file, format!("{url}\n")).unwrap();
    let out = dir.join("out");
    let dns_arg = format!("127.0.0.1:{}", dns.port);

    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--dns",
        &dns_arg,
        "--no-external",
        "--out",
        out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let hosts_csv = std::fs::read_to_string(out.join("hosts.csv")).unwrap();
    let mut lines = hosts_csv.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let row: Vec<&str> = lines.next().expect("host row").split(',').collect();
    for col in [
        "a",
        "aaaa",
        "cname_chain",
        "ns",
        "mx",
        "hosting_guess",
        "dns_error",
    ] {
        let idx = header
            .iter()
            .position(|&c| c == col)
            .unwrap_or_else(|| panic!("missing column {col} in {header:?}"));
        assert_eq!(row[idx], "", "expected empty {col} in {hosts_csv}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn contacts_flag_writes_csv() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        let body = format!(
            r#"<!DOCTYPE html><html lang="en"><head><title>Contacts {b}</title></head><body>
                <a href="mailto:info@acme-test.nl">Info</a>
                <p>Ask john.doe@acme-test.nl directly.</p>
                <a href="https://www.facebook.com/acmebiz?ref=nav">Facebook</a>
                <p>Registered KvK: 12345678</p>
            </body></html>"#
        );
        s.insert("/".into(), html(body));
        s
    });

    let dir = out_dir("contacts_flag");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_file = dir.join("urls.txt");
    let url = srv.url("/");
    std::fs::write(&urls_file, format!("{url}\n")).unwrap();

    let out = dir.join("out");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--contacts",
        "--out",
        out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let contacts_csv = std::fs::read_to_string(out.join("contacts.csv")).expect("contacts.csv");
    let mut lines = contacts_csv.lines();
    assert_eq!(lines.next().unwrap(), "url,kind,value,label,evidence");
    let rows: Vec<&str> = lines.collect();
    assert_eq!(rows.len(), 3, "unexpected contacts.csv:\n{contacts_csv}");
    assert!(rows
        .iter()
        .any(|r| r.starts_with(&format!("{url},role_email,info@acme-test.nl,email,"))));
    assert!(rows.iter().any(|r| r.starts_with(&format!(
        "{url},social,https://www.facebook.com/acmebiz,facebook,"
    ))));
    assert!(rows
        .iter()
        .any(|r| r.starts_with(&format!("{url},company_id,12345678,KvK,"))));

    let internal = std::fs::read_to_string(out.join("internal.csv")).unwrap();
    let mut int_lines = internal.lines();
    let header: Vec<&str> = int_lines.next().unwrap().split(',').collect();
    let role_col = header
        .iter()
        .position(|&h| h == "Role Emails")
        .expect("Role Emails column");
    let social_col = header
        .iter()
        .position(|&h| h == "Social Profiles")
        .expect("Social Profiles column");
    let row: Vec<&str> = int_lines
        .find(|l| l.starts_with(&format!("{url},")))
        .unwrap()
        .split(',')
        .collect();
    assert_eq!(
        row[row.len() - (header.len() - role_col)],
        "info@acme-test.nl"
    );
    assert_eq!(
        row[row.len() - (header.len() - social_col)],
        "https://www.facebook.com/acmebiz"
    );

    for entry in std::fs::read_dir(&out).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let bytes = std::fs::read(&path).unwrap();
            let text = if path.extension().is_some_and(|e| e == "shoutingtoad") {
                use std::io::Read;
                let mut dec = flate2::read::GzDecoder::new(&bytes[..]);
                let mut s = String::new();
                if dec.read_to_string(&mut s).is_ok() {
                    s
                } else {
                    String::from_utf8_lossy(&bytes).into_owned()
                }
            } else {
                String::from_utf8_lossy(&bytes).into_owned()
            };
            assert!(
                !text.contains("john.doe@acme-test.nl") && !text.contains("john.doe@"),
                "personal email leaked into {}",
                path.display()
            );
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn contacts_off_by_default() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        let body = format!(
            r#"<!DOCTYPE html><html lang="en"><head><title>No Contacts {b}</title></head><body>
                <a href="mailto:info@acme-test.nl">Info</a>
                <a href="https://www.facebook.com/acmebiz">Facebook</a>
                <p>KvK: 12345678</p>
            </body></html>"#
        );
        s.insert("/".into(), html(body));
        s
    });

    let dir = out_dir("contacts_default_off");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_file = dir.join("urls.txt");
    let url = srv.url("/");
    std::fs::write(&urls_file, format!("{url}\n")).unwrap();

    let out = dir.join("out");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(
        !out.join("contacts.csv").exists(),
        "contacts.csv must not be written without --contacts"
    );

    let internal = std::fs::read_to_string(out.join("internal.csv")).unwrap();
    let mut int_lines = internal.lines();
    let header: Vec<&str> = int_lines.next().unwrap().split(',').collect();
    let role_col = header
        .iter()
        .position(|&h| h == "Role Emails")
        .expect("Role Emails column");
    let social_col = header
        .iter()
        .position(|&h| h == "Social Profiles")
        .expect("Social Profiles column");
    let row: Vec<&str> = int_lines
        .find(|l| l.starts_with(&format!("{url},")))
        .unwrap()
        .split(',')
        .collect();
    assert_eq!(row[row.len() - (header.len() - role_col)], "");
    assert_eq!(row[row.len() - (header.len() - social_col)], "");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn follow_hreflang_writes_csv() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        s.insert(
            "/robots.txt".into(),
            Route::new(200, "text/plain", "User-agent: *\nAllow: /\n"),
        );
        s.insert(
            "/en".into(),
            Doc::good(b, "/en", "English")
                .head(format!(
                    r#"<link rel="alternate" hreflang="en" href="{b}/en">"#
                ))
                .head(format!(
                    r#"<link rel="alternate" hreflang="nl" href="{b}/nl">"#
                ))
                .head(format!(
                    r#"<link rel="alternate" hreflang="de" href="{b}/de">"#
                ))
                .route(),
        );
        s.insert(
            "/nl".into(),
            Doc::good(b, "/nl", "Nederlands")
                .lang(Some("nl"))
                .head(format!(
                    r#"<link rel="alternate" hreflang="en" href="{b}/en">"#
                ))
                .head(format!(
                    r#"<link rel="alternate" hreflang="nl" href="{b}/nl">"#
                ))
                .route(),
        );
        s.insert("/de".into(), error(404));
        s
    });

    let dir = out_dir("follow_hreflang_writes");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_file = dir.join("urls.txt");
    let en_url = srv.url("/en");
    let nl_url = srv.url("/nl");
    let de_url = srv.url("/de");
    std::fs::write(&urls_file, format!("{en_url}\n")).unwrap();

    let out = dir.join("out");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--follow-hreflang",
        "--out",
        out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let csv = std::fs::read_to_string(out.join("hreflang.csv")).expect("hreflang.csv written");
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(
        lines[0],
        "url,hreflang,alternate_url,alt_status,alt_indexable,alt_self_canonical,return_link,code_valid"
    );
    assert_eq!(lines.len(), 4, "header + 3 rows from /en:\n{csv}");
    assert_eq!(
        lines[1],
        format!("{en_url},en,{en_url},200,true,true,true,true")
    );
    assert_eq!(
        lines[2],
        format!("{en_url},nl,{nl_url},200,true,true,true,true")
    );
    assert_eq!(
        lines[3],
        format!("{en_url},de,{de_url},404,false,,false,true")
    );

    let internal = std::fs::read_to_string(out.join("internal.csv")).unwrap();
    assert!(
        internal
            .lines()
            .any(|l| l.starts_with(&format!("{nl_url},"))),
        "internal.csv must list /nl:\n{internal}"
    );
    assert!(
        internal
            .lines()
            .any(|l| l.starts_with(&format!("{de_url},"))),
        "internal.csv must list /de:\n{internal}"
    );

    let crawl = Crawl::load(&out.join("crawl.shoutingtoad")).unwrap();
    assert_eq!(
        crawl
            .pages
            .iter()
            .find(|p| p.url == nl_url)
            .and_then(|p| p.source),
        Some(Source::Hreflang)
    );
    assert_eq!(
        crawl
            .pages
            .iter()
            .find(|p| p.url == de_url)
            .and_then(|p| p.source),
        Some(Source::Hreflang)
    );

    let issue_urls = std::fs::read_to_string(out.join("issue_urls.csv")).unwrap();
    assert!(
        issue_urls
            .lines()
            .any(|l| l.starts_with("hreflang.to_error,") && l.ends_with(&en_url)),
        "expected hreflang.to_error for {en_url}:\n{issue_urls}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn follow_hreflang_off_by_default() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        s.insert(
            "/robots.txt".into(),
            Route::new(200, "text/plain", "User-agent: *\nAllow: /\n"),
        );
        s.insert(
            "/en".into(),
            Doc::good(b, "/en", "English")
                .head(format!(
                    r#"<link rel="alternate" hreflang="en" href="{b}/en">"#
                ))
                .head(format!(
                    r#"<link rel="alternate" hreflang="nl" href="{b}/nl">"#
                ))
                .route(),
        );
        s.insert("/nl".into(), Doc::good(b, "/nl", "Nederlands").route());
        s
    });

    let dir = out_dir("follow_hreflang_off");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_file = dir.join("urls.txt");
    std::fs::write(&urls_file, format!("{}\n", srv.url("/en"))).unwrap();

    let out = dir.join("out");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(!out.join("hreflang.csv").exists());
    assert_eq!(srv.requests_to("/nl"), 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn follow_hreflang_does_not_chain() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        s.insert(
            "/robots.txt".into(),
            Route::new(200, "text/plain", "User-agent: *\nAllow: /\n"),
        );
        s.insert(
            "/en".into(),
            Doc::good(b, "/en", "English")
                .head(format!(
                    r#"<link rel="alternate" hreflang="nl" href="{b}/nl">"#
                ))
                .route(),
        );
        s.insert(
            "/nl".into(),
            Doc::good(b, "/nl", "Nederlands")
                .lang(Some("nl"))
                .head(format!(
                    r#"<link rel="alternate" hreflang="en" href="{b}/en">"#
                ))
                .head(format!(
                    r#"<link rel="alternate" hreflang="fr" href="{b}/fr">"#
                ))
                .route(),
        );
        s.insert("/fr".into(), Doc::good(b, "/fr", "Francais").route());
        s
    });

    let dir = out_dir("follow_hreflang_no_chain");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_file = dir.join("urls.txt");
    let en_url = srv.url("/en");
    std::fs::write(&urls_file, format!("{en_url}\n")).unwrap();

    let out = dir.join("out");
    let (code, stdout, stderr) = run(&[
        "list",
        urls_file.to_str().unwrap(),
        "--follow-hreflang",
        "--out",
        out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert_eq!(srv.requests_to("/nl"), 1);
    assert_eq!(srv.requests_to("/fr"), 0);

    let csv = std::fs::read_to_string(out.join("hreflang.csv")).unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 2, "header + 1 row from /en only:\n{csv}");
    assert!(lines[1].starts_with(&format!("{en_url},nl,")));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sample_from_csv() {
    let dir = out_dir("sample_csv");
    std::fs::create_dir_all(&dir).unwrap();
    let csv = dir.join("pages.csv");
    std::fs::write(
        &csv,
        "Address,Status Code,Title 1\n\
         https://example.com/1,404,Missing 1\n\
         https://example.com/2,200,Live\n\
         https://example.com/3,404,Missing 2\n\
         https://example.com/4,404,Missing 3\n\
         https://example.com/5,404,Missing 4\n",
    )
    .unwrap();

    let args = [
        "sample",
        csv.to_str().unwrap(),
        "--where",
        "Status Code=404",
        "-n",
        "2",
        "--seed",
        "3",
    ];
    let (c1, out1, err1) = run(&args);
    let (c2, out2, err2) = run(&args);
    assert_eq!(c1, 0, "{out1}\n{err1}");
    assert_eq!(c2, 0, "{out2}\n{err2}");
    assert_eq!(out1, out2);
    let lines: Vec<&str> = out1.lines().collect();
    assert_eq!(lines.len(), 3, "header + 2 data rows:\n{out1}");
    assert!(
        err1.contains("Matched 4 rows, sampled 2 (seed 3)"),
        "{err1}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sample_from_crawl_file() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        s.insert("/".into(), Doc::good(b, "/", "Toad Shop home").route());
        s.insert(
            "/about".into(),
            Doc::good(b, "/about", "About our pond shop").route(),
        );
        s
    });
    let dir = out_dir("sample_crawl");
    std::fs::create_dir_all(&dir).unwrap();
    let urls = dir.join("urls.txt");
    let u_home = srv.url("/");
    let u_about = srv.url("/about");
    std::fs::write(&urls, format!("{u_home}\n{u_about}\n")).unwrap();

    let out = dir.join("out");
    let (code, stdout, stderr) = run(&[
        "list",
        urls.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let crawl_file = out.join("crawl.shoutingtoad");
    let (code, stdout, stderr) = run(&[
        "sample",
        crawl_file.to_str().unwrap(),
        "--where",
        "Status Code=200",
        "-n",
        "1",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "header + 1 data row:\n{stdout}");
    let row = lines[1];
    assert!(
        row.starts_with(&format!("{u_home},")) || row.starts_with(&format!("{u_about},")),
        "expected sampled Address to be one of the listed URLs:\n{stdout}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sample_recheck_adds_columns() {
    let srv = Server::start(|b, _, _| clean_site(b));
    let dir = out_dir("sample_recheck");
    std::fs::create_dir_all(&dir).unwrap();

    let live_url = srv.url("/about");
    let unchanged_csv = dir.join("unchanged.csv");
    std::fs::write(
        &unchanged_csv,
        format!("Address,Status Code,Title 1\n{live_url},200,About our pond shop - Toad Shop Fixture Guide\n"),
    )
    .unwrap();
    let (code, stdout, stderr) = run(&["sample", unchanged_csv.to_str().unwrap(), "--recheck"]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{stdout}");
    assert!(
        lines[0].ends_with(
            ",new_status,new_final_url,new_title,new_h1,new_canonical,new_word_count,new_error_class,changed"
        ),
        "header: {}",
        lines[0]
    );
    let cells: Vec<&str> = lines[1].split(',').collect();
    assert_eq!(cells[3], "200", "new_status: {stdout}");
    assert_eq!(cells[4], live_url, "new_final_url: {stdout}");
    assert_eq!(cells[10], "false", "changed: {stdout}");
    assert!(stderr.contains("Rechecked 1: 0 changed"), "{stderr}");

    let changed_csv = dir.join("changed.csv");
    std::fs::write(
        &changed_csv,
        format!("Address,Status Code,Title 1\n{live_url},404,About our pond shop\n"),
    )
    .unwrap();
    let (code, stdout, stderr) = run(&["sample", changed_csv.to_str().unwrap(), "--recheck"]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{stdout}");
    let cells: Vec<&str> = lines[1].split(',').collect();
    assert_eq!(cells[3], "200", "new_status: {stdout}");
    assert_eq!(cells[10], "true", "changed: {stdout}");
    assert!(stderr.contains("Rechecked 1: 1 changed"), "{stderr}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn export_bundles_writes_one_file_per_page() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        s.insert(
            "/".into(),
            Doc::good(b, "/", "Toad Home")
                .drop("<meta name=\"description\"")
                .body(r#"<img src="/logo.png" alt="Toad logo" width="64" height="64"><a href="/about">About</a>"#)
                .route(),
        );
        s.insert(
            "/about".into(),
            Doc::good(b, "/about", "About Toads").route(),
        );
        s.insert("/logo.png".into(), file("image/png", b"PNGDATA".to_vec()));
        s
    });
    let dir = out_dir("export_bundles_ok");
    std::fs::create_dir_all(&dir).unwrap();
    let urls = dir.join("urls.txt");
    std::fs::write(&urls, format!("{}\n{}\n", srv.url("/"), srv.url("/about"))).unwrap();

    let crawl_out = dir.join("crawl");
    let (code, stdout, stderr) = run(&[
        "list",
        urls.to_str().unwrap(),
        "--out",
        crawl_out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let bundles_dir = dir.join("bundles");
    let crawl_file = crawl_out.join("crawl.shoutingtoad");
    let (code, stdout, stderr) = run(&[
        "export-bundles",
        crawl_file.to_str().unwrap(),
        "--out",
        bundles_dir.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(stdout.contains("Wrote 2 bundles to"), "{stdout}");

    let index_raw = std::fs::read_to_string(bundles_dir.join("index.json")).unwrap();
    let index: serde_json::Value = serde_json::from_str(&index_raw).unwrap();
    let arr = index.as_array().unwrap();
    assert_eq!(arr.len(), 2, "{index}");

    let home_entry = arr
        .iter()
        .find(|e| e["url"].as_str() == Some(srv.url("/").as_str()))
        .expect("home entry in index.json");
    let bundle_raw =
        std::fs::read_to_string(bundles_dir.join(home_entry["file"].as_str().unwrap())).unwrap();
    let bundle: serde_json::Value = serde_json::from_str(&bundle_raw).unwrap();
    assert!(
        bundle["title"]
            .as_str()
            .is_some_and(|t| t.contains("Toad Home")),
        "{bundle}"
    );
    assert_eq!(bundle["images"][0]["alt"], "Toad logo");
    assert!(
        bundle["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == "description.missing"),
        "{bundle}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn page_data_joins_exports_to_a_saved_crawl() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        s.insert(
            "/".into(),
            Doc::good(b, "/", "Toad Home")
                .body(r#"<a href="/about">About</a>"#)
                .route(),
        );
        s.insert(
            "/about".into(),
            Doc::good(b, "/about", "About Toads").route(),
        );
        s
    });
    let dir = out_dir("page_data");
    std::fs::create_dir_all(&dir).unwrap();
    let crawl_out = dir.join("crawl");
    let (code, stdout, stderr) = run(&[
        "crawl",
        &srv.url("/"),
        "--out",
        crawl_out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let gsc = dir.join("Pages.csv");
    std::fs::write(
        &gsc,
        format!(
            "Top pages,Clicks,Impressions,CTR,Position\n{},12,400,3%,4.2\n{},5,50,10%,2\n",
            srv.url("/"),
            srv.url("/old-page")
        ),
    )
    .unwrap();
    let ga4 = dir.join("ga4.csv");
    std::fs::write(
        &ga4,
        "# Pages\n\nLanding page,Sessions\n,31\n/,30\n/old-page,1\n",
    )
    .unwrap();
    let crawl_file = crawl_out.join("crawl.shoutingtoad");
    let out = dir.join("page-data.csv");
    let (code, stdout, stderr) = run(&[
        "page-data",
        crawl_file.to_str().unwrap(),
        "--gsc",
        gsc.to_str().unwrap(),
        "--ga4",
        ga4.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(
        stderr.contains("Wrote 3 rows to") && stderr.contains("not in the crawl: 1)"),
        "{stderr}"
    );
    let csv = std::fs::read_to_string(&out).unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 4, "{csv}");
    assert!(lines[0].starts_with("URL,In Crawl,Status,"), "{csv}");
    assert!(
        lines[1].starts_with(&format!("{},yes,200,Indexable,", srv.url("/")))
            && lines[1].contains(",Security: HTTP URLs")
            && lines[1].ends_with(",12,400,3,4.2,30,,"),
        "{csv}"
    );
    assert_eq!(
        lines[2],
        format!("{},no,,,,,,,5,50,10,2,1,,", srv.url("/old-page"))
    );
    assert!(
        lines[3].starts_with(&format!("{},yes,200,", srv.url("/about")))
            && lines[3].ends_with(",,,,,,,"),
        "{csv}"
    );

    let (code, _, stderr) = run(&["page-data", crawl_file.to_str().unwrap()]);
    assert_eq!(code, 1);
    assert!(stderr.contains("needs at least one export"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn export_bundles_skips_non_html() {
    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        s.insert(
            "/".into(),
            Doc::good(b, "/", "Only Html")
                .body(r#"<img src="/pic.png" alt="Pic" width="10" height="10">"#)
                .route(),
        );
        s.insert("/pic.png".into(), file("image/png", b"PNG".to_vec()));
        s.insert("/missing".into(), error(404));
        s
    });
    let dir = out_dir("export_bundles_skip");
    std::fs::create_dir_all(&dir).unwrap();
    let urls = dir.join("urls.txt");
    std::fs::write(
        &urls,
        format!(
            "{}\n{}\n{}\n",
            srv.url("/"),
            srv.url("/pic.png"),
            srv.url("/missing")
        ),
    )
    .unwrap();

    let crawl_out = dir.join("crawl");
    let (code, stdout, stderr) = run(&[
        "list",
        urls.to_str().unwrap(),
        "--out",
        crawl_out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let bundles_dir = dir.join("bundles");
    let (code, stdout, stderr) = run(&[
        "export-bundles",
        crawl_out.join("crawl.shoutingtoad").to_str().unwrap(),
        "--out",
        bundles_dir.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");
    assert!(stdout.contains("Wrote 1 bundles to"), "{stdout}");

    let index: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(bundles_dir.join("index.json")).unwrap())
            .unwrap();
    let arr = index.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["url"], srv.url("/"));

    let files: Vec<_> = std::fs::read_dir(&bundles_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(files.len(), 2, "only index.json and 1 bundle: {files:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn scan_json_is_valid_and_writes_nothing() {
    let srv = Server::start(|b, _, _| clean_site(b));
    let work = out_dir("scan_clean_cwd");
    std::fs::create_dir_all(&work).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_shouting-toad"))
        .current_dir(&work)
        .args(["scan", &srv.url("/"), "--json"])
        .output()
        .expect("binary runs");
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON on stdout");
    assert_eq!(v["url"], srv.url("/"));
    assert!(v["scanned_at"].is_string(), "{v}");
    let pages = v["pages"].as_array().expect("pages array");
    assert!((1..=3).contains(&pages.len()), "pages: {pages:?}");
    let p0 = &pages[0];
    for key in [
        "url",
        "status",
        "final_url",
        "title",
        "meta_description",
        "h1_count",
        "word_count",
        "indexable",
        "issues",
        "tech",
        "business",
        "schema_types",
    ] {
        assert!(p0.get(key).is_some(), "missing page key '{key}': {p0}");
    }
    assert!(v["issues"]["high"].is_u64(), "{v}");
    assert!(v["issues"]["medium"].is_u64(), "{v}");
    assert!(v["issues"]["low"].is_u64(), "{v}");
    assert!(v["issues"]["top"].is_array(), "{v}");
    assert_eq!(v["site"]["robots_txt"], 200);
    assert!(v["site"]["sitemap_urls"].is_null(), "{v}");
    assert_eq!(v["site"]["https"], false);
    assert!(v["site"]["tls_error_class"].is_null(), "{v}");

    let entries: Vec<_> = std::fs::read_dir(&work).unwrap().collect();
    assert!(
        entries.is_empty(),
        "scan must not write files to working directory"
    );

    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn scan_bad_url_exits_1() {
    let (code, _, stderr) = run(&["scan", "://bad-url"]);
    assert_eq!(code, 1, "{stderr}");
}

#[test]
fn scan_pages_range_is_checked() {
    for bad in ["0", "11", "abc"] {
        let (code, _, stderr) = run(&["scan", "https://example.com", "--pages", bad]);
        assert_eq!(code, 1, "--pages {bad} should exit 1: {stderr}");
    }
}

fn warc_http_record(url: &str, date: &str, status: u16, reason: &str, html: &str) -> Vec<u8> {
    use std::io::Write;
    let mut http = Vec::new();
    write!(
        http,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
        html.len(),
        html
    )
    .unwrap();
    let mut rec = Vec::new();
    write!(
        rec,
        "WARC/1.0\r\n\
         WARC-Type: response\r\n\
         WARC-Target-URI: {url}\r\n\
         WARC-Date: {date}\r\n\
         Content-Type: application/http; msgtype=response\r\n\
         Content-Length: {}\r\n\
         \r\n",
        http.len()
    )
    .unwrap();
    rec.extend_from_slice(&http);
    rec.extend_from_slice(b"\r\n\r\n");
    rec
}

#[test]
fn list_warc_audits_every_url() {
    let dir = out_dir("list_warc");
    std::fs::create_dir_all(&dir).unwrap();
    let warc_path = dir.join("site.warc");
    let out = dir.join("out");

    let url_a = "https://example.com/a";
    let url_b = "https://example.com/b";
    let html_a = format!(
        "<!doctype html><html><head><title>Page A</title><meta name=\"description\" content=\"Desc A\"></head><body><h1>A</h1><a href=\"{url_b}\">B</a></body></html>"
    );
    let html_b = format!(
        "<!doctype html><html><head><title>Page B</title><meta name=\"description\" content=\"Desc B\"></head><body><h1>B</h1><a href=\"{url_a}\">A</a></body></html>"
    );
    let mut warc = Vec::new();
    warc.extend_from_slice(&warc_http_record(
        url_a,
        "2024-03-15T10:20:30Z",
        200,
        "OK",
        &html_a,
    ));
    warc.extend_from_slice(&warc_http_record(
        url_b,
        "2024-03-15T10:21:00Z",
        200,
        "OK",
        &html_b,
    ));
    std::fs::write(&warc_path, &warc).unwrap();

    let (code, stdout, stderr) = run(&[
        "list",
        "--warc",
        warc_path.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let internal = std::fs::read_to_string(out.join("internal.csv")).unwrap();
    let mut lines = internal.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let status_col = header
        .iter()
        .position(|&h| h == "Status Code")
        .expect("Status Code column");
    let ts_col = header
        .iter()
        .position(|&h| h == "Archive Timestamp")
        .expect("Archive Timestamp column");

    for (u, expected_ts) in [(url_a, "20240315102030"), (url_b, "20240315102100")] {
        let row: Vec<&str> = lines
            .clone()
            .find(|l| l.starts_with(&format!("{u},")))
            .unwrap_or_else(|| panic!("missing {u} in internal.csv:\n{internal}"))
            .split(',')
            .collect();
        assert_eq!(row[status_col], "200", "{u}");
        assert_eq!(row[row.len() - (header.len() - ts_col)], expected_ts, "{u}");
    }

    let run_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out.join("run.json")).unwrap()).unwrap();
    assert_eq!(run_json["backend"], "warc");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn list_warc_gz_works() {
    use flate2::{write::GzEncoder, Compression};
    use std::io::Write;

    let dir = out_dir("list_warc_gz");
    std::fs::create_dir_all(&dir).unwrap();
    let warc_path = dir.join("site.warc.gz");
    let out = dir.join("out");

    let url_a = "https://example.com/gz-a";
    let url_b = "https://example.com/gz-b";
    let r1 = warc_http_record(
        url_a,
        "2024-05-01T01:02:03Z",
        200,
        "OK",
        "<html><head><title>GZ A</title></head><body><h1>GZ A</h1></body></html>",
    );
    let r2 = warc_http_record(
        url_b,
        "2024-05-01T01:02:04Z",
        200,
        "OK",
        "<html><head><title>GZ B</title></head><body><h1>GZ B</h1></body></html>",
    );
    let mut gz = Vec::new();
    for rec in [r1, r2] {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&rec).unwrap();
        gz.extend_from_slice(&enc.finish().unwrap());
    }
    std::fs::write(&warc_path, &gz).unwrap();

    let (code, stdout, stderr) = run(&[
        "list",
        "--warc",
        warc_path.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let internal = std::fs::read_to_string(out.join("internal.csv")).unwrap();
    assert!(internal.contains(url_a), "{internal}");
    assert!(internal.contains(url_b), "{internal}");
    assert!(internal.contains("20240501010203"), "{internal}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn list_warc_with_url_list_reports_missing() {
    let dir = out_dir("list_warc_urls");
    std::fs::create_dir_all(&dir).unwrap();
    let warc_path = dir.join("site.warc");
    let urls_path = dir.join("urls.txt");
    let out = dir.join("out");

    let url_present = "https://example.com/present";
    let url_missing = "https://example.com/missing";
    let warc = warc_http_record(
        url_present,
        "2024-06-10T08:09:10Z",
        200,
        "OK",
        "<html><head><title>Here</title></head><body><h1>Here</h1></body></html>",
    );
    std::fs::write(&warc_path, &warc).unwrap();
    std::fs::write(&urls_path, format!("{url_present}\n{url_missing}\n")).unwrap();

    let (code, stdout, stderr) = run(&[
        "list",
        urls_path.to_str().unwrap(),
        "--warc",
        warc_path.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--quiet",
    ]);
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let internal = std::fs::read_to_string(out.join("internal.csv")).unwrap();
    let mut lines = internal.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let status_col = header
        .iter()
        .position(|&h| h == "Status Code")
        .expect("Status Code column");
    let text_col = header
        .iter()
        .position(|&h| h == "Status")
        .expect("Status column");

    let row_present: Vec<&str> = lines
        .clone()
        .find(|l| l.starts_with(&format!("{url_present},")))
        .unwrap_or_else(|| panic!("missing {url_present}:\n{internal}"))
        .split(',')
        .collect();
    assert_eq!(row_present[status_col], "200");

    let row_missing: Vec<&str> = lines
        .find(|l| l.starts_with(&format!("{url_missing},")))
        .unwrap_or_else(|| panic!("missing {url_missing}:\n{internal}"))
        .split(',')
        .collect();
    assert_eq!(row_missing[status_col], "404");
    assert_eq!(row_missing[text_col], "Not in the saved pages");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn warc_conflicts_with_wayback_exit_1() {
    let dir = out_dir("warc_conflict");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_path = dir.join("urls.txt");
    std::fs::write(&urls_path, "https://example.com/\n").unwrap();

    let (code, _, stderr) = run(&[
        "list",
        urls_path.to_str().unwrap(),
        "--warc",
        "a.warc",
        "--wayback",
        "2024",
    ]);
    assert_eq!(code, 1, "{stderr}");
    assert!(
        stderr.contains("--warc") && stderr.contains("--wayback"),
        "{stderr}"
    );

    let (code2, _, stderr2) = run(&[
        "list",
        urls_path.to_str().unwrap(),
        "--warc",
        "a.warc",
        "--from-store",
        "store_dir",
    ]);
    assert_eq!(code2, 1, "{stderr2}");
    assert!(
        stderr2.contains("--warc") && stderr2.contains("--from-store"),
        "{stderr2}"
    );

    let (code_h, stdout_h, _) = run(&["list", "--help"]);
    assert_eq!(code_h, 0);
    assert!(stdout_h.contains("--warc"), "{stdout_h}");

    let _ = std::fs::remove_dir_all(&dir);
}

fn gzip_bytes(raw: &[u8]) -> Vec<u8> {
    use flate2::{write::GzEncoder, Compression};
    use std::io::Write;
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(raw).unwrap();
    enc.finish().unwrap()
}

#[test]
fn list_cc_index_audits_urls() {
    let url_a = "https://example.com/cc-a";
    let ts_a = "20231128102030";
    let html_a = "<!doctype html><html><head><title>CC Page A</title><meta name=\"description\" content=\"CC desc\"></head><body><h1>CC A</h1></body></html>";
    let warc_gz = gzip_bytes(&warc_http_record(
        url_a,
        "2023-11-28T10:20:30Z",
        200,
        "OK",
        html_a,
    ));
    let filename = "crawl-data/CC-MAIN-2023-50/segments/1/warc/part-00000.warc.gz";
    let offset = 2048u64;
    let length = warc_gz.len() as u64;
    let index_line = format!(
        r#"{{"url":"{url_a}","timestamp":"{ts_a}","status":"200","mime":"text/html","filename":"{filename}","offset":"{offset}","length":"{length}","digest":"D1"}}"#
    );

    let index_srv = Server::start(move |_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/CC-MAIN-2023-50-index".into(),
            Route::new(200, "application/json", index_line),
        );
        s
    });
    let data_srv = Server::start(move |_, _, _| {
        let mut s = Site::new();
        s.insert(
            format!("/{filename}"),
            Route::new(206, "application/octet-stream", warc_gz),
        );
        s
    });

    let dir = out_dir("list_cc_index");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_path = dir.join("urls.txt");
    std::fs::write(&urls_path, format!("{url_a}\n")).unwrap();
    let out = dir.join("out");

    let (code, stdout, stderr) = run_env(
        &[
            "list",
            "--cc-index",
            "CC-MAIN-2023-50",
            "--urls",
            urls_path.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--quiet",
        ],
        &[
            ("SHOUTINGTOAD_CC_INDEX_BASE", &index_srv.base),
            ("SHOUTINGTOAD_CC_DATA_BASE", &data_srv.base),
            ("SHOUTINGTOAD_CC_PAUSE_MS", "5"),
        ],
    );
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let internal = std::fs::read_to_string(out.join("internal.csv")).unwrap();
    let mut lines = internal.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let status_col = header
        .iter()
        .position(|&h| h == "Status Code")
        .expect("Status Code column");
    let ts_col = header
        .iter()
        .position(|&h| h == "Archive Timestamp")
        .expect("Archive Timestamp column");
    let source_col = header
        .iter()
        .position(|&h| h == "Source")
        .expect("Source column");
    let row: Vec<&str> = lines
        .find(|l| l.starts_with(&format!("{url_a},")))
        .unwrap_or_else(|| panic!("missing {url_a} in internal.csv:\n{internal}"))
        .split(',')
        .collect();
    assert_eq!(row[status_col], "200");
    assert_eq!(row[row.len() - (header.len() - ts_col)], ts_a);
    assert_eq!(row[row.len() - (header.len() - source_col)], "commoncrawl");

    let run_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out.join("run.json")).unwrap()).unwrap();
    assert_eq!(run_json["backend"], "commoncrawl");
    assert_eq!(run_json["settings"]["threads"], 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn list_cc_index_missing_url_reported() {
    let url_present = "https://example.com/present";
    let url_missing = "https://example.com/missing";
    let ts = "20231128110000";
    let warc_gz = gzip_bytes(&warc_http_record(
        url_present,
        "2023-11-28T11:00:00Z",
        200,
        "OK",
        "<html><head><title>Present</title></head><body><h1>Present</h1></body></html>",
    ));
    let filename = "crawl-data/CC-MAIN-2023-50/segments/2/warc/part-00001.warc.gz";
    let len = warc_gz.len() as u64;
    let index_line = format!(
        r#"{{"url":"{url_present}","timestamp":"{ts}","status":"200","mime":"text/html","filename":"{filename}","offset":"0","length":"{len}","digest":"D1"}}"#
    );

    let index_srv = Server::start(move |_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/CC-MAIN-2023-50-index?url=https%3A%2F%2Fexample.com%2Fpresent&output=json&limit=50"
                .into(),
            Route::new(200, "application/json", index_line),
        );
        s
    });
    let data_srv = Server::start(move |_, _, _| {
        let mut s = Site::new();
        s.insert(
            format!("/{filename}"),
            Route::new(206, "application/octet-stream", warc_gz),
        );
        s
    });

    let dir = out_dir("list_cc_missing");
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("out");

    let (code, stdout, stderr) = run_env(
        &[
            "list",
            "--cc-index",
            "CC-MAIN-2023-50",
            url_present,
            url_missing,
            "--out",
            out.to_str().unwrap(),
            "--quiet",
        ],
        &[
            ("SHOUTINGTOAD_CC_INDEX_BASE", &index_srv.base),
            ("SHOUTINGTOAD_CC_DATA_BASE", &data_srv.base),
            ("SHOUTINGTOAD_CC_PAUSE_MS", "5"),
        ],
    );
    assert_eq!(code, 0, "{stdout}\n{stderr}");

    let internal = std::fs::read_to_string(out.join("internal.csv")).unwrap();
    let mut lines = internal.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let status_col = header
        .iter()
        .position(|&h| h == "Status Code")
        .expect("Status Code column");
    let text_col = header
        .iter()
        .position(|&h| h == "Status")
        .expect("Status column");
    let source_col = header
        .iter()
        .position(|&h| h == "Source")
        .expect("Source column");

    let row_missing: Vec<&str> = lines
        .find(|l| l.starts_with(&format!("{url_missing},")))
        .unwrap_or_else(|| panic!("missing {url_missing} in internal.csv:\n{internal}"))
        .split(',')
        .collect();
    assert_eq!(row_missing[status_col], "404");
    assert_eq!(row_missing[text_col], "Not in the saved pages");
    assert_eq!(
        row_missing[row_missing.len() - (header.len() - source_col)],
        "commoncrawl"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cc_index_conflicts_with_warc_exit_1() {
    let dir = out_dir("cc_conflict");
    std::fs::create_dir_all(&dir).unwrap();
    let urls_path = dir.join("urls.txt");
    std::fs::write(&urls_path, "https://example.com/\n").unwrap();

    let (code, _, stderr) = run(&[
        "list",
        urls_path.to_str().unwrap(),
        "--cc-index",
        "CC-MAIN-2023-50",
        "--warc",
        "a.warc",
    ]);
    assert_eq!(code, 1, "{stderr}");
    assert!(
        stderr.contains("--cc-index") && stderr.contains("--warc"),
        "{stderr}"
    );

    let (code_wb, _, stderr_wb) = run(&[
        "list",
        urls_path.to_str().unwrap(),
        "--cc-index",
        "CC-MAIN-2023-50",
        "--wayback",
        "2023",
    ]);
    assert_eq!(code_wb, 1, "{stderr_wb}");
    assert!(
        stderr_wb.contains("--cc-index") && stderr_wb.contains("--wayback"),
        "{stderr_wb}"
    );

    let (code_st, _, stderr_st) = run(&[
        "list",
        urls_path.to_str().unwrap(),
        "--cc-index",
        "CC-MAIN-2023-50",
        "--from-store",
        "store_dir",
    ]);
    assert_eq!(code_st, 1, "{stderr_st}");
    assert!(
        stderr_st.contains("--cc-index") && stderr_st.contains("--from-store"),
        "{stderr_st}"
    );

    let (code_bad, _, stderr_bad) = run(&[
        "list",
        urls_path.to_str().unwrap(),
        "--cc-index",
        "not-a-crawl",
    ]);
    assert_eq!(code_bad, 1, "{stderr_bad}");
    assert!(stderr_bad.contains("CC-MAIN-"), "{stderr_bad}");

    let (code_h, stdout_h, _) = run(&["list", "--help"]);
    assert_eq!(code_h, 0);
    assert!(stdout_h.contains("--cc-index"), "{stdout_h}");
    assert!(stdout_h.contains("--urls"), "{stdout_h}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn list_cc_index_rate_limited_exits_4() {
    let index_srv = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/CC-MAIN-2023-50-index".into(),
            Route::new(503, "text/plain", "SlowDown"),
        );
        s
    });
    let dir = out_dir("list_cc_rl");
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("out");

    let (code, _, stderr) = run_env(
        &[
            "list",
            "--cc-index",
            "CC-MAIN-2023-50",
            "https://example.com/",
            "--out",
            out.to_str().unwrap(),
            "--quiet",
        ],
        &[
            ("SHOUTINGTOAD_CC_INDEX_BASE", &index_srv.base),
            ("SHOUTINGTOAD_CC_DATA_BASE", &index_srv.base),
            ("SHOUTINGTOAD_CC_PAUSE_MS", "5"),
        ],
    );
    assert_eq!(code, 4, "{stderr}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// One connection per host stays open for a while, so a long list used to run out of files and
/// report the rest as broken links and dead domains.
#[cfg(target_os = "linux")]
#[test]
fn a_list_of_many_hosts_survives_a_low_open_file_limit() {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut conn = conn;
                let mut line = String::new();
                // keep-alive: answer every request on the connection
                while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                    if line == "\r\n" {
                        let _ = conn.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 13\r\n\r\n<h1>Toad</h1>",
                        );
                    }
                    line.clear();
                }
            });
        }
    });

    let dir = out_dir("many_hosts");
    std::fs::create_dir_all(&dir).unwrap();
    let urls = dir.join("urls.txt");
    let list: String = (0..300)
        .map(|i| format!("http://127.0.{}.{}:{port}/\n", i / 250 + 1, i % 250 + 1))
        .collect();
    std::fs::write(&urls, list).unwrap();
    let out = std::process::Command::new("sh")
        .args(["-c", "ulimit -Sn 128; exec \"$0\" \"$@\""])
        .arg(env!("CARGO_BIN_EXE_shouting-toad"))
        .args(["list", urls.to_str().unwrap()])
        .args(["--out", dir.join("crawl").to_str().unwrap()])
        .args(["--no-external", "--no-resources", "--no-ai-bots", "--quiet"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let csv = std::fs::read_to_string(dir.join("crawl").join("internal.csv")).unwrap();
    let page = format!(":{port}/,HTML,200,OK,");
    let ok = csv.lines().filter(|l| l.contains(&page)).count();
    assert_eq!(ok, 300, "{}", csv.lines().last().unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}
