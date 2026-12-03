mod support;

use shouting_toad::backend::{FetchBackend, FetchRequest, FetchResponse, LiveBackend};
use shouting_toad::net::FetchError;
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;
use support::{html, Server};

#[test]
fn live_backend_fetches_page_from_test_server() {
    let srv = Server::start(|_base, _ext, _port| {
        HashMap::from([(
            "/".into(),
            html("<!DOCTYPE html><html><head><title>Home</title></head><body>Hi</body></html>")
                .header("X-Backend-Test", "ok"),
        )])
    });

    let backend = LiveBackend::new(
        reqwest::blocking::Client::new(),
        10,
        Duration::ZERO,
        Arc::new(AtomicBool::new(false)),
    );
    let resp = backend.fetch(&FetchRequest::get(&srv.url("/"))).unwrap();

    assert_eq!(resp.status, 200);
    assert!(String::from_utf8_lossy(&resp.body).contains("Hi"));
    assert_eq!(resp.header("x-backend-test"), Some("ok"));
}

struct CannedBackend;

impl FetchBackend for CannedBackend {
    fn name(&self) -> &'static str {
        "canned"
    }

    fn fetch(&self, _req: &FetchRequest) -> Result<FetchResponse, FetchError> {
        Ok(FetchResponse {
            status: 200,
            reason: "OK".into(),
            headers: vec![("Content-Type".into(), "text/html".into())],
            version: "HTTP/1.1".into(),
            elapsed_ms: 1,
            body: b"<h1>Canned</h1>".to_vec(),
            transfer: 15,
            encoding: String::new(),
        })
    }
}

#[test]
fn custom_fetch_backend_works_as_trait_object() {
    let backend: Box<dyn FetchBackend> = Box::new(CannedBackend);
    assert_eq!(backend.name(), "canned");

    let resp = backend
        .fetch(&FetchRequest::get("https://example.test/page"))
        .unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"<h1>Canned</h1>");
    assert_eq!(resp.header("content-type"), Some("text/html"));
}
