# Page bundles (`export-bundles`)

The `export-bundles` command writes one compact JSON file for each internal HTTP 200 HTML page in a saved crawl, plus an `index.json` summary file. Non-HTML resources, redirects, errors, and external URLs are skipped.

```sh
shouting-toad export-bundles out/crawl.shoutingtoad --out bundles/
shouting-toad export-bundles out/crawl.shoutingtoad --out bundles/ --max-text-chars 8000
```

Files are named `DIR/<n>-<slug>.json`, where `<n>` is a zero-padded running number and `<slug>` is the URL path reduced to `[a-z0-9-]` (at most 60 characters).

## Index file (`index.json`)

`DIR/index.json` holds an array of summary objects so scripts can find pages before reading individual bundles:

- `file`: bundle filename inside `DIR`
- `url`: normalized page URL
- `title`: first page title, or empty string when missing
- `issues`: count of audit checks triggered on the page

## Per-page bundle fields

Every bundle JSON object writes its keys in this order:

1. `url`: normalized page URL.
2. `title`: first `<title>` value, or `null` when missing.
3. `meta_description`: first meta description, or `null` when missing.
4. `canonical`: first canonical URL, or `null` when missing.
5. `lang`: HTML `lang` attribute, or `null` when missing.
6. `h1`: array of H1 heading texts.
7. `headings`: array of `{ level, text }` objects in document order (`text` is populated for H1 and H2, and empty for H3 to H6).
8. `text`: visible page text, capped at `--max-text-chars` characters (default 20000).
9. `word_count`: visible word count.
10. `images`: array of `{ src, alt, context }` objects (`alt` is a string or `null`; `context` is empty when surrounding text is not stored).
11. `links`: `{ internal, external, top_anchor_texts }` with outgoing link counts and up to 10 most frequent non-empty anchor texts.
12. `schema_types`: deduplicated list of JSON-LD `@type` names.
13. `tech`: list of detected technology names.
14. `issues`: array of `{ id, name, priority, category }` objects for every audit check this URL triggers.
15. `inlinks`: count of internal pages linking to this URL.

## Example

```json
{
  "url": "https://example.com/about",
  "title": "About Us",
  "meta_description": "Learn about our team.",
  "canonical": "https://example.com/about",
  "lang": "en",
  "h1": ["About Us"],
  "headings": [
    { "level": 1, "text": "About Us" },
    { "level": 2, "text": "Our Team" }
  ],
  "text": "About Us Our Team We build web tools.",
  "word_count": 8,
  "images": [
    { "src": "https://example.com/team.jpg", "alt": "Our team", "context": "" }
  ],
  "links": {
    "internal": 3,
    "external": 1,
    "top_anchor_texts": ["Home", "Contact", "Docs"]
  },
  "schema_types": ["Organization"],
  "tech": ["Nginx"],
  "issues": [
    {
      "id": "description.too_short",
      "name": "Meta Description Too Short",
      "priority": "Low",
      "category": "Meta Description"
    }
  ],
  "inlinks": 2
}
```
