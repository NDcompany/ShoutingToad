//! Yearly summary of Wayback Machine CDX captures per URL.

use crate::archive::cdx::Capture;
use chrono::NaiveDate;
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// One URL's Wayback Machine capture summary for a single calendar year.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRow {
    /// Original URL as reported in the CDX index.
    pub original: String,
    /// Four-digit calendar year of this group.
    pub year: u16,
    /// Total number of captures recorded for `original` in `year`.
    pub captures: usize,
    /// Earliest capture timestamp in `year` (14-digit `YYYYMMDDhhmmss`).
    pub first: String,
    /// Latest capture timestamp in `year` (14-digit `YYYYMMDDhhmmss`).
    pub last: String,
    /// Space-separated `status:count` pairs in ascending status order, with revisits named `revisit`.
    pub statuses: String,
    /// Number of captures in `year` whose digest differs from the previous capture of `original` in time order.
    pub changes: usize,
    /// Timestamp of the capture nearest 1 July 00:00:00 of `year` (ties go to the earlier capture).
    pub nearest_timestamp: String,
    /// HTTP status code of that nearest capture, or `None` for a revisit.
    pub nearest_status: Option<u16>,
    /// Content digest of that nearest capture.
    pub nearest_digest: String,
    /// Raw `id_` Wayback playback URL of that nearest capture.
    pub archive_url: String,
}

/// Summarise CDX captures into one [`HistoryRow`] per URL and year.
///
/// Accepts captures in any order and returns rows sorted by `original`, then
/// `year`. Digest changes are tracked continuously in time order across year
/// boundaries for each URL (the very first capture of a URL counts as `0`
/// changes). Rows with malformed timestamps lacking a 4-digit year are skipped.
pub fn summarise(rows: &[Capture]) -> Vec<HistoryRow> {
    if rows.is_empty() {
        return Vec::new();
    }

    let mut by_url: BTreeMap<&str, Vec<(u16, &Capture)>> = BTreeMap::new();
    for cap in rows {
        let Some(year) = parse_year(&cap.timestamp) else {
            continue;
        };
        by_url
            .entry(cap.original.as_str())
            .or_default()
            .push((year, cap));
    }

    let mut out = Vec::new();
    for (original, mut caps) in by_url {
        caps.sort_by(|a, b| {
            (a.0, a.1.timestamp.as_str(), a.1.status, a.1.digest.as_str()).cmp(&(
                b.0,
                b.1.timestamp.as_str(),
                b.1.status,
                b.1.digest.as_str(),
            ))
        });

        let mut prev_digest: Option<&str> = None;
        let mut i = 0usize;
        while i < caps.len() {
            let year = caps[i].0;
            let start = i;
            while i < caps.len() && caps[i].0 == year {
                i += 1;
            }
            let group = &caps[start..i];
            let first = group[0].1.timestamp.clone();
            let last = group[group.len() - 1].1.timestamp.clone();

            let mut status_counts: BTreeMap<u16, usize> = BTreeMap::new();
            let mut revisits = 0usize;
            let mut changes = 0usize;
            let mut best = group[0].1;
            let mut best_dist = distance_to_july_first(year, &best.timestamp);

            for &(_, cap) in group {
                match cap.status {
                    Some(code) => *status_counts.entry(code).or_insert(0) += 1,
                    None => revisits += 1,
                }
                match prev_digest {
                    None => prev_digest = Some(cap.digest.as_str()),
                    Some(prev) => {
                        if cap.digest.as_str() != prev {
                            changes += 1;
                            prev_digest = Some(cap.digest.as_str());
                        }
                    }
                }
                let dist = distance_to_july_first(year, &cap.timestamp);
                if dist < best_dist {
                    best = cap;
                    best_dist = dist;
                }
            }

            out.push(HistoryRow {
                original: original.to_string(),
                year,
                captures: group.len(),
                first,
                last,
                statuses: format_statuses(&status_counts, revisits),
                changes,
                nearest_timestamp: best.timestamp.clone(),
                nearest_status: best.status,
                nearest_digest: best.digest.clone(),
                archive_url: best.raw_url(),
            });
        }
    }

    out
}

fn parse_year(ts: &str) -> Option<u16> {
    let prefix = ts.get(..4)?;
    if !prefix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    prefix.parse::<u16>().ok()
}

fn parse_two_digits(s: &str) -> Option<u32> {
    if s.len() != 2 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

fn distance_to_july_first(year: u16, ts: &str) -> u64 {
    let Some(target) =
        NaiveDate::from_ymd_opt(i32::from(year), 7, 1).and_then(|d| d.and_hms_opt(0, 0, 0))
    else {
        return u64::MAX;
    };
    if !matches!(ts.len(), 4 | 6 | 8 | 10 | 12 | 14) {
        return u64::MAX;
    }
    let Some(y) = parse_year(ts) else {
        return u64::MAX;
    };
    let m = if ts.len() >= 6 {
        let Some(v) = parse_two_digits(&ts[4..6]) else {
            return u64::MAX;
        };
        v
    } else {
        1
    };
    let d = if ts.len() >= 8 {
        let Some(v) = parse_two_digits(&ts[6..8]) else {
            return u64::MAX;
        };
        v
    } else {
        1
    };
    let hh = if ts.len() >= 10 {
        let Some(v) = parse_two_digits(&ts[8..10]) else {
            return u64::MAX;
        };
        v
    } else {
        0
    };
    let mm = if ts.len() >= 12 {
        let Some(v) = parse_two_digits(&ts[10..12]) else {
            return u64::MAX;
        };
        v
    } else {
        0
    };
    let ss = if ts.len() >= 14 {
        let Some(v) = parse_two_digits(&ts[12..14]) else {
            return u64::MAX;
        };
        v
    } else {
        0
    };
    let Some(dt) =
        NaiveDate::from_ymd_opt(i32::from(y), m, d).and_then(|date| date.and_hms_opt(hh, mm, ss))
    else {
        return u64::MAX;
    };
    (dt - target).num_seconds().unsigned_abs()
}

fn format_statuses(counts: &BTreeMap<u16, usize>, revisits: usize) -> String {
    let mut out = String::new();
    for (code, count) in counts {
        if !out.is_empty() {
            out.push(' ');
        }
        let _ = write!(out, "{code}:{count}");
    }
    if revisits > 0 {
        if !out.is_empty() {
            out.push(' ');
        }
        let _ = write!(out, "revisit:{revisits}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(ts: &str, orig: &str, status: Option<u16>, digest: &str) -> Capture {
        Capture {
            urlkey: orig.to_string(),
            timestamp: ts.to_string(),
            original: orig.to_string(),
            mimetype: "text/html".to_string(),
            status,
            digest: digest.to_string(),
            length: Some(100),
        }
    }

    #[test]
    fn empty_input_is_empty() {
        assert!(summarise(&[]).is_empty());
    }

    #[test]
    fn groups_by_url_and_year() {
        let rows = vec![
            cap("20210501000000", "https://example.com/b", Some(200), "D1"),
            cap("20200301000000", "https://example.com/a", Some(200), "D2"),
            cap("20191201000000", "https://example.com/a", Some(200), "D1"),
            cap("20200901000000", "https://example.com/a", Some(200), "D2"),
            cap("20190201000000", "https://example.com/a", Some(200), "D1"),
        ];
        let got = summarise(&rows);
        assert_eq!(got.len(), 3);

        assert_eq!(got[0].original, "https://example.com/a");
        assert_eq!(got[0].year, 2019);
        assert_eq!(got[0].captures, 2);
        assert_eq!(got[0].first, "20190201000000");
        assert_eq!(got[0].last, "20191201000000");

        assert_eq!(got[1].original, "https://example.com/a");
        assert_eq!(got[1].year, 2020);
        assert_eq!(got[1].captures, 2);
        assert_eq!(got[1].first, "20200301000000");
        assert_eq!(got[1].last, "20200901000000");

        assert_eq!(got[2].original, "https://example.com/b");
        assert_eq!(got[2].year, 2021);
        assert_eq!(got[2].captures, 1);
    }

    #[test]
    fn counts_changes_by_digest() {
        let rows = vec![
            cap("20200401000000", "https://example.com/", Some(200), "D2"),
            cap("20200101000000", "https://example.com/", Some(200), "D1"),
            cap("20200301000000", "https://example.com/", Some(200), "D2"),
            cap("20200201000000", "https://example.com/", Some(200), "D1"),
            cap("20200501000000", "https://example.com/", Some(200), "D1"),
        ];
        let got = summarise(&rows);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].captures, 5);
        assert_eq!(got[0].changes, 2);
    }

    #[test]
    fn year_boundary_change() {
        let rows = vec![
            // URL 1: first capture of 2020 has same digest as last of 2019 (no boundary change).
            cap(
                "20190101000000",
                "https://example.com/same",
                Some(200),
                "D1",
            ),
            cap(
                "20191201000000",
                "https://example.com/same",
                Some(200),
                "D2",
            ),
            cap(
                "20200201000000",
                "https://example.com/same",
                Some(200),
                "D2",
            ),
            cap(
                "20200601000000",
                "https://example.com/same",
                Some(200),
                "D3",
            ),
            // URL 2: first capture of 2020 differs from last of 2019 (boundary counts as change).
            cap(
                "20190101000000",
                "https://example.com/diff",
                Some(200),
                "A1",
            ),
            cap(
                "20200201000000",
                "https://example.com/diff",
                Some(200),
                "A2",
            ),
        ];
        let got = summarise(&rows);
        assert_eq!(got.len(), 4);

        assert_eq!(got[0].original, "https://example.com/diff");
        assert_eq!(got[0].year, 2019);
        assert_eq!(got[0].changes, 0);

        assert_eq!(got[1].original, "https://example.com/diff");
        assert_eq!(got[1].year, 2020);
        assert_eq!(got[1].changes, 1);

        assert_eq!(got[2].original, "https://example.com/same");
        assert_eq!(got[2].year, 2019);
        assert_eq!(got[2].changes, 1);

        assert_eq!(got[3].original, "https://example.com/same");
        assert_eq!(got[3].year, 2020);
        assert_eq!(got[3].changes, 1);
    }

    #[test]
    fn nearest_to_july_first() {
        let rows = vec![
            cap("20191231000000", "https://example.com/", Some(200), "D4"),
            cap("20190710000000", "https://example.com/", Some(200), "D3"),
            cap("20190625000000", "https://example.com/", Some(301), "D2"),
            cap("20190101000000", "https://example.com/", Some(200), "D1"),
        ];
        let got = summarise(&rows);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].nearest_timestamp, "20190625000000");
        assert_eq!(got[0].nearest_status, Some(301));
        assert_eq!(got[0].nearest_digest, "D2");
        assert!(got[0]
            .archive_url
            .ends_with("/web/20190625000000id_/https://example.com/"));

        // Exact tie (12 hours before vs 12 hours after 2019-07-01 00:00:00): earlier wins.
        let tie = vec![
            cap(
                "20190701120000",
                "https://example.com/tie",
                Some(200),
                "AFTER",
            ),
            cap(
                "20190630120000",
                "https://example.com/tie",
                Some(200),
                "BEFORE",
            ),
        ];
        let got_tie = summarise(&tie);
        assert_eq!(got_tie.len(), 1);
        assert_eq!(got_tie[0].nearest_timestamp, "20190630120000");
        assert_eq!(got_tie[0].nearest_digest, "BEFORE");
    }

    #[test]
    fn statuses_are_counted_and_revisits_named() {
        let rows = vec![
            cap("20220101000000", "https://example.com/", Some(301), "D1"),
            cap("20220201000000", "https://example.com/", Some(200), "D2"),
            cap("20220301000000", "https://example.com/", None, "D2"),
            cap("20220401000000", "https://example.com/", Some(200), "D2"),
            cap("20220501000000", "https://example.com/", None, "D2"),
            cap("20220601000000", "https://example.com/", Some(404), "D3"),
        ];
        let got = summarise(&rows);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].statuses, "200:2 301:1 404:1 revisit:2");
    }
}
