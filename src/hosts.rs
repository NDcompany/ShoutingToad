//! Per-host pacing state: enforces `--delay` and 429 back-off per host rather than globally.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use url::Url;

#[derive(Default)]
pub struct HostTable {
    inner: Mutex<HashMap<String, HostState>>,
}

#[derive(Default)]
pub struct HostState {
    pub next: Option<Instant>,
    pub backoff: Duration,
    /// Timeouts in a row; any answer resets it.
    pub timeouts: u32,
}

/// Timeouts in a row after which a host counts as not answering (a link check can cost two: HEAD,
/// then GET).
pub const GIVE_UP_AFTER: u32 = 6;

/// Lower-case host plus `:port` when the URL has an explicit port; empty string when unparseable.
pub fn host_key(url: &str) -> String {
    let Ok(u) = Url::parse(url) else {
        return String::new();
    };
    let Some(host) = u.host_str() else {
        return String::new();
    };
    let host = host.to_ascii_lowercase();
    match u.port() {
        Some(p) => format!("{host}:{p}"),
        None => host,
    }
}

impl HostTable {
    /// Reserve the next request slot for `key` and return how long the caller must sleep.
    pub fn reserve(&self, key: &str, delay: Duration) -> Duration {
        let mut map = self.inner.lock().unwrap();
        let state = map.entry(key.to_string()).or_default();
        let now = Instant::now();
        let slot = state.next.map_or(now, |n| n.max(now));
        state.next = Some(slot + delay.max(state.backoff));
        slot - now
    }

    /// Return the host's next ready time if it is in the future, else `None`.
    pub fn ready_at(&self, key: &str) -> Option<Instant> {
        let map = self.inner.lock().unwrap();
        let now = Instant::now();
        map.get(key).and_then(|s| s.next).filter(|&t| t > now)
    }

    /// Push a host's next ready time out to at least `until` (e.g. on HTTP 429).
    pub fn push_back(&self, key: &str, until: Instant) {
        let mut map = self.inner.lock().unwrap();
        let state = map.entry(key.to_string()).or_default();
        state.next = Some(state.next.map_or(until, |n| n.max(until)));
    }

    /// Count a timeout, or reset the count when the host answered in any way.
    pub fn note(&self, key: &str, timed_out: bool) {
        let mut map = self.inner.lock().unwrap();
        if timed_out {
            map.entry(key.to_string()).or_default().timeouts += 1;
        } else if let Some(s) = map.get_mut(key) {
            s.timeouts = 0;
        }
    }

    /// The host timed out `GIVE_UP_AFTER` times in a row.
    pub fn given_up(&self, key: &str) -> bool {
        let map = self.inner.lock().unwrap();
        map.get(key).is_some_and(|s| s.timeouts >= GIVE_UP_AFTER)
    }

    /// A response that was not a 429: halve the host's back-off, so one 429 does not slow the
    /// rest of a long crawl (gone once it is under 250 ms).
    pub fn ok(&self, key: &str) {
        if let Some(s) = self.inner.lock().unwrap().get_mut(key) {
            s.backoff /= 2;
            if s.backoff < Duration::from_millis(250) {
                s.backoff = Duration::ZERO;
            }
        }
    }

    /// Record a 429 from `key`: double the host's minimum gap between requests (1 s to 10 s) and push `next` by `retry_after`.
    pub fn rate_limited(&self, key: &str, retry_after: Duration) {
        let mut map = self.inner.lock().unwrap();
        let state = map.entry(key.to_string()).or_default();
        state.backoff = (state.backoff * 2).clamp(Duration::from_secs(1), Duration::from_secs(10));
        let until = Instant::now() + retry_after;
        state.next = Some(state.next.map_or(until, |n| n.max(until)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_key_handles_ports_case_and_invalid() {
        assert_eq!(host_key("https://Example.COM/a"), "example.com");
        assert_eq!(host_key("http://127.0.0.1:8080/a"), "127.0.0.1:8080");
        assert_eq!(host_key("http://127.0.0.1:8081/a"), "127.0.0.1:8081");
        assert_eq!(host_key("http://example.com:80/a"), "example.com");
        assert_eq!(host_key("not a url"), "");
    }

    #[test]
    fn gives_up_only_after_timeouts_in_a_row() {
        let t = HostTable::default();
        for _ in 0..GIVE_UP_AFTER - 1 {
            t.note("a", true);
        }
        assert!(!t.given_up("a"));
        t.note("a", false);
        t.note("a", true);
        assert!(!t.given_up("a"), "an answer resets the count");
        for _ in 1..GIVE_UP_AFTER {
            t.note("a", true);
        }
        assert!(t.given_up("a") && !t.given_up("b"));
    }

    #[test]
    fn reserve_ready_at_and_push_back() {
        let t = HostTable::default();
        assert!(t.ready_at("a").is_none());

        let wait1 = t.reserve("a", Duration::from_millis(200));
        assert_eq!(wait1, Duration::ZERO);
        assert!(t.ready_at("a").is_some());
        assert!(t.ready_at("b").is_none());

        let wait2 = t.reserve("a", Duration::from_millis(200));
        assert!(wait2 > Duration::ZERO);

        let future = Instant::now() + Duration::from_secs(5);
        t.push_back("b", future);
        assert!(t.ready_at("b").is_some_and(|at| at >= future));
    }
}
