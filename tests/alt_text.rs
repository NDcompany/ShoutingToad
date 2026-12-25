//! `alt-text` end to end: which pictures it picks, what it sends, and what it writes.

mod support;

use shouting_toad::ai::{AiConfig, Provider};
use shouting_toad::alttext::{candidates, describe};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use support::*;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot a real picture";

/// Answers every request with `reply` as an OpenAI-compatible server would, and hands over
/// what it was sent: path, Authorization header and JSON body.
fn ai_server(reply: &'static str) -> (String, Receiver<(String, String, serde_json::Value)>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", l.local_addr().unwrap());
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let mut r = BufReader::new(c);
            let (mut first, mut auth, mut len) = (String::new(), String::new(), 0);
            r.read_line(&mut first).unwrap();
            loop {
                let mut h = String::new();
                r.read_line(&mut h).unwrap();
                let low = h.to_ascii_lowercase();
                if let Some(v) = low.strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                if low.starts_with("authorization:") {
                    auth = h.trim().to_string();
                }
                if h.trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            let _ = tx.send((first, auth, serde_json::from_slice(&body).unwrap()));
            let out = serde_json::json!({"choices": [{"message": {"content": reply}}]}).to_string();
            let _ = write!(
                r.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                out.len()
            );
        }
    });
    (base, rx)
}

fn site(b: &str) -> Site {
    let page = |path: &str, imgs: &str| {
        (
            path.to_string(),
            Doc::good(b, path, "Toads").body(imgs).route(),
        )
    };
    vec![
        page(
            "/",
            r#"<a href="/two">Two</a><img src="/toad.png"><img src="/toad.png"><img src="/fine.png" alt="A toad on a stone"><img src="/line.png" alt=""><img src="/IMG_1.png" alt="IMG_1.png"><img src="/gone.png"><img src="/logo.svg" alt="image">"#,
        ),
        page("/two", r#"<a href="/">Home</a><img src="/toad.png">"#),
        ("/toad.png".into(), file("image/png", PNG)),
        ("/fine.png".into(), file("image/png", PNG)),
        ("/line.png".into(), file("image/png", PNG)),
        ("/IMG_1.png".into(), file("image/png", PNG)),
        ("/logo.svg".into(), file("image/svg+xml", "<svg/>")),
    ]
    .into_iter()
    .collect()
}

#[test]
fn describes_only_pictures_that_need_it() {
    let srv = Server::start(|b, _, _| site(b));
    let c = crawl(&[srv.url("/")], false, config());
    let mut all = candidates(&c);
    let picked: Vec<(String, usize, &str)> = all
        .iter()
        .map(|s| (s.image.replace(&srv.url(""), "/"), s.pages, s.reason))
        .collect();
    let name = |p: &str| srv.url(p).replace(&srv.url(""), "/");
    assert_eq!(
        picked,
        [
            (name("/toad.png"), 2, "No alt attribute"),
            (name("/IMG_1.png"), 1, "File name as alt text"),
            (name("/logo.svg"), 1, "Generic alt text"),
        ],
        "a good text, a decorative picture and a broken one are left alone"
    );

    let (base_url, sent) = ai_server("Sure! {\"alt\": \"A brown  toad\\non a stone\"}");
    let cfg = AiConfig {
        provider: Provider::OpenAiCompatible,
        model: "eyes".into(),
        base_url,
        api_key: "local-key".into(),
    };
    describe(&cfg, &mut all[0]);
    assert_eq!(
        (all[0].alt.as_str(), &all[0].error),
        ("A brown toad on a stone", &None)
    );
    let (path, auth, body) = sent.recv().unwrap();
    assert!(path.starts_with("POST /v1/chat/completions"), "{path}");
    assert_eq!(auth.to_lowercase(), "authorization: bearer local-key");
    let part = &body["messages"][1]["content"];
    let url = part[0]["image_url"]["url"].as_str().unwrap();
    assert!(
        url.starts_with("data:image/png;base64,iVBORw0KGgp"),
        "{url}"
    );
    assert!(part[1]["text"].as_str().unwrap().contains("Page title: "));

    // An SVG is refused before anything is sent.
    describe(&cfg, &mut all[2]);
    assert!(all[2].error.as_deref().unwrap().contains("only JPEG"));
    assert!(sent.try_recv().is_err());

    let csv = shouting_toad::report::alt_text_csv(&all);
    assert!(csv.contains("A brown toad on a stone"), "{csv}");
}

#[test]
fn a_useless_answer_is_an_error_and_an_empty_one_means_decorative() {
    let srv = Server::start(|b, _, _| site(b));
    let c = crawl(&[srv.url("/")], false, config());
    for (reply, error, note) in [
        ("I cannot see it", true, "did not return JSON"),
        ("{\"alt\": \"\"}", false, "Looks decorative"),
    ] {
        let mut s = candidates(&c).remove(0);
        let cfg = AiConfig {
            provider: Provider::OpenAiCompatible,
            model: "eyes".into(),
            base_url: ai_server(reply).0,
            api_key: String::new(),
        };
        describe(&cfg, &mut s);
        assert_eq!(s.error.is_some(), error, "{s:?}");
        assert!(shouting_toad::report::alt_text_csv(&[s]).contains(note));
    }
}
