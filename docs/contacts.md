# Contact and company ID extraction

ShoutingToad can extract published business contact details during `crawl` and `list` runs. This feature is off by default. Pass `--contacts` to turn it on.

## Using `--contacts`

```text
shouting-toad crawl https://example.com --contacts
shouting-toad list urls.txt --contacts
```

When `--contacts` is on and at least one hit is found, ShoutingToad writes `contacts.csv` with the columns `url`, `kind`, `value`, `label`, and `evidence`. It also fills the `Role Emails` and `Social Profiles` columns at the end of `internal.csv`, and adds `contacts` to `pages.ndjson` when NDJSON output is enabled. When `--contacts` is off, nothing is extracted and `contacts.csv` is not written.

## What is extracted

Extraction runs only on decoded HTML pages up to 2 MB of text. Text inside `<script>` and `<style>` elements is skipped.

* **Role email addresses (`role_email`)**: addresses from `mailto:` links, other link targets, and visible page text, kept only when the name before `@` (after removing any `+tag`) is an exact role name such as `info`, `contact`, `sales`, `support`, `hello`, `office`, `billing`, `jobs`, `press`, or `kontakt`. Values are stored in lower case, deduplicated, and capped at 5 per page. Placeholder domains such as `example.com`, `domain.com`, `email.com`, or `yourdomain` and asset names such as `logo@2x.png` are ignored.
* **Social profiles (`social`)**: profile or page links on Facebook, Instagram, LinkedIn (`/company/` or `/in/`), X or Twitter, YouTube (`/@`, `/channel/`, `/c/`, or `/user/`), TikTok (`/@`), Pinterest, Threads, GitHub (account root only), WhatsApp (`wa.me`), and Telegram (`t.me`). Query strings and fragments are removed. Share, intent, sharer, and post links are ignored. Kept links are capped at 3 per network per page.
* **Company IDs (`company_id`)**: registration numbers found within 40 characters of their label in visible text, including KvK (Netherlands), EU VAT (near VAT, BTW, USt-IdNr, TVA, IVA, or NIF), CIN and GSTIN (India), ABN (Australia), Companies House (UK), HRB/HRA (Germany), and SIRET/SIREN (France). Spaces are removed from the value, and up to 80 characters of surrounding text are kept as evidence. Check digits are not validated.

## What is not extracted

* Personal email addresses (such as `john@` or `j.smith@`) are dropped on sight. They are never stored, counted, or logged.
* Social share buttons, tweet intents, and individual post links are not kept.
* Unlabelled numbers without a nearby registration label are not kept.
* Non-HTML responses, scripts, stylesheets, and pages larger than 2 MB of text are skipped.

## Responsible use

This output is for researching and auditing a site you may ask about, not for bulk mailing.

Automated email collection and outreach are regulated in many jurisdictions, including GDPR and the ePrivacy Directive in the EU, PECR in the UK, CAN-SPAM in the US, and India's DPDP Act. Keep records of where public business details were found, honour opt-out requests, and follow the rules that apply in your region and the recipient's region. Nothing in this document or in ShoutingToad is legal advice.
