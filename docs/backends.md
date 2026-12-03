# Fetch Backends

`FetchBackend` is the public trait that separates ShoutingToad's crawl and audit logic from how bytes are fetched. Every HTTP fetch in the crawler goes through `FetchBackend::fetch`, so live HTTP requests and offline or archive replays share the same parsing, checks, and exports.

## Request and response types

`FetchRequest` describes one request to a backend:

- `url`: target URL string.
- `head`: `true` for a HEAD request, `false` for GET. Live backends send HEAD; replay backends answer a HEAD like a GET without the body.
- `limit`: maximum decompressed body size to keep, in bytes.
- `accept`: `Accept` header value.
- `user_agent`: optional override for the client's default user agent.
- `FetchRequest::get(url)` constructs a GET request with HTML `Accept` headers and a 15 MiB limit.

`FetchResponse` holds what came back:

- `status`: HTTP status code.
- `reason`: HTTP reason phrase.
- `headers`: response headers as `(name, value)` pairs.
- `version`: HTTP protocol version string.
- `elapsed_ms`: round-trip time in milliseconds.
- `body`: decompressed response body bytes.
- `transfer`: compressed byte length received over the wire.
- `encoding`: lower-case `Content-Encoding` header value, or empty if none.
- `resp.header(name)` returns the first header matching `name`, ignoring case.

Failures return `net::FetchError` with a human-readable `msg` and a classified `ErrorClass`.

## Example

```rust
use shouting_toad::backend::{FetchBackend, FetchRequest, LiveBackend};
use std::sync::{atomic::AtomicBool, Arc};
use std::time::Duration;

let client = reqwest::blocking::Client::new();
let stop = Arc::new(AtomicBool::new(false));
let backend = LiveBackend::new(client, 20, Duration::ZERO, stop);
let resp = backend.fetch(&FetchRequest::get("https://example.com")).unwrap();
println!("{} ({} bytes)", resp.status, resp.body.len());
```

## Backends

| Backend | Status | `head` behaviour | Missing page behaviour |
|---|---|---|---|
| `LiveBackend` | Done | Sends HTTP HEAD and returns an empty body | Returns HTTP 404, or `FetchError` if the host is unreachable |
| `SavedHtml` | Coming in 1.1.0 | Answers like GET without the body | Returns `FetchError` when the URL is not in the store |
| `Wayback` | Coming in 1.1.0 | Answers like GET without the body | Returns `FetchError` when no capture exists, or the archived status |
