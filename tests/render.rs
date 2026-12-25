//! JavaScript rendering end to end, against a JS-heavy fixture site. Needs Chrome, Chromium or
//! Edge; without one the tests print why and pass.

mod support;

use shouting_toad::crawler::{self, Event};
use shouting_toad::render;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use support::*;

fn browser() -> bool {
    match render::find_browser("") {
        Ok(_) => true,
        Err(e) => {
            eprintln!("skipping rendering test: {e}");
            false
        }
    }
}

fn site(base: &str) -> Site {
    let mut s = Site::new();
    let page = |body: &str, head: &str| {
        // no CSP: the fixture relies on inline scripts
        html(format!(
            "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">{head}</head><body><main>{body}</main></body></html>"
        ))
        .set("Content-Security-Policy", "")
    };
    s.insert(
        "/".into(),
        page(
            &format!(
                r#"<h1>Toad shop</h1><p>A short raw intro.</p>
<p style="color:#bbb;background:#fff;font-size:16px">Faint grey text that is hard to read</p>
<div id="app"></div>
<div id="clicky" onclick="this.textContent='clicked'" style="padding:10px">Click me</div>
<a href="/good" class="nofocus">Good page</a> <a href="/slow">Slow page</a>
<style>a.nofocus:focus{{outline:none}}</style>
<script>
document.getElementById('app').innerHTML = '<p>' + 'Toads hop along the muddy bank. '.repeat(60) + '</p><a href="/js-only">A page linked only by script</a>';
document.querySelector('link[rel=canonical]').href = '{base}/other';
console.error('fixture boom');
</script>"#
            ),
            &format!("<title>JS toad shop</title><link rel=\"canonical\" href=\"{base}/\">"),
        ),
    );
    s.insert(
        "/good".into(),
        page(
            &format!(
                "<h1>Good page</h1><p style=\"color:#222\">{}</p><a href=\"/\">Home</a>",
                prose("good", 120)
            ),
            &format!("<title>Good toad page</title><link rel=\"canonical\" href=\"{base}/good\">"),
        ),
    );
    s.insert(
        "/js-only".into(),
        page(
            "<h1>Only by script</h1><p>Found after rendering.</p><a href=\"/\">Home</a>",
            &format!("<title>JS only page</title><link rel=\"canonical\" href=\"{base}/js-only\">"),
        ),
    );
    s.insert(
        "/slow".into(),
        page(
            "<h1>Slow</h1><p>Waits for a script that never arrives.</p><script src=\"/hang.js\"></script><p>After the script.</p>",
            &format!("<title>Slow toad page</title><link rel=\"canonical\" href=\"{base}/slow\">"),
        ),
    );
    // Phone layout: a wide box, crowded tiny links and small print...
    s.insert(
        "/phone-bad".into(),
        page(
            &format!(
                "<h1>Wide</h1><div id=\"wide\" style=\"width:700px\">A box that is too wide</div>\
                 <div id=\"crowd\" style=\"font-size:8px;line-height:9px\"><a href=\"/good\">one</a><br><a href=\"/\">two</a></div>\
                 <p style=\"font-size:10px\">{}</p>",
                prose("tiny", 80)
            ),
            &format!("<title>Bad on phones</title><link rel=\"canonical\" href=\"{base}/phone-bad\">"),
        ),
    );
    // ...a wide picture far down the page, loaded only on scrolling...
    s.insert(
        "/phone-image".into(),
        page(
            "<h1>Picture</h1><div style=\"height:9000px\">Tall</div><img id=\"photo\" alt=\"A toad\" loading=\"lazy\" src=\"/wide.svg\">",
            &format!("<title>Picture on phones</title><link rel=\"canonical\" href=\"{base}/phone-image\">"),
        ),
    );
    s.insert(
        "/wide.svg".into(),
        html("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"900\" height=\"60\"/>")
            .set("Content-Type", "image/svg+xml"),
    );
    // ...a page that scrolls inside a box...
    s.insert(
        "/inner-scroll".into(),
        page(
            "<div style=\"height:100vh;overflow:auto\"><h1 style=\"margin:0\">Box</h1><div style=\"height:5000px\">Tall</div></div>",
            &format!("<title>Page with its own scroll box</title><link rel=\"canonical\" href=\"{base}/inner-scroll\"><style>body{{margin:0;height:100vh;overflow:hidden}}</style>"),
        ),
    );
    // ...a page that is empty for a while after a change of width, while it rebuilds itself...
    s.insert(
        "/rebuilds".into(),
        page(
            "<h1>Rebuilds</h1><div id=\"all\" style=\"height:5000px\">Tall</div>\
             <script>let w = innerWidth; addEventListener('resize', () => { if (innerWidth === w) return; w = innerWidth;\
             all.style.display = 'none'; setTimeout(() => all.style.display = '', 12000); });</script>",
            &format!("<title>Page that rebuilds itself</title><link rel=\"canonical\" href=\"{base}/rebuilds\">"),
        ),
    );
    // ...and the same things done in ways that are fine.
    s.insert(
        "/phone-ok".into(),
        page(
            &format!(
                "<h1>Fits</h1><div style=\"overflow-x:auto\"><table style=\"width:700px\"><tr><th scope=\"col\">A table that scrolls in its own box</th></tr></table></div>\
                 <div style=\"overflow:hidden;width:300px\"><div style=\"width:900px\">A slider</div></div>\
                 <p>A sentence with <a href=\"/good\">a link</a> and <a href=\"/\">another</a> in the middle of it.</p>\
                 <p><a href=\"/good\" style=\"display:inline-block;padding:12px\">Big enough</a> <label><input type=\"checkbox\"> Yes</label></p><p>{}</p>",
                prose("fine", 80)
            ),
            &format!("<title>Fine on phones</title><link rel=\"canonical\" href=\"{base}/phone-ok\">"),
        ),
    );
    // Loading: a box pushes the page down and the largest picture is lazy; or it is a background.
    s.insert(
        "/hero.svg".into(),
        // browsers skip pictures with very little data for their size
        html(format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"900\" height=\"500\"><!--{}--><rect width=\"900\" height=\"500\" fill=\"teal\"/></svg>", "x".repeat(60_000)))
            .set("Content-Type", "image/svg+xml"),
    );
    s.insert(
        "/load-lazy".into(),
        page(
            "<p>Start</p><div id=\"late\"></div><h1>Lazy</h1><img id=\"hero\" alt=\"Hero\" loading=\"lazy\" width=\"900\" height=\"500\" src=\"/hero.svg\">\
             <script>setTimeout(() => late.style.height = '300px', 250)</script>",
            &format!("<title>Lazy hero</title><link rel=\"canonical\" href=\"{base}/load-lazy\">"),
        ),
    );
    s.insert(
        "/load-background".into(),
        page(
            "<h1>Background</h1><div id=\"banner\" style=\"width:900px;height:500px;background:url(/hero.svg)\"></div>",
            &format!("<title>Background hero</title><link rel=\"canonical\" href=\"{base}/load-background\">"),
        ),
    );
    // axe-core: a checkbox without a state, on a page that breaks what axe-core itself uses.
    s.insert(
        "/axe-bad".into(),
        page(
            "<h1>Role</h1><div role=\"checkbox\" tabindex=\"0\" id=\"state\">Yes</div><script>window.axe = 'mine'; Array.prototype.filter = null;</script>",
            &format!("<title>Broken roles</title><link rel=\"canonical\" href=\"{base}/axe-bad\">"),
        ),
    );
    s.insert(
        "/hang.js".into(),
        Route::new(200, "text/javascript", "1").delay(20_000),
    );
    s
}

/// Profiles left behind, after giving a background clean-up up to 5 s.
fn profile_dirs() -> usize {
    let t = Instant::now();
    while count_profiles() > 0 && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(100));
    }
    count_profiles()
}

fn count_profiles() -> usize {
    let prefix = format!("shoutingtoad-chrome-{}-", std::process::id());
    std::fs::read_dir(std::env::temp_dir())
        .map(|d| {
            d.flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
                .count()
        })
        .unwrap_or(0)
}

#[test]
fn renders_js_site_compares_raw_and_rendered_and_cleans_up() {
    if !browser() {
        return;
    }
    let srv = Server::start(|base, _, _| site(base));
    let shots = std::env::temp_dir().join(format!("st-shots-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&shots);
    let cfg = shouting_toad::crawler::Config {
        render: true,
        render_tabs: 2,
        axe: true,
        screenshots: shots.display().to_string(),
        threads: 4,
        // Chrome has just started, and on a busy machine its first page can take over 5 seconds.
        timeout_secs: 15,
        check_external: false,
        ..config()
    };
    let seeds = [
        "/",
        "/phone-bad",
        "/phone-ok",
        "/phone-image",
        "/inner-scroll",
        "/rebuilds",
        "/load-lazy",
        "/load-background",
        "/axe-bad",
    ]
    .map(|p| srv.url(p));
    let a = Audited::new(crawl(&seeds, false, cfg.clone()), &srv.base);
    assert_eq!(render::live_browsers(), 0, "browser left running");
    assert_eq!(profile_dirs(), 0, "browser profile left behind");

    let home = a.page("/");
    let r = home.rendered.as_deref().expect("home was rendered");
    assert!(r.error.is_none(), "{:?}", r.error);
    assert!(
        r.word_count > home.word_count() + 250,
        "raw {} rendered {}",
        home.word_count(),
        r.word_count
    );
    assert!(
        r.new_links.contains(&srv.url("/js-only")),
        "{:?}",
        r.new_links
    );
    assert_eq!(r.canonical, srv.url("/other"));
    assert!(
        r.js_errors.iter().any(|e| e.contains("fixture boom")),
        "{:?}",
        r.js_errors
    );
    assert!(r.a11y_tested);
    assert!(r.contrast_fail_count >= 1, "{:?}", r.contrast);
    assert!(r
        .contrast
        .iter()
        .any(|c| c.fg == "#bbbbbb" && c.ratio < 2.0));
    assert!(
        r.click_no_keyboard.iter().any(|c| c.contains("clicky")),
        "{:?}",
        r.click_no_keyboard
    );
    assert!(
        r.focus_not_visible.iter().any(|f| f.contains("Good page")),
        "tested {} {:?}",
        r.focus_tested,
        r.focus_not_visible
    );

    for id in [
        "render.content_js_only",
        "render.links_js_only",
        "render.canonical_changed",
        "render.js_errors",
        "a11y.low_contrast",
        "a11y.click_not_keyboard",
        "a11y.focus_not_visible",
    ] {
        a.hit(id, "/");
    }
    a.hit("render.timeout", "/slow");
    let phone = |path: &str| a.page(path).rendered.as_ref().unwrap().phone.clone();
    let bad = phone("/phone-bad").expect("phone layout measured");
    assert!((300..=340).contains(&bad.overflow_px), "{bad:?}");
    assert!(
        bad.overflow.len() == 1 && bad.overflow[0].contains("wide"),
        "{bad:?}"
    );
    assert_eq!(bad.small_targets, 2, "{bad:?}");
    assert!(bad.small_text_pct > 80, "{bad:?}");
    let image = phone("/phone-image").expect("phone layout measured");
    assert!(
        image.overflow_px > 500 && image.overflow[0].contains("photo"),
        "{image:?}"
    );
    let ok = phone("/phone-ok").expect("phone layout measured");
    assert_eq!(
        (ok.overflow_px, ok.small_targets, ok.small_text_pct),
        (0, 0, 0),
        "{ok:?}"
    );
    for id in PHONE {
        a.hit(id, "/phone-bad");
    }
    let axe = |path: &str| a.page(path).rendered.as_ref().unwrap().axe.clone();
    let failed = axe("/axe-bad").expect("axe-core ran");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0].id, "aria-required-attr");
    assert_eq!(failed[0].criteria, ["4.1.2"]);
    assert_eq!(failed[0].samples, ["#state"]);
    a.hit("a11y.axe", "/axe-bad");
    assert_eq!(axe("/phone-ok").map(|v| v.len()), Some(0));
    a.no_hit("a11y.axe", "/phone-ok");
    let load = |path: &str| {
        a.page(path)
            .rendered
            .as_ref()
            .unwrap()
            .load
            .clone()
            .unwrap()
    };
    let lazy = load("/load-lazy");
    assert!(
        lazy.cls > 0.1 && lazy.lcp.contains("hero") && lazy.lcp_ms > 0,
        "{lazy:?}"
    );
    assert!(
        lazy.shifts
            .iter()
            .any(|s| s.contains("<h1> Lazy") && s.contains("px down")),
        "{lazy:?}"
    );
    a.hit("performance.layout_shift", "/load-lazy");
    a.hit("performance.lcp_lazy", "/load-lazy");
    a.no_hit("performance.lcp_background", "/load-lazy");
    let background = load("/load-background");
    assert!(
        background.lcp_url.ends_with("/hero.svg") && background.cls < 0.01,
        "{background:?}"
    );
    a.hit("performance.lcp_background", "/load-background");
    for id in LOAD {
        a.no_hit(id, "/phone-ok");
    }
    let details =
        shouting_toad::report::render_details_csv_to(Vec::new(), &a.crawl, &a.audit).unwrap();
    let details = String::from_utf8(details).unwrap();
    for part in [
        "mobile.scrolls_sideways,",
        "photo",
        "a11y.low_contrast,",
        "fixture boom",
        "performance.layout_shift,",
        "px down)",
    ] {
        assert!(details.contains(part), "{part} not in {details}");
    }
    // the page only reachable through a JavaScript link was crawled, and counts as linked
    a.find("/js-only").expect("/js-only crawled");
    a.no_hit("links.no_inlinks", "/js-only");
    let good = a.checks_on("/good");
    assert!(
        !good
            .iter()
            .any(|c| c.starts_with("render.") || RENDER_A11Y.contains(c) || PHONE.contains(c)),
        "{good:?}"
    );
    assert!(a.page("/good").rendered.as_ref().unwrap().focus_tested >= 1);
    a.finish();

    // every page has a desktop and a phone picture, as tall as the page (up to 12,000 px)
    let index = std::fs::read_to_string(shots.join("index.csv")).unwrap();
    for row in index.lines() {
        assert!(
            !row.ends_with(',') && !row.contains(",,"),
            "no picture: {row}"
        );
    }
    // the second page scrolls inside a box, not as a whole
    for (page, heights) in [
        ("/phone-image", 9000..=12_000),
        ("/inner-scroll", 5000..=5100),
        ("/rebuilds", 5000..=5200),
    ] {
        let row = index.lines().find(|l| l.contains(page)).unwrap();
        for (file, width) in row.split(',').skip(2).zip([1366, 390]) {
            let jpg = std::fs::read(shots.join(file)).unwrap();
            let (w, h) = jpeg_size(&jpg);
            assert_eq!(w, width, "{row}");
            assert!(heights.contains(&h), "{row}: {h} px tall");
        }
    }
    let _ = std::fs::remove_dir_all(&shots);

    // reports carry the comparison
    let report = shouting_toad::report::html_report(&a.crawl, &a.audit, "", "");
    assert!(report.contains("raw HTML vs rendered"));
    let wcag = shouting_toad::wcag::html(&a.crawl, &a.audit);
    assert!(wcag.contains("aria-required-attr"));
    assert!(wcag.contains("1.4.3") && wcag.contains("JavaScript rendering was on"));

    // Stop while rendering: prompt, and the browser is gone.
    let slow = Server::start(|base, _, _| {
        let mut s = site(base);
        for i in 0..40 {
            s.insert(
                format!("/p/{i}"),
                html(format!("<html><body><a href=\"/p/{}\">next</a><script async src=\"/hang.js\"></script></body></html>", i + 1)),
            );
        }
        s.insert(
            "/".into(),
            html(
                (0..40)
                    .map(|i| format!("<a href=\"/p/{i}\">p</a>"))
                    .collect::<String>(),
            ),
        );
        s
    });
    let early = cfg.clone();
    let h = crawler::start(vec![slow.url("/")], false, cfg).unwrap();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(4) {
        let _ = h.rx.recv_timeout(Duration::from_millis(100));
    }
    let stop_at = Instant::now();
    h.stop.store(true, Ordering::Relaxed);
    loop {
        match h.rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Event::Finished) => break,
            Ok(_) => {}
            Err(e) => panic!("no Finished after stop: {e}"),
        }
    }
    let took = stop_at.elapsed();
    eprintln!("stop took {took:?}");
    assert!(took < Duration::from_secs(3), "stop took {took:?}");
    assert_eq!(
        render::live_browsers(),
        0,
        "browser left running after stop"
    );
    assert_eq!(profile_dirs(), 0, "browser profile left behind after stop");

    // Stop while the browser is still starting: Finished also means it is gone.
    let h = crawler::start(vec![slow.url("/")], false, early).unwrap();
    let t = Instant::now();
    while render::live_browsers() == 0 {
        assert!(t.elapsed() < Duration::from_secs(60), "no browser started");
        std::thread::sleep(Duration::from_millis(1));
    }
    h.stop.store(true, Ordering::Relaxed);
    loop {
        match h.rx.recv_timeout(Duration::from_secs(30)) {
            Ok(Event::Finished) => break,
            Ok(_) => {}
            Err(e) => panic!("no Finished after an early stop: {e}"),
        }
    }
    assert_eq!(
        render::live_browsers(),
        0,
        "browser left running after an early stop"
    );
}

/// Width and height from a JPEG's start-of-frame marker.
fn jpeg_size(b: &[u8]) -> (usize, usize) {
    assert_eq!(b[..2], [0xFF, 0xD8], "not a JPEG");
    let word = |i: usize| usize::from(b[i]) << 8 | usize::from(b[i + 1]);
    let mut i = 2;
    while !matches!(b[i + 1], 0xC0..=0xC2) {
        i += 2 + word(i + 2);
    }
    (word(i + 7), word(i + 5))
}

const PHONE: [&str; 3] = [
    "mobile.scrolls_sideways",
    "mobile.small_tap_targets",
    "mobile.small_text",
];

const LOAD: [&str; 3] = [
    "performance.layout_shift",
    "performance.lcp_lazy",
    "performance.lcp_background",
];

const RENDER_A11Y: [&str; 3] = [
    "a11y.low_contrast",
    "a11y.click_not_keyboard",
    "a11y.focus_not_visible",
];

#[test]
fn missing_browser_is_reported_and_crawl_continues() {
    let srv = Server::start(|base, _, _| site(base));
    let cfg = shouting_toad::crawler::Config {
        render: true,
        browser_path: "/no/such/browser".into(),
        check_external: false,
        ..config()
    };
    let h = crawler::start(vec![srv.url("/")], false, cfg).unwrap();
    let mut logs = Vec::new();
    let mut pages = 0;
    loop {
        match h.rx.recv_timeout(Duration::from_secs(30)).unwrap() {
            Event::Log(m) => logs.push(m),
            Event::Page(p) => {
                assert!(p.rendered.is_none());
                pages += 1;
            }
            Event::Finished => break,
            _ => {}
        }
    }
    assert!(pages >= 3, "crawl continued without rendering");
    assert!(
        logs.iter().any(|l| l.contains("Browser not found")),
        "{logs:?}"
    );
}
