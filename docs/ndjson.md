# NDJSON page output (`pages.ndjson`)

With `--format ndjson` or `--format both`, ShoutingToad writes `<out>/pages.ndjson` as pages finish.

Each line is one JSON object representing one fetched URL, written in the order pages finished and flushed after each line. Nested lists (such as `headers`, `custom_extract`, and HTML links, images, and headings inside `html`) are kept whole. `html` is `null` for non-HTML URLs (redirects, images, scripts, stylesheets, or failed requests).

New fields may be added at any time, and existing fields are not renamed. Audit issues per page are written to `issue_urls.csv`, not to `pages.ndjson`.

## Top-level fields

The fields match the `Page` struct in `src/model.rs`:

- `id`: sequential page ID assigned during the crawl.
- `url`: normalized URL that was fetched.
- `source`: how the spider found the URL (`Seed`, `Link`, `Redirect`, `Image`, `Script`, `Stylesheet`, `Canonical`, `Hreflang`, `Pagination`, `Amp`, `Sitemap`, `Robots`), or `null`.
- `is_internal`: `true` if the URL belongs to the crawled site (or is a listed seed).
- `depth`: link depth from the start URL (`0` for seeds).
- `status`: HTTP status code (`0` when no HTTP response arrived).
- `status_text`: HTTP reason phrase or error summary.
- `error`: fetch or network error message, or `null`.
- `error_class`: classified failure kind (such as `dns_nxdomain`, `dns_temporary`, `timeout`, `tls_expired`, `rate_limited`, `bot_check`, `http`), or `null`.
- `retries`: number of retries attempted for this URL.
- `first_error_class`: error class from the first failed attempt before retries, or `null`.
- `blocked_by_robots`: `true` if disallowed by `robots.txt`.
- `content_type`: value of the `Content-Type` response header.
- `headers`: response headers as `[name, value]` pairs.
- `http_version`: HTTP protocol version string (such as `HTTP/1.1` or `HTTP/2`).
- `response_ms`: response time in milliseconds.
- `transfer_size`: bytes received on the wire before decompression.
- `size`: body size in bytes after decompression.
- `content_encoding`: `Content-Encoding` header value (such as `gzip` or `br`), or empty.
- `redirect_to`: resolved `Location` target on 3xx redirects, or `null`.
- `html`: parsed HTML data (`titles`, `meta_descriptions`, `h1`, `links`, `images`, `scripts`, `text`, and more), or `null` for non-HTML URLs.
- `custom_search_hits`: number of `--search` matches on the page.
- `custom_extract`: list of `--extract` matches on the page.
- `from_seed`: listed seed URL this page was picked from when `--per-site-pages` is used, or `null`.
- `archive_url`: raw Wayback Machine `id_` playback URL when fetched via `--wayback`, or `null`.
- `archive_timestamp`: 14-digit capture timestamp when fetched via `--wayback`, or `null`.
- `tech`: list of detected technology and tracker hits (`id`, `name`, `group`, `category`, `version`, `evidence`), omitted when empty.
- `business`: extracted business signals (`booking_tool`, `ordering_tool`, `review_widget`, `maps`, `messaging`, `tel_links`, `prices_found`, `price_samples`, `opening_hours`), omitted when empty.
- `schema`: flattened JSON-LD entities (`block`, `types`, `name`, `telephone`, `street`, `locality`, `region`, `postal_code`, `country`, `opening_hours`, `price_range`, `same_as`, `id`), omitted when empty; full JSON-LD blocks remain in `html.json_ld`.
- `contacts`: list of extracted role email addresses, social profile links, and company IDs (`kind`, `value`, `label`, `evidence`) when `--contacts` is used, omitted when empty.
- `rendered`: post-JavaScript render metrics and links when `--render` is enabled (omitted when absent).
- `cwv`: Chrome UX Report field data when `--crux-key` is used (omitted when absent).

## Examples

Filter URLs with `jq`:

```sh
jq -r 'select(.status >= 400) | [.status, .url] | @tsv' out/pages.ndjson
```

Stream lines in Python:

```python
import json

with open("out/pages.ndjson", encoding="utf-8") as f:
    for line in f:
        page = json.loads(line)
        print(page["status"], page["url"])
```
