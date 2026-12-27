<p align="center">
  <img src="assets/icon_256.png" width="112" alt="ShoutingToad logo">
</p>

<h1 align="center">ShoutingToad SEO Spider</h1>

<p align="center">
  The ShoutingToad SEO Spider is a website crawler that audits your site for over 300 SEO issues to help improve both SEO, and UX and more.<br>
  Free, open source and fast. Runs on Windows, macOS and Linux, as a desktop app or from the command line.
</p>

<p align="center">
  <a href="https://github.com/NDcompany/ShoutingToad/releases/latest"><b>Download</b></a> ·
  <a href="https://github.com/NDcompany/ShoutingToad/wiki"><b>User guide</b></a> ·
  <a href="https://ndcompany.in/open-source/shoutingtoad"><b>Project page</b></a> ·
  <a href="#features">Features</a> ·
  <a href="#command-line-and-ci">Command line &amp; CI</a> ·
  <a href="#what-it-checks">What it checks</a> ·
  <a href="#building-from-source">Build from source</a>
</p>

<p align="center"><img src="docs/screenshot.png" alt="ShoutingToad showing a site audit" width="900"></p>

---

## Features

- **Fast, polite crawler.** Multi-threaded, with a configurable request delay. Respects robots.txt by default (one checkbox, or `--ignore-robots`, turns that off for sites you own), reads XML, RSS, Atom and text sitemaps, handles gzip and Brotli, and follows redirects, canonicals, hreflang and pagination links.
- **484 checks across 30 categories.** 381 of them look for problems, the "over 300 SEO issues" above; the other 103 point out opportunities. Each finding comes with its type (Issue, Warning or Opportunity), a priority, what it means and how to fix it.
- **AI search readiness.** Checks what AI crawlers can really fetch, not just what robots.txt says: the start page and the most-linked pages are requested with the published user agents of 18 AI crawlers (search, user-triggered and training bots from OpenAI, Anthropic, Perplexity, Google, Apple, Meta, Common Crawl and others) and compared with a normal request, so firewall and CDN blocks, bot challenges, thinner content and bot-specific noindex show up. It also flags content AI crawlers cannot see without JavaScript and scores how quotable each section of a page is.
- **Site-wide analysis.** Finds duplicate and near-duplicate content, orphan pages, redirect chains and loops, broken internal and external links, hreflang return links, canonical chains, crawl depth and sitemap problems.
- **Health score and overview dashboard.** See what matters first, then click any issue to list every affected URL.
- **URL inspector.** Shows the details, issues, inlinks, outlinks, images, HTTP headers, a Google snippet preview (desktop and mobile) and the structured data of any URL.
- **List mode.** Audit just the URLs you paste in, without following links.
- **Community rule packs.** Add your own checks as simple TOML files, or use the Shopify, WordPress, Local SEO and E-commerce packs. See [Rule packs](#rule-packs).
- **Custom search and extraction.** Count or extract anything in the HTML with regular expressions.
- **Title and description writer.** Suggests new titles and meta descriptions for pages that need them, using your own API key for Anthropic Claude, OpenAI or any OpenAI-compatible server (Ollama, LM Studio, OpenRouter), or Google Gemini. With no key it falls back to offline rules. Keys are never saved to disk.
- **Internal link finder.** Finds pages that mention another page's topic without linking to it.
- **Reports and exports.** A self-contained HTML audit report you can print to PDF, plus CSV exports of every URL, issue, inlink, outlink, image and redirect chain.
- **Save and reopen crawls** as `.shoutingtoad` files.
- **Crawl comparison.** Compare any two crawls: new, fixed and persisting findings per check, added and removed URLs, and changed status, indexability, titles, descriptions, H1s, canonicals, meta robots and word counts, with the health score change.
- **Picture descriptions.** `alt-text` suggests alt text for pictures that have none, with a vision model on your own computer (free) or your own OpenAI, Anthropic or Gemini key. Read each suggestion before you use it.
- **Quotes and numbers against their source.** `check-sources` takes every sentence with a link to another site and looks up its quotes and numbers on the linked page. Run it on a draft or a published article to see which figures a reader would not find there.
- **AI labels in pictures.** `--ai-labels` reads each picture file and shows which ones say they were made or edited with AI (IPTC source type and C2PA content credentials). Handy before a product feed goes out, or to see whether your CMS removed the label.
- **Archived pages.** Lists, downloads and audits Wayback Machine captures, and audits WARC files and Common Crawl records, with the same checks as a live crawl.
- **Built for long runs.** Waits out rate limits per host, retries at the end, resumes after a stop, and can write one JSON object per URL while it runs.
- **Site data.** Technology detection, parsed JSON-LD, every host's robots.txt and TLS certificate, DNS records and published business contacts, as CSV.
- **Site migrations.** Proposes a redirect for every old URL (same path, then title or H1, similar content, similar URL words) with a confidence score, lets you correct it, and exports the map plus ready-to-paste Apache, Nginx, Netlify and Cloudflare rules. Then checks the live redirects for 302s, chains, 404s and wrong targets.
- **Headless CLI** for scripts and CI pipelines, with exit codes for quality gates.
- **Optional JavaScript rendering.** Renders pages with the Chrome, Chromium or Edge already on your computer (nothing is downloaded) and shows **raw vs rendered** side by side: what browsers and Google see against what crawlers that don't run JavaScript, such as most AI crawlers, see. Flags content, links, titles, canonicals and robots tags that only exist after JavaScript, JavaScript errors and render timeouts, and follows links that only appear after rendering.
- **Phone layout and screenshots.** `--phone` lays every page out on a phone screen and flags pages that scroll sideways, links and buttons too small to tap, and small text. It also names what moves while the page loads (layout shift) and the largest element on the first screen. `--screenshots <dir>` also saves a full-page picture of every page on a desktop and on a phone.
- **Accessibility (WCAG 2.2 / EAA) starter report.** Maps the accessibility, mobile and image checks to WCAG 2.2 success criteria (Level A and AA), with pass/fail counts and affected URLs. With rendering on it also measures text colour contrast (1.4.3), visible keyboard focus (2.4.7) and mouse-only click handlers (2.1.1). `--axe` adds the WCAG A and AA rules of axe-core. Automated testing covers only part of WCAG; the report says so plainly and is not a compliance statement.
- **Core Web Vitals field data.** With your own free Google API key for the Chrome UX Report, adds real-user LCP, INP, CLS, FCP and TTFB (phone and desktop) for the site and each indexable URL, and flags poor and needs-improvement values. The key is never saved to disk.
- **No account, no limits, no telemetry.** It only talks to the site you crawl and, if you choose, your AI provider and the Chrome UX Report API.

## Install

Download the latest build for your system from the **[Releases page](https://github.com/NDcompany/ShoutingToad/releases/latest)**.

| System | File | How to install |
| --- | --- | --- |
| Windows 10/11 (64-bit) | [`ShoutingToad-Setup-x64.exe`](https://github.com/NDcompany/ShoutingToad/releases/latest/download/ShoutingToad-Setup-x64.exe) | Run the installer. No administrator rights needed; it adds Start-menu (and optional desktop) shortcuts, opens `.shoutingtoad` files, can put `shouting-toad` on your PATH, and uninstalls from *Settings → Apps*. If SmartScreen warns about an unrecognised app, choose *More info → Run anyway*. |
| Windows, portable | `shouting-toad-x86_64-pc-windows-msvc.zip` | Unzip and run `shouting-toad.exe`; nothing is installed. |
| macOS (Apple Silicon) | `ShoutingToad-aarch64-apple-darwin.app.zip` | Unzip and drag **ShoutingToad.app** into Applications. The first time, right-click it and choose **Open**. |
| macOS (Intel) | `ShoutingToad-x86_64-apple-darwin.app.zip` | As above. |
| Linux (x86-64) | `shouting-toad-x86_64-unknown-linux-gnu.tar.gz` | Extract, then run `./install_linux.sh`. Run it as root to install for all users. |

With Homebrew or Scoop:

```bash
brew install oceanofanything/tap/shouting-toad        # macOS and Linux
```

```powershell
scoop bucket add ndco https://github.com/OCEANOFANYTHING/homebrew-tap   # Windows
scoop install ndco/shouting-toad
```

On Linux you can also install straight from GitHub:

```bash
curl -fsSL https://raw.githubusercontent.com/NDcompany/ShoutingToad/main/installer/install_linux.sh | bash
```

## Using the app

1. Type a website address and press **Start**.
2. The **Overview** shows the health score, the top findings, response codes, crawl depth and content types while the crawl runs.
3. The **Issues** panel on the left lists everything found, grouped by category. Click an issue to list the affected URLs, with an explanation and how to fix it.
4. Click any URL to inspect it in the panel at the bottom.
5. Use **Reports → HTML audit report** for a shareable report, **Export** for CSVs, and **File → Save crawl** to keep the crawl.

**Configuration → Spider settings** controls the limits, threads, delay, user agent (including Googlebot presets), robots.txt handling, subdomains, external link checks, include/exclude patterns and custom search.

## Command line and CI

```text
shouting-toad crawl https://example.com --out report --max-urls 5000
shouting-toad list urls.txt --out report
shouting-toad checks            # every check as CSV
shouting-toad compare before.shoutingtoad after.shoutingtoad --out comparison
shouting-toad migrate old-site.shoutingtoad new-site.shoutingtoad --out migration
shouting-toad validate-redirects migration/redirect_map.csv --out redirect-check
shouting-toad reextract saved-html --extract "<h1>(.*?)</h1>" --out h1.csv
shouting-toad wayback history https://example.com
shouting-toad list urls.txt --wayback 2020 --out archived
shouting-toad scan https://example.com --json
shouting-toad sample report/crawl.shoutingtoad --where "Status Code=404" --recheck
shouting-toad page-data report/crawl.shoutingtoad --gsc Pages.csv --ga4 ga4.csv --out page-data.csv
shouting-toad alt-text report/crawl.shoutingtoad --ai-url http://localhost:11434/v1 --model qwen3.5:4b
shouting-toad check-sources draft.html https://example.com/blog/post
shouting-toad --help            # or --help after any command
```

Each run writes `report.html`, `issues.csv`, `issue_urls.csv`, `internal.csv`, `inlinks.csv`, `outlinks.csv`, `images.csv`, `redirects.csv`, `ai_bots.csv`, `robots.csv`, `hosts.csv`, `tech.csv`, `schema.csv`, `render_details.csv` (with `--render`), `accessibility.html`, `accessibility.csv`, `run.json` and `crawl.shoutingtoad` (which opens in the app). `--exports` picks the ones you want, and `--format ndjson` writes [one JSON object per URL](docs/ndjson.md) instead. What changed in each version is in the [changelog](CHANGELOG.md).

Add `--render` to render pages with your installed Chrome or Edge (`--chrome <path>` to pick one, `--render-tabs <n>` for parallel tabs), `--phone` to also check each page on a phone screen, `--screenshots <dir>` to keep full-page pictures as well, and `--crux-key <key>` (or the `CRUX_API_KEY` environment variable) for Core Web Vitals field data.

`--search <regex>` counts matches in each page's HTML and `--extract <regex>` keeps them (up to 50 a page) in `internal.csv`. `--save-html <dir>` keeps every fetched HTML page, gzip-compressed, with an `index.csv` (`--save-html-max-kb` caps the page size, default 5120); `shouting-toad reextract <dir> --extract <regex> [--search <regex>] --out results.csv` then re-runs extraction over the kept pages offline, without crawling again.

Use `--fail-on high|medium|low` to exit with code 2 when the site has Issues at that priority or above, or `--fail-on-check <id>` to fail on specific checks. This makes ShoutingToad an SEO quality gate for deployments. **Reports → CI workflow** in the app generates a ready-made GitHub Actions workflow; the core of it is:

```yaml
- run: |
    curl -fsSL -o st.tar.gz https://github.com/NDcompany/ShoutingToad/releases/latest/download/shouting-toad-x86_64-unknown-linux-gnu.tar.gz
    tar -xzf st.tar.gz
    ./shouting-toad crawl "https://staging.example.com" --out seo-report --fail-on high
```

### Fail only on new issues

A site with known issues can still gate deployments: compare each crawl with the previous one and fail only on what got worse.

```text
shouting-toad crawl https://staging.example.com --out seo-report \
  --baseline previous/crawl.shoutingtoad --fail-on-new high \
  --summary-md seo-report/summary.md --badge seo-report/seo-badge.svg
```

This writes `comparison.html`, `comparison.csv` (per check: URLs before and after, new, fixed, persisting), `comparison_issue_urls.csv` and `url_changes.csv` next to the usual reports. `--summary-md` writes a Markdown summary for a pull request comment or `$GITHUB_STEP_SUMMARY`. A missing baseline file counts as the first run. In **Reports → CI workflow**, tick *Compare with the previous run* to get a workflow that keeps the last passing crawl in the Actions cache and uses it as the baseline.

### SEO health badge

`--badge seo-badge.svg` writes a badge with the health score (green from 90, red below 50). Commit or publish it and link it back here:

```markdown
[![SEO health score](seo-badge.svg)](https://github.com/NDcompany/ShoutingToad)
```

### Site migrations

1. Crawl the old site and the new one (staging is fine; the host may differ) and save both crawls.
2. `shouting-toad migrate old.shoutingtoad new.shoutingtoad --out migration` writes `redirect_map.csv` (old, new, confidence, reason) and `redirects.htaccess`, `redirects.nginx.conf`, `_redirects` (Netlify) and `cloudflare_bulk_redirects.csv`. Unmatched URLs get their closest parent page as a suggestion in the CSV but stay out of the server rules until you decide. In the app, **Tools → Migration redirect mapper** shows the same table and lets you edit any target before exporting.
3. After launch, `shouting-toad validate-redirects redirect_map.csv --out check` crawls the old URLs and lists every one that does not 301 straight to its mapped page: temporary redirects, chains, 404s, wrong targets and broken targets. It exits with code 2 if any are wrong; pass `--crawl FILE` to check a saved crawl instead.

**Tools → Compare with a saved crawl** in the app compares the open crawl with a saved one, with filters and exports.

## Rule packs

Rule packs add checks written as small TOML files: CSS selectors, regexes on the HTML, URL, headers, status codes and page metrics, combined with `all`, `any` and `not`. Their findings appear everywhere the built-in checks do, including `--fail-on-check`.

```toml
[[rule]]
id = "old-shop-links"
name = "Links to the old shop"
kind = "issue"
priority = "high"
fix = "Link to /store/ instead."
when = { selector = 'a[href*="shop.example.com"]' }
```

```text
shouting-toad crawl https://example.com --rules wordpress
shouting-toad crawl https://example.com --rules my-pack.toml
shouting-toad rules validate my-pack.toml
```

In the app: **Configuration → Rule packs…**. Four starter packs are built in: `shopify`, `wordpress`, `local-seo` and `ecommerce`. To change one, start from its file in [`rules/`](rules). The [rule pack guide](docs/rule-packs.md) covers the full format, testing and sharing; publish your own pack with the GitHub topic `shoutingtoad-rules`.

## What it checks

| Category | Checks | Examples |
| --- | ---: | --- |
| Response Codes | 59 | 4xx and 5xx errors by code, timeouts, TLS errors, rate limits, bot checks, failures on our side, URLs blocked by robots.txt |
| Redirects | 13 | Chains, loops, redirects to errors, HTTPS→HTTP, meta refresh, JavaScript redirects |
| Security | 25 | HTTP pages, mixed content, HSTS, CSP, cookie flags, unsafe cross-origin links |
| URL | 19 | Uppercase, parameters, session IDs, tracking parameters, duplicates via case or trailing slash |
| Page Titles | 17 | Missing, duplicate, too long in characters or pixels, same as H1, placeholder text |
| Meta Description | 14 | Missing, duplicate, length, pixel width, outside `<head>` |
| Meta Keywords | 3 | Present, multiple, duplicate |
| H1 / H2 / Headings | 16 | Missing, duplicate, multiple, empty, skipped levels |
| Content | 10 | Thin content, exact and near duplicates, soft 404s, readability, lorem ipsum |
| Images | 17 | Missing alt text, broken, oversized, missing dimensions (CLS), legacy formats |
| Canonicals | 18 | Missing, conflicting, pointing at redirects, errors, noindex pages or chains |
| Pagination | 6 | Broken or non-indexable rel=next/prev, loops |
| Directives | 17 | noindex, nofollow, X-Robots-Tag, snippet limits, conflicting directives |
| Robots.txt | 11 | Missing, server errors, blocking the whole site, syntax errors |
| Sitemaps | 18 | Missing, invalid, oversized, redirects, errors, noindex URLs, orphan pages |
| Hreflang | 13 | Missing return links, invalid codes, missing x-default, non-canonical targets |
| Structured Data | 69 | JSON-LD errors and the required and recommended properties for Google rich results |
| Social | 13 | Open Graph and Twitter card tags |
| Links | 22 | Broken internal and external links, redirects, nofollow, broken #bookmarks, crawl depth |
| Resources | 11 | Broken CSS and JavaScript, content that needs JavaScript to render, third-party scripts |
| Performance | 21 | Slow responses, compression, HTTP/2, caching, render-blocking scripts, DOM size, page weight; with `--phone`, content that moves while loading and how the largest image loads |
| Core Web Vitals | 12 | Poor or needs-improvement LCP, INP and CLS field data, per URL and for the whole site (needs a CrUX API key) |
| Rendering | 9 | Content and links only visible after JavaScript, title/H1/canonical/robots changed by JavaScript, JS errors, render timeouts (needs rendering on) |
| Mobile | 10 | Viewport, zoom disabled, plugins, icons; with `--phone`, sideways scrolling, small tap targets and small text |
| Accessibility | 17 | Language, link and button names, form labels, captions, landmarks; with rendering on, colour contrast, visible focus and keyboard access; with `--axe`, the WCAG rules of axe-core |
| Validation | 12 | Doctype, invalid `<head>` elements, character encoding |
| AMP | 3 | Broken or invalid AMP links |
| AI Search | 9 | AI search crawlers blocked by a firewall/CDN or robots.txt, user-triggered fetchers blocked, bot-specific noindex, content invisible without JavaScript, low section quotability, training-crawler policy |

Run `shouting-toad checks`, or open **Help → All checks** in the app, to see every check with its explanation and fix.

## Building from source

You need the stable [Rust toolchain](https://rustup.rs) (1.87 or newer).

```bash
git clone https://github.com/NDcompany/ShoutingToad.git
cd ShoutingToad
cargo build --release      # binary in target/release/
cargo test                 # unit and end-to-end tests
```

On Linux, install the windowing libraries first: `sudo apt install libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libgl1-mesa-dev`.

## Contributing

Bug reports, rules, translations, testing and code are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) shows how to start, and the [good first issues](https://github.com/NDcompany/ShoutingToad/contribute) say which file to open and how to test. If a check got it wrong, [open an issue](https://github.com/NDcompany/ShoutingToad/issues/new/choose) with the URL or a small HTML sample.

## Contributors

People who have helped, listed with their permission. The list starts empty: [be the first](CONTRIBUTING.md).

## License

ShoutingToad is free software: you can redistribute it and modify it under the terms of the [GNU Affero General Public License v3.0](LICENSE) or (at your option) any later version.

It contains [axe-core](https://github.com/dequelabs/axe-core) 4.14.1 by Deque Systems, unchanged, under the [Mozilla Public License 2.0](https://github.com/NDcompany/ShoutingToad/blob/main/assets/axe-core/LICENSE); its source is at the first link.

Made by [N&D Co.](https://ndcompany.in). Project page: [ndcompany.in/open-source/shoutingtoad](https://ndcompany.in/open-source/shoutingtoad)
