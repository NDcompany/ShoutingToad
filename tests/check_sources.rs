//! `check-sources`: what it takes from a text, and what counts as being on the linked page.

mod support;

use shouting_toad::sources::{claims, Found, Source, What};
use support::*;

/// What is checked in a block with a link in it, as written.
fn taken(block: &str) -> Vec<String> {
    let html = format!(
        "<body>{}</body>",
        block.replace("[L]", r#"<a href="https://src.example/r">report</a>"#)
    );
    claims(&html, None)
        .iter()
        .map(|c| match &c.what {
            What::Quote(q) => format!("\"{q}\""),
            What::Number(f) => f.text.clone(),
        })
        .collect()
}

#[test]
fn takes_quotes_and_numbers_next_to_a_link() {
    let none: [&str; 0] = [];
    for (block, want) in [
        ("<p>About 39.9% of buyers left, says the [L].</p>", vec!["39.9%"]),
        // The sentence that states it, then one that only names the source.
        ("<p>It fell by 45%. Source: [L].</p>", vec!["45%"]),
        // A sentence has its own source, or none: 70% is nobody's claim here.
        ("<p>We saw 70%. It fell by 45% in the [L]. Then 80%.</p>", vec!["45%"]),
        ("<p>They wrote \u{201c}speed is a feature\u{201d} in the [L].</p>", vec!["\"speed is a feature\""]),
        ("<p>The \"big fix\" is in the [L].</p>", none.to_vec()),
        ("<p>$5 a month and 1.5 million users, says the [L].</p>", vec!["5", "1.5 million"]),
        // Years, dates, small counts, names and versions are not claims.
        ("<p>On 12 March 2024 and May 14, the 3 authors of GPT-4 and H264 v1.4.12 wrote the [L].</p>", none.to_vec()),
        ("<p>No link, 45%.</p>", none.to_vec()),
        ("<footer><p>45% [L]</p></footer>", none.to_vec()),
        ("<ul><li>12,500 shops <ul><li>99% [L]</li></ul></li></ul>", vec!["99%"]),
    ] {
        assert_eq!(taken(block), want, "{block}");
    }
}

#[test]
fn looks_them_up_as_a_reader_would() {
    let src = Source::new(
        "<body><script>var x = '77%';</script><p>In all, 39.9% of buyers, or 1,482,000 people, agreed.</p>
         <p>\u{201c}Speed isn\u{2019}t <b>every</b>thing \u{2014} it is the start.\u{201d}</p>
         <table><tr><td>40</td><td>50</td></tr></table><p>From 9 to 15% stayed; 90 won.</p><p>12 % paid \u{20ac}2.5m.</p></body>",
    );
    let look = |text: &str| {
        let html = format!(r#"<p>{text} <a href="https://src.example/r">report</a></p>"#);
        let c = claims(&html, None);
        assert_eq!(c.len(), 1, "{text}");
        src.look(&c[0].what)
    };
    for t in [
        "39.9%",
        "39.9 percent",
        "1,482,000",
        "12%",
        "2.5 million",
        "2,500,000",
        "50 people",
        "9%",
    ] {
        assert_eq!(look(t), Found::Yes, "{t}");
    }
    assert_eq!(look("40%"), Found::Rounded("39.9%".into()));
    assert_eq!(look("1.5 million"), Found::Rounded("1,482,000".into()));
    for t in [
        "77%",
        "100 people",
        "41%",
        "4050",
        "50%",
        "1.6 million",
        "39.8%",
    ] {
        assert_eq!(look(t), Found::No, "{t}");
    }
    assert_eq!(
        look("\"Speed isn't everything - it is the start\""),
        Found::Yes
    );
    assert_eq!(look("\"Speed isn't [\u{2026}] the start\""), Found::Yes);
    assert_eq!(look("\"Speed is everything, it is the start\""), Found::No);
}

#[test]
fn a_sentence_between_two_links_can_belong_to_either() {
    let links = |html: &str| -> Vec<Vec<String>> {
        claims(html, None).into_iter().map(|c| c.links).collect()
    };
    let (a, b) = ("https://a.example/", "https://b.example/");
    let first = format!(r#"Changes <a href="{a}">show soon</a>. "#);
    let then = format!(r#"If you move, <a href="{b}">verify again</a>."#);
    assert_eq!(
        links(&format!("<p>{first}It can take 30 days. {then}</p>")),
        [[b, a]]
    );
    // Two sentences on, the first link is too far away to be the source.
    assert_eq!(
        links(&format!("<p>{first}Wait. It can take 30 days. {then}</p>")),
        [[b]]
    );
}

#[test]
fn deeply_nested_pages_do_not_overflow_the_stack() {
    let deep = |s: &str| format!("<body>{}{s}", "<div>".repeat(100_000));
    let c = claims(
        &deep(r#"<p>45% <a href="https://src.example/">x</a></p>"#),
        None,
    );
    assert_eq!(c.len(), 1);
    assert_eq!(
        Source::new(&deep("<p>45%</p>")).look(&c[0].what),
        Found::Yes
    );
}

#[test]
fn checks_a_page_against_the_pages_it_links_to() {
    let srv = Server::start(|b, alt, _| {
        let text = format!(
            r#"<p>Of all buyers, 39.9% left, says <a href="{alt}/moved#part">one report</a>.</p>
               <p>Others say 61% <a href="{alt}/report">here</a>.</p>
               <p>And 52% <a href="{alt}/gone">there</a>. And 53% <a href="{alt}/private/x">there</a>. And 54% <a href="{alt}/file.pdf">there</a>. And 55% <a href="{alt}/app">there</a>.</p>
               <p>Then 56% <a href="{alt}/away">there</a>.</p>
               <p>On our own site it is 99% <a href="/two">here</a>.</p>"#
        );
        let words = prose("buyers", 120);
        [
            ("/", Doc::good(b, "/", "Toads").body(text).route()),
            ("/moved", redirect(301, "/report")),
            ("/away", redirect(302, &format!("{b}/other"))),
            (
                "/other",
                html(format!("<body><p>It was 56%.</p><p>{words}</p></body>")),
            ),
            (
                "/report",
                html(format!(
                    "<body><p>Exactly 39.9% left.</p><p>{words}</p></body>"
                )),
            ),
            ("/gone", error(404)),
            (
                "/robots.txt",
                file("text/plain", "User-agent: *\nDisallow: /private/"),
            ),
            ("/private/x", html("<body>53%</body>")),
            ("/file.pdf", file("application/pdf", "%PDF-1.4")),
            ("/app", html("<body><div id=root></div></body>")),
        ]
        .into_iter()
        .map(|(p, r)| (p.to_string(), r))
        .collect()
    });
    let out = std::env::temp_dir().join(format!("st-sources-{}.csv", std::process::id()));
    let args = [
        "check-sources",
        &srv.url("/"),
        "--out",
        out.to_str().unwrap(),
    ]
    .map(String::from);
    assert_eq!(shouting_toad::sources::cli(&args), Ok(0));
    let csv = std::fs::read_to_string(&out).unwrap();
    std::fs::remove_file(&out).unwrap();
    let row = |n: &str| {
        csv.lines()
            .find(|l| l.contains(&format!(",{n},")))
            .unwrap_or_else(|| panic!("no row for {n} in\n{csv}"))
            .to_string()
    };
    for (n, want) in [
        ("39.9%", ",Found,"),
        ("61%", ",Not found,"),
        ("56%", ",Found,"),
        ("52%", "Page not read: HTTP 404"),
        ("53%", "robots.txt does not allow it"),
        ("54%", "not a web page (application/pdf)"),
        ("55%", "almost no text without JavaScript"),
    ] {
        assert!(row(n).contains(want), "{n}: {}", row(n));
    }
    assert!(!csv.contains("99%"), "a link to the same site is no source");
    assert!(!srv.requested("/private/x"), "robots.txt says no");
}
