# Changelog

## 1.5.2

### Fixed

- The four starter rule packs (Shopify, WordPress, Local SEO and E-commerce) were in no download, although the guide said so. They are now part of the program. In the app, **Configuration → Rule packs…** has a button for each. On the command line, use the name: `--rules wordpress`, or `rules list wordpress`. A name wins over a file or folder called the same in the current folder; write `./wordpress` for yours.
- The badge (`--badge`) now uses the colours of the app and the report: green from 85, amber from 60, red below. Before, it had six colours with other limits, so the same score could be green on the badge and amber in the report.

## 1.5.1

### Fixed

- When a crawl read several large pages from one Google server, some arrived broken, and nothing said so: they showed "200 OK" with a wrong word count, no headings and no canonical. Google sends empty HTTP/2 frames between the others; the HTTP/2 library took more than 100 of them on one connection for an attack and closed it. Its new version does not. Other servers that send this way were affected too. To find such pages in an older crawl, look in `internal.csv` for rows with a **Content Encoding** and a **Word Count** above 0 where **Size** and **Transferred** are the same. Rows with 0 words are pages that were only checked for being there.
- A page whose download breaks off is fetched once more. If that breaks off too, its status says "download broke off, page incomplete". Before, the broken page counted as whole, and a compressed one was not even unpacked.
- `check-sources`: a sentence without a link that stands between two linked sentences is now looked up on both pages. Before, only the page after it was read, so a figure from the earlier page was "Not found".

## 1.5.0

Descriptions for pictures that have none, AI labels in pictures, and a check of quotes and numbers against their source. 484 checks.

### Added

- Suggested descriptions for pictures that have none: `shouting-toad alt-text <crawl>`, or **Tools → Picture description writer** in the app. A vision model on your own computer (Ollama, LM Studio) does it for free; OpenAI, Anthropic and Gemini work with your own key. It picks pictures without an alt attribute, or with a generic word or a file name as text, and leaves `alt=""` alone. Nothing is sent until you choose a service, and nothing on the site is changed.
- `shouting-toad check-sources <URL or HTML file>` looks up the quotes and numbers of a text on the pages it links to, and writes a CSV: found, rounded (with the exact figure), not found, or why a page could not be read. It uses no AI. "Not found" means a person should look: the figure can be in a picture, a PDF or a part of the page that needs JavaScript.
- `--ai-labels` reads whether a picture says it was made or edited with AI: the IPTC source type in its XMP data and in C2PA content credentials. `images.csv` gets an **AI Label** column, the Images tab in the app shows it, and the summary counts them. It is off by default because it downloads every picture (on our own site a crawl took 32 seconds instead of 10). It shows what the file claims: a picture without a label can still be AI-made, and the signature in the credentials is not verified.

## 1.4.1

### Fixed

- `--screenshots`: on a busy computer, a section that fades in could be empty in the picture, more often in 1.4.0 than before. The program now waits at every step until Chrome has drawn the page.
- `--screenshots`: the phone picture could still stop after the first screen on a site that takes long to rebuild itself. The page now gets 15 seconds to come back, instead of about 7.

## 1.4.0

See what moves while a page loads, and run axe-core's accessibility rules on every page. 484 checks.

### Added

- `--phone` also looks at how each page loads. Three new checks: **Content Moves While the Page Loads** (CLS above 0.1, with the elements that moved), **Largest Image Loads Lazily** and **Largest Image Is a CSS Background**. The Rendered tab and `render_details.csv` name the elements. The times are measured on your computer, so no check uses them.
- `--axe` runs the WCAG A and AA rules of [axe-core](https://github.com/dequelabs/axe-core) 4.14.1 on every rendered page: about 70 rules for ARIA, names, forms, lists, tables and frames. A new check, **WCAG Rules Failed in axe-core**, lists each rule with its elements, and the accessibility report has a table of them. Nothing is downloaded: axe-core is part of the program.

### Fixed

- `--screenshots`: now and then Chrome never answers the request for a picture, and the picture was missing. The program now lets the page draw first and asks up to three times.
- `--screenshots`: a page that replaces built-in JavaScript functions could lose a picture that was already taken.
- `--screenshots`: when a picture is missing all the same, a warning says which one and why.

## 1.3.1

### Fixed

- `--screenshots`: on a site that rebuilds its page after the screen size changes, the phone picture could show only the first screen. The page now gets time to come back.
- `--screenshots`: a picture could be missing, after a wait of 30 seconds, when several pages were open at once. Pages now take turns for their pictures, so a run with many pages takes longer, about twice as long in our tests.

## 1.3.0

Every page can now be checked on a phone screen and photographed on desktop and phone. 480 checks.

### Added

- **`--phone`** checks every page on a phone screen 390 pixels wide: pages that scroll sideways (and the elements that cause it), links and buttons too small to tap (WCAG 2.5.8), and mostly small text. It uses the Chrome or Edge on this computer, like `--render`, and loads the pictures, so it is slower.
- **`--screenshots DIR`** saves a full-page picture of every page as it looks on a desktop and on a phone, with an `index.csv` that says which file belongs to which URL. Pages that scroll inside a box are opened up, and the browser asks sites for reduced motion, so sections that fade in are there; on a site that ignores this, one can still be missing. Pictures stop at 12,000 pixels. It includes everything `--phone` does.
- **`render_details.csv`** names what each check on a rendered page found: the elements with low contrast, without visible focus or out of reach of the keyboard, the JavaScript errors, and the phone layout problems.

### Fixed

- `wayback download --exact` downloads one capture of the page you asked for: the newest in the range, whether the archive saved it under http, https or www. It used to treat every spelling as a separate page, so with `--limit 1` it could pick an address such as `http://user@example.com/` and fail. It now reads only the newest rows of the index instead of all of them (example.com, one year: 1 request instead of 13).
- A list of over 5,000 URLs leaves out inlinks.csv, outlinks.csv and images.csv unless you pass `--exports all`. The last lines of the output now say so, also with `--quiet`; the note used to be lost among the progress lines.

## 1.2.0

Long lists finish without false errors, and a crawl can now be joined to search and traffic data. 477 checks.

### Added

- **`page-data`** joins page exports from Search Console, GA4 and Bing Webmaster Tools to a saved crawl: one row per page with its status, issues, clicks, position and sessions, most clicks first. It also lists pages that get traffic but that the crawl did not find. It only reads the files; no account or API key is needed.

### Fixed

- Long lists on Linux and macOS no longer run out of open files. A connection to every recent site stayed open for 90 seconds; past the system's limit (often 1,024, or 256 on macOS) every later URL failed at once with "Invalid argument (os error 22)" or "Too many open files", or was reported as a domain that does not exist. Idle connections now close after 15 seconds, ShoutingToad raises its own limit, and a lookup that fails for this reason never counts as a dead domain. In older versions, run `ulimit -n 10240` first.
- URLs that failed because of the computer running the crawl (its network or DNS) no longer count as broken links or "Connection Failed" issues. They have their own check, "Failed on Our Side, Not Checked", and their status says so and names the address tried.
- Stopping a crawl while the browser for JavaScript rendering is still starting now closes that browser before the crawl reports that it has finished. On macOS it could stay open if ShoutingToad was closed right after.
- The DNS library (hickory-resolver, now 0.26) and serde_json are updated past their published security advisories. The one that applied to ShoutingToad: with `--dns`, `--doh` or `--dns-records`, a malformed DNS reply could make it reserve far more memory than the reply needs.

## 1.1.1

An update for crawls that run for a long time, over many sites, or over pages that are no longer live.

### Added

- **Wayback Machine.** `wayback list`, `wayback history`, `wayback download` (a browsable mirror, resumable) and `wayback relink`. `list --wayback <year>` runs every check on the archived copy of each URL.
- **WARC and Common Crawl.** `list --warc <file>` audits the responses in a WARC file, and `list --cc-index <crawl-id>` looks URLs up in Common Crawl. Neither sends a request to the sites themselves.
- **Saved pages.** `--save-html` keeps every fetched page, `reextract` runs new `--search` and `--extract` patterns over them offline, and `list --from-store` audits them again.
- **Technology detection** in `tech.csv`: platforms, analytics, tag managers, booking and review widgets and more. Add your own with `--fingerprints`.
- **Structured data, hosts and robots.txt as data:** `schema.csv` (parsed JSON-LD business details), `hosts.csv` (one row per host with errors, bot checks and TLS certificate) and `robots.csv` (every host's rules). `--dns-records` adds DNS records and a hosting guess.
- **Published contacts:** `--contacts` lists role email addresses, social profiles and company IDs.
- **Key pages in list mode:** `--per-site-pages <n>` also fetches each site's price, booking, contact and similar pages.
- **NDJSON output** with `--format ndjson`, one object per URL, written while the crawl runs ([schema](docs/ndjson.md)).
- **Resume:** `--resume` continues a run that stopped.
- **`sample`** draws a repeatable sample from a crawl or CSV and can check each URL again. **`scan`** gives a quick look at one site as text or JSON. **`export-bundles`** writes one compact JSON file per page.
- **`--dns` and `--doh`** choose the DNS resolver, `--follow-hreflang` checks return links in list mode, `--exports` picks the files to write, and `run.json` records the version, settings and timings of every run.
- `--help` on every command.

### Changed

- `--delay` and rate-limit pauses apply to each host, so one slow site no longer holds up the others.
- A 429 is waited out (`Retry-After`, up to 300 seconds by default) and tried again at the end of the crawl. URLs that stay rate limited are listed as not checked.
- List mode follows redirects to other hosts and reports the final URL and status.
- Failures on our side (local network, temporary DNS) are retried and kept apart from dead domains. `--max-local-errors` stops a run whose own connection was down from looking like a web full of dead sites.
- `validate-redirects` follows instant meta refreshes and compares `#fragments` correctly.

### Fixed

- Links to sites that refuse crawlers but open for visitors are no longer reported as broken: Cloudflare, Vercel, Shopify, AWS WAF and Akamai checks, and LinkedIn's status 999, which used to be listed as a server error.
- An external host that stops answering is given up after 6 timeouts in a row. Its other links are listed as not tried.
- An HTTP/2 connection closed for sending too many requests counts as rate limiting and is tried again.
- External sites with an incomplete certificate chain are listed under SSL/TLS Error only, not also as broken links.
- "Missing Return Links" no longer fires on copies of a page whose canonical points at the clean URL.
- "Missing Content-Security-Policy" accepts a policy in a meta tag.

## 1.0.0

First release.
