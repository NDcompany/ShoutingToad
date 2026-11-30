mod support;

use shouting_toad::audit;
use shouting_toad::crawler::Config;
use shouting_toad::net::ErrorClass;
use shouting_toad::report;
use support::{closed_port, config, crawl, error, html, tls_server, Server, Site};

const EXPIRED_CERT: &[u8] = include_bytes!("fixtures/tls/expired.crt.der");
const EXPIRED_KEY: &[u8] = include_bytes!("fixtures/tls/expired.key.der");
const SELFSIGNED_CERT: &[u8] = include_bytes!("fixtures/tls/selfsigned.crt.der");
const SELFSIGNED_KEY: &[u8] = include_bytes!("fixtures/tls/selfsigned.key.der");

#[test]
fn error_classes_and_internal_csv_column() {
    let srv = Server::start(|_, _, _| {
        let mut site = Site::new();
        site.insert("/ok".into(), html("<html><body>ok</body></html>"));
        site.insert("/missing".into(), error(404));
        site.insert(
            "/slow".into(),
            html("<html><body>slow</body></html>").delay(3000),
        );
        site
    });
    let closed = closed_port();
    let expired_port = tls_server(EXPIRED_CERT, EXPIRED_KEY);
    let selfsigned_port = tls_server(SELFSIGNED_CERT, SELFSIGNED_KEY);

    let url_nx = "http://shoutingtoad-test.invalid/".to_string();
    let url_refused = format!("http://127.0.0.1:{closed}/");
    let url_slow = srv.url("/slow");
    let url_expired = format!("https://127.0.0.1:{expired_port}/");
    let url_selfsigned = format!("https://127.0.0.1:{selfsigned_port}/");
    let url_404 = srv.url("/missing");
    let url_200 = srv.url("/ok");

    let seeds = vec![
        url_nx.clone(),
        url_refused.clone(),
        url_expired.clone(),
        url_selfsigned.clone(),
        url_404.clone(),
        url_200.clone(),
    ];
    let cfg = Config {
        ai_bots: false,
        ..config()
    };
    let c = crawl(&seeds, true, cfg);
    let slow_c = crawl(
        std::slice::from_ref(&url_slow),
        true,
        Config {
            timeout_secs: 1,
            ai_bots: false,
            ..config()
        },
    );
    let page = |u: &str| {
        c.pages
            .iter()
            .chain(slow_c.pages.iter())
            .find(|p| p.url == u)
            .unwrap_or_else(|| panic!("missing page for {u}"))
    };

    let nx_page = page(&url_nx);
    if nx_page.error_class == Some(ErrorClass::DnsTemporary) {
        eprintln!(
            "note: resolver answered .invalid with DnsTemporary ({:?})",
            nx_page.error
        );
    } else {
        assert_eq!(nx_page.error_class, Some(ErrorClass::DnsNxdomain));
    }

    assert_eq!(
        page(&url_refused).error_class,
        Some(ErrorClass::ConnectRefused)
    );
    assert_eq!(page(&url_slow).error_class, Some(ErrorClass::Timeout));
    assert_eq!(page(&url_expired).error_class, Some(ErrorClass::TlsExpired));
    assert_eq!(
        page(&url_selfsigned).error_class,
        Some(ErrorClass::TlsUntrustedIssuer)
    );
    assert_eq!(page(&url_404).error_class, Some(ErrorClass::Http));
    assert_eq!(page(&url_200).error_class, None);

    let a = audit::run(&c);
    let mut buf = Vec::new();
    report::internal_csv_to(&mut buf, &c, &a).unwrap();
    let csv = String::from_utf8(buf).unwrap();
    let mut lines = csv.lines();
    let header = lines.next().unwrap();
    let err_col = header
        .split(',')
        .position(|h| h == "Error Class")
        .expect("Error Class column in internal.csv");

    let refused_row = lines
        .find(|l| l.starts_with(&format!("{url_refused},")))
        .expect("refused row in internal.csv");
    assert_eq!(refused_row.split(',').nth(err_col), Some("connect_refused"));
}
