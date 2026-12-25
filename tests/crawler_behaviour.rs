//! Crawler configuration end to end: robots.txt obedience, list mode, limits,
//! include/exclude, custom search and extraction, nofollow and host handling.

mod support;

use shouting_toad::crawler::Config;
use shouting_toad::model::{Crawl, Page, Source};
use support::*;

/// A good page whose body links to `links`.
fn linking(b: &str, path: &str, links: &[&str]) -> Doc {
    let anchors: String = links
        .iter()
        .map(|l| format!(r#"<a href="{l}">Go to {l}</a> "#))
        .collect();
    Doc::good(b, path, &format!("Page {path}"))
        .drop("<nav")
        .body(format!("<nav>{anchors}</nav>"))
}

fn site(b: &str, pages: &[(&str, Doc)], extra: Vec<(&str, Route)>) -> Site {
    let mut s: Site = pages
        .iter()
        .map(|(p, d)| (p.to_string(), d.route()))
        .collect();
    s.extend(extra.into_iter().map(|(p, r)| (p.to_string(), r)));
    let _ = b;
    s
}

fn get<'a>(c: &'a Crawl, srv: &Server, path: &str) -> Option<&'a Page> {
    let u = srv.url(path);
    c.pages.iter().find(|p| p.url == u)
}

#[test]
fn robots_txt_is_obeyed_unless_ignored() {
    let build = |b: &str| {
        site(b, &[
            ("/", linking(b, "/", &["/secret/page", "/toad-only/page", "/all/page"])),
            ("/secret/page", linking(b, "/secret/page", &["/"])),
            ("/toad-only/page", linking(b, "/toad-only/page", &["/"])),
            ("/all/page", linking(b, "/all/page", &["/"])),
        ], vec![("/robots.txt", Route::new(200, "text/plain",
            "User-agent: *\nDisallow: /all/\n\nUser-agent: ShoutingToad\nDisallow: /secret/\nDisallow: /toad-only/\n"))])
    };
    let srv = Server::start(|b, _, _| build(b));
    let c = crawl(&[srv.url("/")], false, config());
    for path in ["/secret/page", "/toad-only/page"] {
        let p = get(&c, &srv, path).expect("blocked URLs are still reported");
        assert!(
            p.blocked_by_robots && p.status == 0,
            "{path} should be blocked: {p:?}"
        );
        assert!(!srv.requested(path), "{path} must not be fetched");
    }
    // The ShoutingToad group replaces the * group, so /all/ is allowed for this crawler.
    assert!(
        srv.requested("/all/page") && get(&c, &srv, "/all/page").is_some_and(|p| p.status == 200)
    );

    let srv = Server::start(|b, _, _| build(b));
    let c = crawl(
        &[srv.url("/")],
        false,
        Config {
            respect_robots: false,
            ..config()
        },
    );
    for path in ["/secret/page", "/toad-only/page"] {
        assert!(
            srv.requested(path),
            "{path} must be fetched when robots.txt is ignored"
        );
        assert!(get(&c, &srv, path).is_some_and(|p| p.status == 200 && !p.blocked_by_robots));
    }
}

#[test]
fn list_mode_audits_only_the_listed_urls() {
    let srv = Server::start(|b, _, _| {
        site(
            b,
            &[
                ("/", linking(b, "/", &["/a"])),
                (
                    "/a",
                    linking(b, "/a", &["/b", "/c"]).head(r#"<link rel="next" href="/d">"#),
                ),
                ("/b", linking(b, "/b", &["/c"]).canonical(&format!("{b}/e"))),
                ("/c", linking(b, "/c", &[])),
            ],
            vec![(
                "/sitemap.xml",
                Route::new(
                    200,
                    "application/xml",
                    format!(
                        r#"<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9"><url><loc>{b}/c</loc></url></urlset>"#
                    ),
                ),
            )],
        )
    });
    let c = crawl(&[srv.url("/a"), srv.url("/b")], true, config());
    let mut pages: Vec<&str> = c
        .pages
        .iter()
        .filter(|p| p.source != Some(Source::Robots))
        .map(|p| p.url.as_str())
        .collect();
    pages.sort();
    assert_eq!(
        pages,
        vec![srv.url("/a"), srv.url("/b")],
        "list mode crawls exactly the listed URLs"
    );
    assert!(c
        .pages
        .iter()
        .filter(|p| p.source != Some(Source::Robots))
        .all(|p| p.source == Some(Source::Seed) && p.status == 200));
    for path in ["/", "/c", "/d", "/e", "/sitemap.xml"] {
        assert!(!srv.requested(path), "list mode must not fetch {path}");
    }
    assert!(!c.site.sitemaps_checked);
}

#[test]
fn max_urls_and_max_depth_limit_the_crawl() {
    let fan: Vec<String> = (1..=20).map(|i| format!("/p{i}")).collect();
    let srv = Server::start(|b, _, _| {
        let refs: Vec<&str> = fan.iter().map(|s| s.as_str()).collect();
        let mut pages = vec![("/", linking(b, "/", &refs))];
        pages.extend(fan.iter().map(|p| (p.as_str(), linking(b, p, &["/"]))));
        site(b, &pages, vec![])
    });
    let c = crawl(
        &[srv.url("/")],
        false,
        Config {
            max_urls: 6,
            ..config()
        },
    );
    // robots.txt and sitemap files don't count against the URL budget.
    let crawled = c
        .pages
        .iter()
        .filter(|p| !matches!(p.source, Some(Source::Robots) | Some(Source::Sitemap)))
        .count();
    assert!(
        (3..=6).contains(&crawled),
        "max_urls=6 crawled {crawled} URLs"
    );
    let fetched = fan.iter().filter(|p| srv.requested(p)).count();
    assert!(
        fetched <= 5,
        "max_urls=6 fetched {fetched} of the linked pages"
    );

    let srv = Server::start(|b, _, _| {
        site(
            b,
            &[
                ("/", linking(b, "/", &["/d1"])),
                ("/d1", linking(b, "/d1", &["/d2"])),
                // rel=next is followed like a link, so it must respect the depth limit too.
                (
                    "/d2",
                    linking(b, "/d2", &["/d3"]).head(r#"<link rel="next" href="/d3-next">"#),
                ),
                ("/d3", linking(b, "/d3", &["/d4"])),
                ("/d3-next", linking(b, "/d3-next", &[])),
            ],
            vec![],
        )
    });
    let c = crawl(
        &[srv.url("/")],
        false,
        Config {
            max_depth: 2,
            ..config()
        },
    );
    assert!(get(&c, &srv, "/d2").is_some_and(|p| p.depth == 2 && p.status == 200));
    for path in ["/d3", "/d3-next", "/d4"] {
        assert!(!srv.requested(path), "max_depth=2 must not fetch {path}");
    }
}

#[test]
fn include_and_exclude_patterns_filter_internal_urls() {
    let build = |b: &str| {
        site(
            b,
            &[
                ("/", linking(b, "/", &["/keep", "/skip-me", "/other"])),
                (
                    "/keep",
                    linking(b, "/keep", &["/keep/child"])
                        .head(r#"<link rel="next" href="/skip-next">"#)
                        .head(hreflang_tag(b, "/skip-alt")),
                ),
                ("/keep/child", linking(b, "/keep/child", &[])),
                ("/skip-me", linking(b, "/skip-me", &[])),
                ("/skip-next", linking(b, "/skip-next", &[])),
                ("/skip-alt", linking(b, "/skip-alt", &[])),
                ("/other", linking(b, "/other", &[])),
                ("/skip-sitemap", linking(b, "/skip-sitemap", &[])),
                ("/keep-sitemap", linking(b, "/keep-sitemap", &[])),
            ],
            vec![(
                "/sitemap.xml",
                Route::new(
                    200,
                    "application/xml",
                    format!(
                        r#"<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9"><url><loc>{b}/skip-sitemap</loc></url><url><loc>{b}/keep-sitemap</loc></url></urlset>"#
                    ),
                ),
            )],
        )
    };
    let srv = Server::start(|b, _, _| build(b));
    crawl(
        &[srv.url("/")],
        false,
        Config {
            exclude: "/skip".into(),
            ..config()
        },
    );
    for path in ["/skip-me", "/skip-next", "/skip-alt", "/skip-sitemap"] {
        assert!(
            !srv.requested(path),
            "exclude must stop {path} being fetched"
        );
    }
    assert!(srv.requested("/keep") && srv.requested("/other") && srv.requested("/keep-sitemap"));

    let srv = Server::start(|b, _, _| build(b));
    crawl(
        &[srv.url("/")],
        false,
        Config {
            include: "/keep".into(),
            ..config()
        },
    );
    assert!(srv.requested("/"), "the start URL is always crawled");
    assert!(
        srv.requested("/keep") && srv.requested("/keep/child") && srv.requested("/keep-sitemap")
    );
    for path in [
        "/other",
        "/skip-me",
        "/skip-next",
        "/skip-alt",
        "/skip-sitemap",
    ] {
        assert!(!srv.requested(path), "include=/keep must not fetch {path}");
    }
}

fn hreflang_tag(b: &str, path: &str) -> String {
    format!(r#"<link rel="alternate" hreflang="de" href="{b}{path}">"#)
}

#[test]
fn custom_search_and_extraction() {
    let srv = Server::start(|b, _, _| site(b, &[("/", Doc::good(b, "/", "Custom page"))], vec![]));
    let cfg = Config {
        custom_search: "Toad Shop".into(),
        custom_extract: "<h1>(.*?)</h1>".into(),
        ..config()
    };
    let c = crawl(&[srv.url("/")], false, cfg);
    let p = get(&c, &srv, "/").unwrap();
    assert!(
        p.custom_search_hits >= 3,
        "custom search hits: {}",
        p.custom_search_hits
    );
    assert_eq!(p.custom_extract, vec!["Custom page explained".to_string()]);
    assert!(
        shouting_toad::crawler::start(
            vec![srv.url("/")],
            false,
            Config {
                custom_search: "(".into(),
                ..config()
            }
        )
        .is_err(),
        "invalid regex is rejected"
    );
}

#[test]
fn nofollow_external_and_resource_options() {
    let build = |b: &str, e: &str| {
        site(
            b,
            &[
                (
                    "/",
                    Doc::good(b, "/", "Options page")
                        .body(r#"<a href="/nf" rel="nofollow">Nofollowed page</a>"#)
                        .body(format!(r#"<a href="{e}/ext-only">External page</a>"#))
                        .body(r#"<img src="/pic.png" alt="A picture" width="1" height="1">"#),
                ),
                ("/nf", Doc::good(b, "/nf", "Nofollowed")),
                ("/ext-only", Doc::good(b, "/ext-only", "External only")),
            ],
            vec![("/pic.png", file("image/png", vec![0u8; 10]))],
        )
    };
    let srv = Server::start(|b, e, _| build(b, e));
    let c = crawl(&[srv.url("/")], false, config());
    assert!(
        !srv.requested("/nf"),
        "nofollow links are not followed by default"
    );
    assert!(srv.requested("/ext-only") && srv.requested("/pic.png"));
    let ext = c
        .pages
        .iter()
        .find(|p| p.url == format!("{}/ext-only", srv.ext))
        .expect("external link is checked");
    assert!(
        !ext.is_internal && ext.html.is_none() && ext.status == 200,
        "external URLs are status-checked only"
    );

    let srv = Server::start(|b, e, _| build(b, e));
    crawl(
        &[srv.url("/")],
        false,
        Config {
            follow_nofollow: true,
            check_external: false,
            check_resources: false,
            ..config()
        },
    );
    assert!(
        srv.requested("/nf"),
        "follow_nofollow follows nofollow links"
    );
    assert!(
        !srv.requested("/ext-only"),
        "check_external=false skips external links"
    );
    assert!(
        !srv.requested("/pic.png"),
        "check_resources=false skips images"
    );
}

#[test]
fn hosts_are_compared_without_port() {
    let other = Server::start(|b, _, _| {
        site(
            b,
            &[("/elsewhere", Doc::good(b, "/elsewhere", "Other port page"))],
            vec![],
        )
    });
    let other_url = other.url("/elsewhere");
    let srv = Server::start(|b, e, _| {
        site(
            b,
            &[("/", linking(b, "/", &[&other_url, &format!("{e}/x")]))],
            vec![("/x", html("<p>x</p>"))],
        )
    });
    let c = crawl(&[srv.url("/")], false, config());
    let same_host = c
        .pages
        .iter()
        .find(|p| p.url == other_url)
        .expect("other-port URL crawled");
    assert!(
        same_host.is_internal && same_host.html.is_some(),
        "same host on another port is internal"
    );
    let localhost = c
        .pages
        .iter()
        .find(|p| p.url == format!("{}/x", srv.ext))
        .expect("localhost URL checked");
    assert!(!localhost.is_internal, "a different host name is external");
}

fn two_host_delay_crawl(delay_ms: u64) -> (Crawl, std::time::Duration) {
    let make = || {
        Server::start(|_, _, _| {
            let mut s = Site::new();
            for p in ["/a", "/b", "/c", "/d"] {
                s.insert(p.into(), html(format!("<p>{p}</p>")));
            }
            s.insert("/robots.txt".into(), Route::new(404, "text/plain", ""));
            s
        })
    };
    let s1 = make();
    let s2 = make();
    let seeds: Vec<String> = ["/a", "/b", "/c", "/d"]
        .into_iter()
        .flat_map(|p| [s1.url(p), s2.url(p)])
        .collect();
    let cfg = Config {
        threads: 4,
        delay_ms,
        check_external: false,
        check_resources: false,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let t0 = std::time::Instant::now();
    let c = crawl(&seeds, true, cfg);
    (c, t0.elapsed())
}

#[test]
fn delay_is_per_host() {
    let (c, elapsed) = two_host_delay_crawl(500);
    let crawled: Vec<&Page> = c
        .pages
        .iter()
        .filter(|p| p.source != Some(Source::Robots))
        .collect();
    assert_eq!(crawled.len(), 8, "all 8 listed pages should be crawled");
    assert!(
        crawled.iter().all(|p| p.status == 200),
        "all 8 pages should have status 200"
    );
    assert!(
        elapsed >= std::time::Duration::from_millis(1800)
            && elapsed <= std::time::Duration::from_millis(4500),
        "per-host 500ms delay over 2 hosts (5 requests each) should take 1.8s..4.5s (a global delay would take 5s), took {elapsed:?}"
    );
}

#[test]
fn delay_zero_is_unchanged() {
    let (c, elapsed) = two_host_delay_crawl(0);
    let crawled: Vec<&Page> = c
        .pages
        .iter()
        .filter(|p| p.source != Some(Source::Robots))
        .collect();
    assert_eq!(crawled.len(), 8, "all 8 listed pages should be crawled");
    assert!(
        crawled.iter().all(|p| p.status == 200),
        "all 8 pages should have status 200"
    );
    assert!(
        elapsed < std::time::Duration::from_millis(1500),
        "delay_ms: 0 should finish in under 1.5s, took {elapsed:?}"
    );
}

#[test]
fn retry_after_then_success() {
    use shouting_toad::net::ErrorClass;

    let srv = Server::start(|b, _, _| {
        let mut s = Site::new();
        let r429 = || Route::new(429, "text/html", "Too Many Requests").header("Retry-After", "2");
        s.insert(
            "/target".into(),
            sequence(vec![
                r429(),
                r429(),
                r429(),
                Doc::good(b, "/target", "Recovered").route(),
            ]),
        );
        s
    });
    let cfg = Config {
        delay_ms: 0,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let t0 = std::time::Instant::now();
    let c = crawl(&[srv.url("/target")], true, cfg);
    let elapsed = t0.elapsed();
    let p = get(&c, &srv, "/target").expect("page should be present");
    assert_eq!(p.status, 200);
    assert_eq!(p.retries, 3);
    assert_eq!(p.first_error_class, Some(ErrorClass::RateLimited));
    assert_eq!(p.error_class, None);
    assert!(
        elapsed >= std::time::Duration::from_secs(6),
        "expected >= 6s for three 2s Retry-After waits, took {elapsed:?}"
    );
    assert_eq!(srv.requests_to("/target"), 4);
}

#[test]
fn still_rate_limited_is_not_broken() {
    use shouting_toad::net::ErrorClass;

    let srv = Server::start(|b, _, _| {
        let mut s = site(
            b,
            &[("/", linking(b, "/", &["/limited"]))],
            vec![(
                "/limited",
                Route::new(429, "text/html", "Too Many Requests").header("Retry-After", "1"),
            )],
        );
        s.insert("/robots.txt".into(), Route::new(404, "text/plain", ""));
        s
    });
    let cfg = Config {
        delay_ms: 0,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let c = crawl(&[srv.url("/")], false, cfg);
    let limited_url = srv.url("/limited");
    let limited_pages: Vec<&Page> = c.pages.iter().filter(|p| p.url == limited_url).collect();
    assert_eq!(limited_pages.len(), 1, "no duplicate pages for /limited");
    let lp = limited_pages[0];
    assert_eq!(lp.status, 429);
    assert_eq!(lp.error_class, Some(ErrorClass::RateLimited));

    let audit = shouting_toad::audit::run(&c);
    let rl_idx = shouting_toad::checks::find("response.rate_limited_not_checked").unwrap();
    let rl_hits = &audit.hits[rl_idx];
    assert!(
        rl_hits.iter().any(|&i| c.pages[i].url == limited_url),
        "response.rate_limited_not_checked should hit /limited"
    );
    let broken_idx = shouting_toad::checks::find("links.internal_broken").unwrap();
    let home_url = srv.url("/");
    assert!(
        !audit.hits[broken_idx]
            .iter()
            .any(|&i| c.pages[i].url == home_url),
        "links.internal_broken must not hit / linking to 429 /limited"
    );
}

#[test]
fn retry_after_is_capped() {
    let srv = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/capped".into(),
            Route::new(429, "text/html", "Too Many Requests").header("Retry-After", "9999"),
        );
        s
    });
    let cfg = Config {
        max_retry_after_secs: 1,
        retry_pass: false,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let t0 = std::time::Instant::now();
    let c = crawl(&[srv.url("/capped")], true, cfg);
    let elapsed = t0.elapsed();
    let p = get(&c, &srv, "/capped").expect("page should be present");
    assert_eq!(p.status, 429);
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "capped Retry-After should finish under 10s, took {elapsed:?}"
    );
}

#[test]
fn local_failure_is_retried_once() {
    use shouting_toad::net::{classify, ErrorClass};

    let target = "http://127.0.0.1:0/";
    let probe = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .unwrap()
        .get(target)
        .send();
    let class = probe.err().map(|e| classify(&e));
    if class != Some(ErrorClass::LocalIo) {
        eprintln!("note: {target} classified as {class:?} on this OS, skipping");
        return;
    }

    let cfg = Config {
        delay_ms: 0,
        crawl_sitemaps: false,
        ai_bots: false,
        respect_robots: false,
        ..config()
    };
    let t0 = std::time::Instant::now();
    let c = crawl(&[target.to_string()], true, cfg);
    let elapsed = t0.elapsed();
    let matches: Vec<&Page> = c.pages.iter().filter(|p| p.url == target).collect();
    assert_eq!(matches.len(), 1, "page should arrive once: {matches:?}");
    let p = matches[0];
    assert_eq!(p.retries, 1);
    assert_eq!(p.first_error_class, Some(ErrorClass::LocalIo));
    let error = p.error.as_deref().unwrap_or("");
    assert!(
        error.starts_with("Not checked, failed on our side: ")
            && error.ends_with("(address 127.0.0.1:0)"),
        "{error}"
    );
    assert!(
        elapsed >= std::time::Duration::from_secs(10),
        "retry pass should wait 10s for local errors, took {elapsed:?}"
    );
}

#[test]
fn cloudflare_challenge_is_a_bot_check() {
    use shouting_toad::net::ErrorClass;

    let srv = Server::start(|b, _, _| {
        let mut s = site(
            b,
            &[("/", linking(b, "/", &["/cf"]))],
            vec![(
                "/cf",
                Route::new(
                    403,
                    "text/html",
                    "<html><body><p>Just a moment...</p></body></html>",
                )
                .header("cf-mitigated", "challenge"),
            )],
        );
        s.insert("/robots.txt".into(), Route::new(404, "text/plain", ""));
        s
    });
    let cfg = Config {
        delay_ms: 0,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let c = crawl(&[srv.url("/cf")], true, cfg.clone());
    let p = get(&c, &srv, "/cf").expect("page should be present");
    assert_eq!(p.error_class, Some(ErrorClass::BotCheck));
    assert_eq!(p.status, 403);
    assert!(
        p.status_text.starts_with("Blocked by a bot check"),
        "unexpected status_text: {}",
        p.status_text
    );
    assert_eq!(srv.requests_to("/cf"), 1);
    let audit = shouting_toad::audit::run(&c);
    let bot_idx = shouting_toad::checks::find("response.bot_check").unwrap();
    let cf_url = srv.url("/cf");
    assert!(
        audit.hits[bot_idx]
            .iter()
            .any(|&i| c.pages[i].url == cf_url),
        "response.bot_check should hit /cf"
    );

    let crawl_c = crawl(&[srv.url("/")], false, cfg);
    let crawl_audit = shouting_toad::audit::run(&crawl_c);
    let broken_idx = shouting_toad::checks::find("links.internal_broken").unwrap();
    let home_url = srv.url("/");
    assert!(
        !crawl_audit.hits[broken_idx]
            .iter()
            .any(|&i| crawl_c.pages[i].url == home_url),
        "links.internal_broken must not hit / linking to bot-checked /cf"
    );
}

#[test]
fn shopify_verifying_is_a_bot_check() {
    use shouting_toad::net::ErrorClass;

    let srv = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/shop".into(),
            Route::new(
                403,
                "text/html",
                "<html><body><h1>Verifying your connection...</h1></body></html>",
            ),
        );
        s
    });
    let cfg = Config {
        delay_ms: 0,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let c = crawl(&[srv.url("/shop")], true, cfg);
    let p = get(&c, &srv, "/shop").expect("page should be present");
    assert_eq!(p.error_class, Some(ErrorClass::BotCheck));
}

#[test]
fn cf_challenge_on_429_is_not_retried() {
    use shouting_toad::net::ErrorClass;

    let srv = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/cf429".into(),
            Route::new(429, "text/html", "Too Many Requests")
                .header("cf-mitigated", "challenge")
                .header("Retry-After", "1"),
        );
        s
    });
    let cfg = Config {
        delay_ms: 0,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let c = crawl(&[srv.url("/cf429")], true, cfg);
    let p = get(&c, &srv, "/cf429").expect("page should be present");
    assert_eq!(p.error_class, Some(ErrorClass::BotCheck));
    assert_eq!(srv.requests_to("/cf429"), 1);
    assert_eq!(p.retries, 0);
}

#[test]
fn ordinary_403_is_not_a_bot_check() {
    use shouting_toad::net::ErrorClass;

    let srv = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/plain403".into(),
            Route::new(
                403,
                "text/html",
                "<html><body><h1>Forbidden</h1></body></html>",
            ),
        );
        s
    });
    let cfg = Config {
        delay_ms: 0,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let c = crawl(&[srv.url("/plain403")], true, cfg);
    let p = get(&c, &srv, "/plain403").expect("page should be present");
    assert_eq!(p.error_class, Some(ErrorClass::Http));
}

#[test]
fn captcha_on_a_404_is_still_broken() {
    use shouting_toad::net::ErrorClass;
    let srv = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/gone".into(),
            Route::new(
                404,
                "text/html",
                r#"<html><body><form><div class="g-recaptcha"></div></form></body></html>"#,
            ),
        );
        s
    });
    let cfg = Config {
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let c = crawl(&[srv.url("/gone")], true, cfg);
    let p = get(&c, &srv, "/gone").expect("page");
    assert_eq!(p.error_class, Some(ErrorClass::Http));
}

#[test]
fn refusals_sent_to_crawlers_are_not_broken_links() {
    use shouting_toad::net::ErrorClass;

    let srv = Server::start(|b, e, _| {
        let links: Vec<String> = ["/li", "/waf", "/ak", "/plain"]
            .iter()
            .map(|p| format!("{e}{p}"))
            .collect();
        let refs: Vec<&str> = links.iter().map(String::as_str).collect();
        site(
            b,
            &[("/", linking(b, "/", &refs))],
            vec![
                ("/li", Route::new(999, "text/html", "")),
                (
                    "/waf",
                    Route::new(202, "text/html", "").header("x-amzn-waf-action", "challenge"),
                ),
                (
                    "/ak",
                    Route::new(
                        403,
                        "text/html",
                        "<h1>Access Denied</h1> https://errors.edgesuite.net/18.2f",
                    ),
                ),
                ("/plain", Route::new(403, "text/html", "<h1>Forbidden</h1>")),
            ],
        )
    });
    let cfg = Config {
        delay_ms: 0,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let c = crawl(&[srv.url("/")], false, cfg);
    let class = |path: &str| {
        let u = format!("{}{path}", srv.ext);
        c.pages
            .iter()
            .find(|p| p.url == u)
            .unwrap_or_else(|| panic!("{path} checked"))
            .error_class
    };
    for p in ["/li", "/waf", "/ak"] {
        assert_eq!(class(p), Some(ErrorClass::BotCheck), "{p}");
    }
    assert_eq!(class("/plain"), Some(ErrorClass::Http));
    let audit = shouting_toad::audit::run(&c);
    let hits = |id: &str| audit.hits[shouting_toad::checks::find(id).unwrap()].len();
    assert_eq!(hits("response.bot_check"), 3);
    assert_eq!(hits("response.external_other_5xx"), 0, "999 is not a 5xx");
    assert_eq!(hits("response.external_403"), 1, "only the plain 403");
}

#[test]
fn external_host_that_never_answers_is_given_up() {
    let srv = Server::start(|b, e, _| {
        let links: Vec<String> = (0..12).map(|i| format!("{e}/slow{i}")).collect();
        let refs: Vec<&str> = links.iter().map(String::as_str).collect();
        let slow = (0..12)
            .map(|i| (format!("/slow{i}"), html("late").delay(3000)))
            .collect::<Vec<_>>();
        let mut s = site(b, &[("/", linking(b, "/", &refs))], vec![]);
        s.extend(slow);
        s
    });
    let cfg = Config {
        delay_ms: 0,
        threads: 1,
        timeout_secs: 1,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let c = crawl(&[srv.url("/")], false, cfg);
    let slow: Vec<_> = c.pages.iter().filter(|p| p.url.contains("/slow")).collect();
    assert_eq!(slow.len(), 12, "every link is still reported");
    let skipped = slow
        .iter()
        .filter(|p| p.status_text.contains("not tried"))
        .count();
    assert!((8..12).contains(&skipped), "{skipped} skipped");
    assert!(get(&c, &srv, "/").is_some_and(|p| p.status == 200));
}

#[test]
fn canonicalised_copies_and_meta_csp_raise_no_false_alarm() {
    let hreflang = |b: &str| hreflang_tag(b, "/other");
    let srv = Server::start(|b, _, _| {
        let page = |path: &str, canonical: &str| {
            linking(b, path, &["/copy", "/other", "/nocsp"])
                .drop("<link rel=\"canonical\"")
                .head(format!("<link rel=\"canonical\" href=\"{b}{canonical}\">"))
                .head(hreflang(b))
        };
        let csp = r#"<meta http-equiv="Content-Security-Policy" content="default-src 'self'">"#;
        let bare = |d: Doc| d.route().set("Content-Security-Policy", "");
        site(
            b,
            &[("/other", linking(b, "/other", &["/"]))],
            vec![
                ("/", bare(page("/", "/").head(csp))),
                ("/copy", page("/copy", "/").route()),
                ("/nocsp", bare(linking(b, "/nocsp", &["/"]))),
            ],
        )
    });
    let cfg = Config {
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let c = crawl(&[srv.url("/")], false, cfg);
    let audit = shouting_toad::audit::run(&c);
    let hits = |id: &str| -> Vec<String> {
        audit.hits[shouting_toad::checks::find(id).unwrap()]
            .iter()
            .map(|&i| c.pages[i].url.clone())
            .collect()
    };
    assert_eq!(
        hits("hreflang.missing_return"),
        [srv.url("/")],
        "/copy is canonicalised to /, so only / needs the link back"
    );
    assert_eq!(hits("hreflang.on_non_canonical"), [srv.url("/copy")]);
    assert_eq!(hits("security.missing_csp"), [srv.url("/nocsp")]);
}

fn csv_col_index(header: &str, name: &str) -> usize {
    header
        .split(',')
        .position(|h| h == name)
        .unwrap_or_else(|| panic!("missing column {name} in {header}"))
}

#[test]
fn list_mode_follows_redirects_off_site() {
    let srv_b = Server::start(|_, ext, _| {
        let mut s = Site::new();
        s.insert("/new".into(), redirect(302, &format!("{ext}/final")));
        s.insert("/final".into(), html("<html><body>Final</body></html>"));
        s
    });
    let b_new = format!("{}/new", srv_b.ext);
    let b_final = format!("{}/final", srv_b.ext);
    let srv_a = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert("/old".into(), redirect(301, &b_new));
        s
    });
    let cfg = Config {
        check_external: false,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let c = crawl(&[srv_a.url("/old")], true, cfg);
    assert!(c.pages.iter().any(|p| p.url == b_new));
    assert!(c.pages.iter().any(|p| p.url == b_final));

    let audit = shouting_toad::audit::run(&c);
    let mut buf = Vec::new();
    shouting_toad::report::internal_csv_to(&mut buf, &c, &audit).unwrap();
    let csv = String::from_utf8(buf).unwrap();
    let mut lines = csv.lines();
    let header = lines.next().unwrap();
    let addr_i = csv_col_index(header, "Address");
    let final_url_i = csv_col_index(header, "Final URL");
    let final_status_i = csv_col_index(header, "Final Status");

    let old_url = srv_a.url("/old");
    let row: Vec<&str> = lines
        .map(|l| l.split(',').collect::<Vec<_>>())
        .find(|cols| cols.get(addr_i) == Some(&old_url.as_str()))
        .expect("row for A/old");
    assert_eq!(row[final_url_i], b_final);
    assert_eq!(row[final_status_i], "200");
}

#[test]
fn redirect_to_dead_host_has_empty_final_status() {
    let closed_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let dead_url = format!("http://127.0.0.1:{closed_port}/x");
    let srv = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert("/old".into(), redirect(301, &dead_url));
        s
    });
    let cfg = Config {
        crawl_sitemaps: false,
        ai_bots: false,
        retry_pass: false,
        ..config()
    };
    let c = crawl(&[srv.url("/old")], true, cfg);
    let audit = shouting_toad::audit::run(&c);
    let old_url = srv.url("/old");

    let mut buf = Vec::new();
    shouting_toad::report::internal_csv_to(&mut buf, &c, &audit).unwrap();
    let internal = String::from_utf8(buf).unwrap();
    let mut lines = internal.lines();
    let header = lines.next().unwrap();
    let addr_i = csv_col_index(header, "Address");
    let final_url_i = csv_col_index(header, "Final URL");
    let final_status_i = csv_col_index(header, "Final Status");
    let row: Vec<&str> = lines
        .map(|l| l.split(',').collect::<Vec<_>>())
        .find(|cols| cols.get(addr_i) == Some(&old_url.as_str()))
        .expect("internal.csv row for /old");
    assert_eq!(row[final_url_i], dead_url);
    assert_eq!(row[final_status_i], "");

    let redirects = shouting_toad::report::redirects_csv(&c);
    let mut rlines = redirects.lines();
    let rheader = rlines.next().unwrap();
    let r_addr_i = csv_col_index(rheader, "Address");
    let r_final_status_i = csv_col_index(rheader, "Final Status");
    let rrow: Vec<&str> = rlines
        .map(|l| l.split(',').collect::<Vec<_>>())
        .find(|cols| cols.get(r_addr_i) == Some(&old_url.as_str()))
        .expect("redirects.csv row for /old");
    assert_eq!(rrow[r_final_status_i], "");
}

#[test]
fn redirect_hops_are_capped() {
    let srv = Server::start(|base, ext, _| {
        let mut s = Site::new();
        for i in 0..12 {
            let next_host = if i % 2 == 0 { ext } else { base };
            s.insert(
                format!("/r{i}"),
                redirect(301, &format!("{next_host}/r{}", i + 1)),
            );
        }
        s.insert("/r12".into(), html("<html><body>Done</body></html>"));
        s
    });
    let cfg = Config {
        check_external: false,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let c = crawl(&[srv.url("/r0")], true, cfg);
    assert!(srv.requested("/r10"), "10th hop should be fetched");
    assert!(!srv.requested("/r11"), "11th hop must not be queued");
    assert!(!srv.requested("/r12"), "12th hop must not be queued");
    assert!(c.pages.iter().any(|p| p.url == srv.url("/r10")));
    assert!(!c.pages.iter().any(|p| p.url.ends_with("/r11")));
}

#[test]
fn crawl_mode_skips_off_site_redirect_when_no_external() {
    let srv_b = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert("/new".into(), html("<html><body>External</body></html>"));
        s
    });
    let b_new = format!("{}/new", srv_b.ext);
    let srv_a = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert("/old".into(), redirect(301, &b_new));
        s
    });
    let cfg = Config {
        check_external: false,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let c = crawl(&[srv_a.url("/old")], false, cfg);
    assert!(
        !srv_b.requested("/new"),
        "crawl mode with check_external=false must not fetch off-site redirect"
    );
    assert!(!c.pages.iter().any(|p| p.url == b_new));
}

#[test]
fn meta_refresh_list_mode_csv_and_validate() {
    let srv = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/m".into(),
            html(r#"<html><head><meta http-equiv="refresh" content="0; url=/target"><title>M</title></head><body>M</body></html>"#),
        );
        s.insert(
            "/slow".into(),
            html(r#"<html><head><meta http-equiv="refresh" content="5; url=/target"><title>Slow</title></head><body>Slow</body></html>"#),
        );
        s.insert(
            "/target".into(),
            html("<html><head><title>Target</title></head><body>Target</body></html>"),
        );
        s.insert("/f".into(), redirect(301, "/target#section"));
        s
    });
    let cfg = Config {
        check_external: false,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };

    // 1. List mode over /m: /target is fetched, internal.csv has Meta Refresh URL & Delay.
    let c_m = crawl(&[srv.url("/m")], true, cfg.clone());
    assert!(
        srv.requested("/target"),
        "/target should be fetched via 0s meta refresh"
    );
    let audit_m = shouting_toad::audit::run(&c_m);
    let csv = shouting_toad::report::internal_csv(&c_m, &audit_m);
    let mut lines = csv.lines();
    let header = lines.next().unwrap();
    let mr_url_i = csv_col_index(header, "Meta Refresh URL");
    let mr_delay_i = csv_col_index(header, "Meta Refresh Delay");
    let row: Vec<&str> = lines
        .map(|l| l.split(',').collect::<Vec<_>>())
        .find(|cols| cols.first() == Some(&srv.url("/m").as_str()))
        .expect("internal.csv row for /m");
    assert_eq!(row[mr_url_i], srv.url("/target"));
    assert_eq!(row[mr_delay_i], "0");

    // 2. validate with /m -> /target: OK, hops == 1, meta_refresh_hops == 1.
    let val_m = shouting_toad::migrate::validate(&[(srv.url("/m"), srv.url("/target"))], &c_m);
    assert_eq!(val_m.len(), 1);
    assert!(val_m[0].problems.is_empty(), "{:?}", val_m[0].problems);
    assert_eq!(val_m[0].hops, 1);
    assert_eq!(val_m[0].meta_refresh_hops, 1);
    let vcsv = shouting_toad::migrate::validation_csv(&val_m);
    let mut vlines = vcsv.lines();
    let vheader = vlines.next().unwrap();
    let mrh_i = csv_col_index(vheader, "Meta Refresh Hops");
    let vrow: Vec<&str> = vlines.next().unwrap().split(',').collect();
    assert_eq!(vrow[mrh_i], "1");

    // 3. /slow with 5s meta refresh: not followed in list mode, validate reports "not redirected (200)".
    let srv_slow = Server::start(|_, _, _| {
        let mut s = Site::new();
        s.insert(
            "/slow".into(),
            html(r#"<html><head><meta http-equiv="refresh" content="5; url=/target"><title>Slow</title></head><body>Slow</body></html>"#),
        );
        s.insert(
            "/target".into(),
            html("<html><head><title>Target</title></head><body>Target</body></html>"),
        );
        s
    });
    let c_slow = crawl(&[srv_slow.url("/slow")], true, cfg.clone());
    assert!(
        !srv_slow.requested("/target"),
        "5s meta refresh must not be followed in list mode"
    );
    let val_slow = shouting_toad::migrate::validate(
        &[(srv_slow.url("/slow"), srv_slow.url("/target"))],
        &c_slow,
    );
    assert!(
        val_slow[0]
            .problems
            .iter()
            .any(|p| p == "not redirected (200)"),
        "{:?}",
        val_slow[0].problems
    );

    // 4. Fragments in validate: /f 301 -> /target#section.
    let c_f = crawl(&[srv.url("/f")], true, cfg);
    let val_f = shouting_toad::migrate::validate(
        &[
            (srv.url("/f"), srv.url("/target#section")),
            (srv.url("/f"), srv.url("/target#other")),
            (srv.url("/f"), srv.url("/target")),
        ],
        &c_f,
    );
    assert!(val_f[0].problems.is_empty(), "{:?}", val_f[0].problems);
    assert!(
        val_f[0].final_url.ends_with("#section"),
        "final_url was {}",
        val_f[0].final_url
    );
    assert!(
        val_f[1]
            .problems
            .iter()
            .any(|p| p == "redirects to a different URL than mapped"),
        "{:?}",
        val_f[1].problems
    );
    assert!(val_f[2].problems.is_empty(), "{:?}", val_f[2].problems);
}

#[test]
fn robots_csv_lists_every_host() {
    let srv_a = Server::start(|b, _, _| {
        site(
            b,
            &[("/page", Doc::good(b, "/page", "Page A"))],
            vec![(
                "/robots.txt",
                Route::new(
                    200,
                    "text/plain",
                    "User-agent: *\nDisallow: /private\nSitemap: http://a/sitemap.xml\n\nUser-agent: GPTBot\nDisallow: /\n",
                ),
            )],
        )
    });
    let srv_b = Server::start(|b, _, _| {
        site(
            b,
            &[("/page", Doc::good(b, "/page", "Page B"))],
            vec![("/robots.txt", Route::new(404, "text/plain", ""))],
        )
    });

    let c = crawl(
        &[srv_a.url("/page"), srv_b.url("/page")],
        true,
        Config {
            check_external: false,
            crawl_sitemaps: false,
            ai_bots: false,
            ..config()
        },
    );
    assert_eq!(c.site.robots_files.len(), 2, "{:?}", c.site.robots_files);

    let host_a = shouting_toad::hosts::host_key(&srv_a.base);
    let host_b = shouting_toad::hosts::host_key(&srv_b.base);
    let row_a = c
        .site
        .robots_files
        .iter()
        .find(|r| r.host == host_a)
        .expect("row for host A");
    assert_eq!(row_a.status, 200);
    assert_eq!(row_a.group, "*");
    assert_eq!(row_a.allow_rules, 0);
    assert_eq!(row_a.disallow_rules, 1);
    assert_eq!(row_a.sitemaps, vec!["http://a/sitemap.xml"]);
    assert!(
        row_a.ai_bots_blocked.iter().any(|b| b == "GPTBot"),
        "{:?}",
        row_a.ai_bots_blocked
    );

    let row_b = c
        .site
        .robots_files
        .iter()
        .find(|r| r.host == host_b)
        .expect("row for host B");
    assert_eq!(row_b.status, 404);

    let buf = shouting_toad::report::robots_csv_to(Vec::new(), &c).unwrap();
    let csv = String::from_utf8(buf).unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 3, "{csv}");
    assert_eq!(
        lines[0],
        "host,robots_url,status,error_class,bytes,redirected,group_matched,allow_rules,disallow_rules,crawl_delay,sitemaps,ai_bots_blocked"
    );
}

#[test]
fn robots_csv_records_dead_host_error_class() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let dead_url = format!("http://127.0.0.1:{port}/page");
    let c = crawl(
        &[dead_url],
        true,
        Config {
            check_external: false,
            crawl_sitemaps: false,
            ai_bots: false,
            retry_pass: false,
            ..config()
        },
    );
    assert_eq!(c.site.robots_files.len(), 1, "{:?}", c.site.robots_files);
    let row = &c.site.robots_files[0];
    assert_eq!(row.status, 0);
    assert_eq!(
        row.error_class,
        Some(shouting_toad::net::ErrorClass::ConnectRefused)
    );
}

fn parse_csv_row(line: &str) -> Vec<String> {
    let mut cols = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    quoted = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == '"' && cur.is_empty() {
            quoted = true;
        } else if c == ',' {
            cols.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    cols.push(cur);
    cols
}

#[test]
fn hosts_csv_groups_errors() {
    let srv_a = Server::start(|b, _, _| {
        site(
            b,
            &[("/a", Doc::good(b, "/a", "Page A"))],
            vec![("/b", error(404))],
        )
    });
    let srv_b = Server::start(|b, _, _| site(b, &[("/c", Doc::good(b, "/c", "Page C"))], vec![]));
    let dead_port = closed_port();
    let dead_x = format!("http://127.0.0.1:{dead_port}/x");
    let dead_y = format!("http://127.0.0.1:{dead_port}/y");

    let c = crawl(
        &[
            srv_a.url("/a"),
            srv_a.url("/b"),
            srv_b.url("/c"),
            dead_x.clone(),
            dead_y,
        ],
        true,
        Config {
            threads: 1,
            check_external: false,
            crawl_sitemaps: false,
            ai_bots: false,
            retry_pass: false,
            ..config()
        },
    );

    let buf = shouting_toad::report::hosts_csv_to(Vec::new(), &c).unwrap();
    let csv = String::from_utf8(buf).unwrap();
    let mut lines = csv.lines();
    let header = lines.next().unwrap();
    let host_i = csv_col_index(header, "host");
    let tried_i = csv_col_index(header, "pages_tried");
    let ok_i = csv_col_index(header, "pages_ok");
    let top_i = csv_col_index(header, "top_error_class");
    let first_url_i = csv_col_index(header, "first_error_url");

    let rows: Vec<Vec<String>> = lines.map(parse_csv_row).collect();
    let dead_host = format!("127.0.0.1:{dead_port}");
    let dead_row = rows
        .iter()
        .find(|r| r[host_i] == dead_host)
        .expect("dead host row");
    assert_eq!(dead_row[tried_i], "2");
    assert_eq!(dead_row[ok_i], "0");
    assert_eq!(dead_row[top_i], "connect_refused");
    assert!(
        dead_row[first_url_i].ends_with("/x"),
        "expected /x, got {}",
        dead_row[first_url_i]
    );

    let host_a = shouting_toad::hosts::host_key(&srv_a.base);
    let row_a = rows
        .iter()
        .find(|r| r[host_i] == host_a)
        .expect("host A row");
    assert_eq!(row_a[tried_i], "2");
    assert_eq!(row_a[ok_i], "1");
    assert_eq!(row_a[top_i], "http");

    let host_b = shouting_toad::hosts::host_key(&srv_b.base);
    let row_b = rows
        .iter()
        .find(|r| r[host_i] == host_b)
        .expect("host B row");
    assert_eq!(row_b[tried_i], "1");
    assert_eq!(row_b[ok_i], "1");
    assert_eq!(row_b[top_i], "");
}

#[test]
fn hosts_csv_records_expired_tls_error() {
    let port = tls_server(
        include_bytes!("fixtures/tls/expired.crt.der"),
        include_bytes!("fixtures/tls/expired.key.der"),
    );
    let c = crawl(
        &[format!("https://127.0.0.1:{port}/")],
        true,
        Config {
            check_external: false,
            crawl_sitemaps: false,
            ai_bots: false,
            retry_pass: false,
            ..config()
        },
    );

    let buf = shouting_toad::report::hosts_csv_to(Vec::new(), &c).unwrap();
    let csv = String::from_utf8(buf).unwrap();
    let mut lines = csv.lines();
    let header = lines.next().unwrap();
    let host_i = csv_col_index(header, "host");
    let issuer_i = csv_col_index(header, "tls_issuer");
    let tls_err_i = csv_col_index(header, "tls_error_class");

    let rows: Vec<Vec<String>> = lines.map(parse_csv_row).collect();
    let host = format!("127.0.0.1:{port}");
    let row = rows
        .iter()
        .find(|r| r[host_i] == host)
        .expect("expired TLS host row");
    assert_eq!(row[tls_err_i], "tls_expired");
    assert_eq!(row[issuer_i], "");
}

#[test]
fn checkpoint_round_trip() {
    use shouting_toad::crawler::{Checkpoint, Event};
    use std::collections::HashSet;
    use std::sync::{atomic::Ordering, Arc};

    let srv = Server::start(|b, _, _| {
        let mut pages = Vec::new();
        for i in 0..30usize {
            let path = if i == 0 {
                "/".to_string()
            } else {
                format!("/p{i}")
            };
            let mut links = Vec::new();
            for child in [2 * i + 1, 2 * i + 2] {
                if child < 30 {
                    links.push(format!("/p{child}"));
                }
            }
            let refs: Vec<&str> = links.iter().map(String::as_str).collect();
            let doc = linking(b, &path, &refs);
            pages.push((path, doc));
        }
        let mut s: Site = pages.into_iter().map(|(p, d)| (p, d.route())).collect();
        s.insert(
            "/robots.txt".into(),
            Route::new(200, "text/plain", "User-agent: *\nAllow: /\n"),
        );
        s
    });

    let cp_path = std::env::temp_dir().join(format!("st-cp-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&cp_path);

    let cfg1 = Config {
        threads: 2,
        delay_ms: 10,
        checkpoint: cp_path.display().to_string(),
        checkpoint_every: 5,
        check_external: false,
        check_resources: false,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let handle = shouting_toad::crawler::start(vec![srv.url("/")], false, cfg1).unwrap();
    let mut run1_pages = Vec::new();
    for ev in handle.rx.iter() {
        match ev {
            Event::Page(p) => {
                run1_pages.push(*p);
                let crawled = run1_pages
                    .iter()
                    .filter(|p| p.source != Some(Source::Robots))
                    .count();
                if crawled >= 12 {
                    handle.stop.store(true, Ordering::Relaxed);
                }
            }
            Event::Finished => break,
            _ => {}
        }
    }

    assert!(cp_path.is_file(), "checkpoint.json should exist");
    let raw = std::fs::read_to_string(&cp_path).unwrap();
    let cp: Checkpoint = serde_json::from_str(&raw).expect("checkpoint.json should parse");
    assert!(
        cp.seen.len() > run1_pages.len(),
        "seen ({}) should exceed pages received ({})",
        cp.seen.len(),
        run1_pages.len()
    );
    assert!(!cp.queue.is_empty(), "checkpoint queue should not be empty");

    let reqs_so_far = || -> usize {
        srv.requests_to("/")
            + (1..30usize)
                .map(|i| srv.requests_to(&format!("/p{i}")))
                .sum::<usize>()
    };
    let reqs_run1 = reqs_so_far();

    let cfg2 = Config {
        threads: 4,
        delay_ms: 0,
        resume_from: Some(Arc::new(cp)),
        check_external: false,
        check_resources: false,
        crawl_sitemaps: false,
        ai_bots: false,
        ..config()
    };
    let c2 = crawl(&[srv.url("/")], false, cfg2);
    let run2_reqs = reqs_so_far() - reqs_run1;
    let run2_non_robots = c2
        .pages
        .iter()
        .filter(|p| p.source != Some(Source::Robots))
        .count();
    assert!(
        run2_reqs < 30 && run2_non_robots < 30,
        "second run fetched too many pages (reqs={run2_reqs}, pages={run2_non_robots})"
    );

    let union_urls: HashSet<String> = run1_pages
        .iter()
        .chain(&c2.pages)
        .map(|p| p.url.clone())
        .collect();
    assert!(union_urls.contains(&srv.url("/")));
    for i in 1..30usize {
        assert!(
            union_urls.contains(&srv.url(&format!("/p{i}"))),
            "missing /p{i} from union of both runs"
        );
    }

    let _ = std::fs::remove_file(&cp_path);
}

#[test]
fn ai_labels_are_read_from_picture_files_only_when_asked() {
    const LABEL: &str = "http://cv.iptc.org/newscodes/digitalsourcetype/trainedAlgorithmicMedia";
    let build = |b: &str| {
        let imgs = r#"<img src="/ai.png" alt="A toad"><img src="/plain.png" alt="A pond"><img src="/gone.png" alt="Gone">"#;
        site(
            b,
            &[("/", Doc::good(b, "/", "Pictures").body(imgs))],
            vec![
                (
                    "/ai.png",
                    file("image/png", format!("..<x:xmpmeta>{LABEL}</x:xmpmeta>")),
                ),
                ("/plain.png", file("image/png", "..")),
            ],
        )
    };
    for on in [true, false] {
        let srv = Server::start(|b, _, _| build(b));
        let mut cfg = config();
        cfg.ai_labels = on;
        let c = crawl(&[srv.url("/")], false, cfg);
        let label = |path: &str| get(&c, &srv, path).unwrap().ai_label.as_deref();
        assert_eq!(label("/ai.png"), on.then_some("AI-generated"));
        assert_eq!(label("/plain.png"), on.then_some("No label"));
        assert_eq!(label("/gone.png"), None, "an error page is not a picture");
        let csv = shouting_toad::report::images_csv(&c);
        assert!(csv.lines().next().unwrap().contains("AI Label"), "{csv}");
        assert_eq!(csv.contains("AI-generated"), on, "{csv}");
    }
}
