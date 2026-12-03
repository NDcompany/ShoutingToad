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
| `SavedHtmlBackend` | Done | Answers like GET without the body | Returns HTTP 404 with reason `Not in the saved pages` and an empty body |
| `WaybackBackend` | Done | Answers from the CDX row without fetching the capture | Returns HTTP 404 with reason `Not archived` and an empty body |

### `SavedHtmlBackend` (`list --from-store <DIR>`)

`SavedHtmlBackend` replays HTML pages previously saved by `--save-html`, reading `DIR/index.csv` and loading each gzip-compressed body from `DIR`. It makes no live network requests and skips `robots.txt`, sitemaps, and host checks. Unreadable body files return `FetchError` with `ErrorClass::LocalIo`.

### `WaybackBackend` (`list --wayback <TS|YEAR>`)

`WaybackBackend` looks up each listed URL's capture nearest the given timestamp (1 to 14 digits; a 4-digit year such as `2019` means `20190701000000`) via the Wayback Machine CDX API and fetches the raw `id_` capture without following redirects on archive.org. It makes no requests to the live site and skips `robots.txt`, sitemaps, and host checks. It runs with one reader at a time using polite defaults (20 CDX requests per minute and 60 capture fetches per minute), pauses on HTTP 429, and stops cleanly with exit code 4 after 3 consecutive 429 responses so the run can continue with `--resume`. Each matched capture keeps the original URL in `Page.url` and records its timestamp in the `Archive Timestamp` column of `internal.csv` (and `archive_url` / `archive_timestamp` in `pages.ndjson`).
