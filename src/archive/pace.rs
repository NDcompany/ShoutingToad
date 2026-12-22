//! Polite rate limiting and 429 pause coordination for archive.org services.

use crate::archive::ArchiveError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const DEFAULT_PAUSE_FLOOR: Duration = Duration::from_secs(60);
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Outcome reported by [`Pacer::report`] after a finished request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Request was not rate-limited; normal pacing continues.
    Ok,
    /// Server returned HTTP 429; all workers pause for the given duration.
    Paused(Duration),
    /// Third consecutive HTTP 429; callers should stop and save resumable state.
    GiveUp,
}

struct State {
    per_minute: u32,
    active_readers: usize,
    next_allowed: Option<Instant>,
    paused_until: Option<Instant>,
    consecutive_429: u32,
}

/// Shared rate limiter and concurrency gate for one archive service.
pub struct Pacer {
    name: &'static str,
    pause_floor: Duration,
    max_readers: usize,
    state: Mutex<State>,
    cv: Condvar,
}

/// Guard holding one active reader slot on a [`Pacer`]. Releases the slot on drop.
pub struct Slot<'a> {
    pacer: &'a Pacer,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut state = self.pacer.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active_readers = state.active_readers.saturating_sub(1);
        self.pacer.cv.notify_all();
    }
}

impl Pacer {
    /// Create a pacer for `name` starting at `per_minute` requests per minute,
    /// clamped between `1` and `ceiling`.
    pub fn new(name: &'static str, per_minute: u32, ceiling: u32) -> Pacer {
        let cap = ceiling.max(1);
        let rate = per_minute.clamp(1, cap);
        Pacer {
            name,
            pause_floor: DEFAULT_PAUSE_FLOOR,
            max_readers: 1,
            state: Mutex::new(State {
                per_minute: rate,
                active_readers: 0,
                next_allowed: None,
                paused_until: None,
                consecutive_429: 0,
            }),
            cv: Condvar::new(),
        }
    }

    /// Test hook and tuning: set the shortest pause after a 429 (default 60 s).
    pub fn with_pause_floor(mut self, floor: Duration) -> Pacer {
        self.pause_floor = floor;
        self
    }

    /// Readers allowed at once (default 1, clamped to 1..=2).
    pub fn with_readers(mut self, n: usize) -> Pacer {
        self.max_readers = n.clamp(1, 2);
        self
    }

    /// Service name passed to [`Pacer::new`].
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Current allowed rate in requests per minute (may be halved after a 429).
    pub fn per_minute(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .per_minute
    }

    /// Block until a reader slot is free, no global pause is running, and the
    /// rate allows one more request. Returns a guard that releases the slot on drop.
    ///
    /// Returns [`ArchiveError::Stopped`] when `stop` becomes true (checked at
    /// least every 200 ms while waiting).
    pub fn acquire(&self, stop: &AtomicBool) -> Result<Slot<'_>, ArchiveError> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(ArchiveError::Stopped);
            }
            if state.active_readers >= self.max_readers {
                let (guard, _) = self
                    .cv
                    .wait_timeout(state, STOP_POLL_INTERVAL)
                    .unwrap_or_else(|e| e.into_inner());
                state = guard;
                continue;
            }
            let now = Instant::now();
            let mut wait_until: Option<Instant> = None;
            if let Some(p) = state.paused_until {
                if p > now {
                    wait_until = Some(p);
                } else {
                    state.paused_until = None;
                }
            }
            if let Some(n) = state.next_allowed {
                if n > now {
                    wait_until = Some(wait_until.map_or(n, |w| w.max(n)));
                }
            }
            if let Some(until) = wait_until {
                let slice = until.saturating_duration_since(now).min(STOP_POLL_INTERVAL);
                let (guard, _) = self
                    .cv
                    .wait_timeout(state, slice)
                    .unwrap_or_else(|e| e.into_inner());
                state = guard;
                continue;
            }
            let gap = Duration::from_secs_f64(60.0 / f64::from(state.per_minute.max(1)));
            state.active_readers += 1;
            state.next_allowed = Some(now + gap);
            return Ok(Slot { pacer: self });
        }
    }

    /// Report the HTTP status of a finished request.
    ///
    /// On 429: starts a global pause of `max(retry_after, pause_floor)`, halves the
    /// rate (never below 1 per minute), and counts consecutive 429s. A third
    /// consecutive 429 returns [`Verdict::GiveUp`]. Any other status resets the
    /// consecutive count while keeping the halved rate for the rest of the run.
    pub fn report(&self, status: u16, retry_after: Option<u64>) -> Verdict {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if status == 429 {
            state.consecutive_429 += 1;
            state.per_minute = (state.per_minute / 2).max(1);
            let ra = retry_after
                .map(Duration::from_secs)
                .unwrap_or(Duration::ZERO);
            let pause = ra.max(self.pause_floor);
            let until = Instant::now() + pause;
            state.paused_until = Some(state.paused_until.map_or(until, |p| p.max(until)));
            self.cv.notify_all();
            if state.consecutive_429 >= 3 {
                Verdict::GiveUp
            } else {
                Verdict::Paused(pause)
            }
        } else {
            state.consecutive_429 = 0;
            Verdict::Ok
        }
    }

    /// Time remaining in an active global pause, for pacing display.
    pub fn paused_for(&self) -> Option<Duration> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let until = state.paused_until?;
        let now = Instant::now();
        if until > now {
            Some(until - now)
        } else {
            state.paused_until = None;
            None
        }
    }
}

/// Shared pacers for Wayback CDX queries and raw capture fetches.
pub struct ArchivePacers {
    /// Pacer for CDX index queries (default 20/min, ceiling 40).
    pub cdx: Arc<Pacer>,
    /// Pacer for raw capture fetches (default 60/min, ceiling 240).
    pub captures: Arc<Pacer>,
}

fn env_pause_floor() -> Duration {
    std::env::var("SHOUTINGTOAD_ARCHIVE_PAUSE_MS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_PAUSE_FLOOR)
}

impl Default for ArchivePacers {
    /// Default pacers: CDX at 20 req/min (ceiling 40) and captures at 60 req/min
    /// (ceiling 240). Reads `SHOUTINGTOAD_ARCHIVE_PAUSE_MS` (for tests only) to
    /// override the 60 s 429 pause floor.
    fn default() -> Self {
        Self::with_rates(20, 60)
    }
}

impl ArchivePacers {
    /// Create pacers with custom CDX and capture rates per minute, clamped to
    /// their respective ceilings (40 and 240) and a minimum of 1.
    pub fn with_rates(cdx: u32, captures: u32) -> Self {
        let floor = env_pause_floor();
        Self {
            cdx: Arc::new(Pacer::new("cdx", cdx, 40).with_pause_floor(floor)),
            captures: Arc::new(Pacer::new("captures", captures, 240).with_pause_floor(floor)),
        }
    }

    /// Set the number of concurrent capture readers allowed (clamped to `1..=2`).
    pub fn with_capture_readers(mut self, readers: usize) -> Self {
        let rate = self.captures.per_minute();
        let floor = env_pause_floor();
        self.captures = Arc::new(
            Pacer::new("captures", rate, 240)
                .with_pause_floor(floor)
                .with_readers(readers),
        );
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;

    #[test]
    fn rate_spreads_requests() {
        let pacer = Pacer::new("test", 600, 1000);
        let stop = AtomicBool::new(false);
        let t0 = Instant::now();
        for _ in 0..3 {
            let slot = pacer.acquire(&stop).unwrap();
            drop(slot);
        }
        let elapsed = t0.elapsed();
        assert!(
            elapsed >= Duration::from_millis(180),
            "3 acquires at 600/min took only {elapsed:?}"
        );
    }

    #[test]
    fn second_reader_waits() {
        let pacer = Arc::new(Pacer::new("test", 6000, 6000));
        let stop = Arc::new(AtomicBool::new(false));
        let first = pacer.acquire(&stop).unwrap();

        let (tx, rx) = mpsc::channel();
        let p2 = pacer.clone();
        let s2 = stop.clone();
        let h = thread::spawn(move || {
            let _second = p2.acquire(&s2).unwrap();
            tx.send(()).unwrap();
        });

        assert!(
            rx.recv_timeout(Duration::from_millis(120)).is_err(),
            "second reader acquired slot while first was still held"
        );
        drop(first);
        rx.recv_timeout(Duration::from_secs(2))
            .expect("second reader should acquire slot once first drops");
        h.join().unwrap();
    }

    #[test]
    fn three_429s_give_up() {
        let pacer = Pacer::new("test", 20, 40).with_pause_floor(Duration::from_millis(10));
        assert!(matches!(pacer.report(429, None), Verdict::Paused(_)));
        assert!(matches!(pacer.report(429, None), Verdict::Paused(_)));
        assert_eq!(pacer.report(200, None), Verdict::Ok);
        assert!(matches!(pacer.report(429, None), Verdict::Paused(_)));
        assert!(matches!(pacer.report(429, None), Verdict::Paused(_)));
        assert_eq!(pacer.report(429, None), Verdict::GiveUp);
    }

    #[test]
    fn rate_halves_after_429() {
        let pacer = Pacer::new("test", 20, 40).with_pause_floor(Duration::from_millis(10));
        assert_eq!(pacer.per_minute(), 20);
        assert!(matches!(pacer.report(429, None), Verdict::Paused(_)));
        assert_eq!(pacer.per_minute(), 10);
        assert_eq!(pacer.report(200, None), Verdict::Ok);
        assert_eq!(pacer.per_minute(), 10);
        assert!(matches!(pacer.report(429, None), Verdict::Paused(_)));
        assert_eq!(pacer.per_minute(), 5);
    }

    #[test]
    fn stop_flag_ends_the_wait() {
        let pacer = Arc::new(Pacer::new("test", 20, 40).with_pause_floor(Duration::from_secs(30)));
        assert!(matches!(pacer.report(429, None), Verdict::Paused(_)));
        let stop = Arc::new(AtomicBool::new(false));

        let s2 = stop.clone();
        let h = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            s2.store(true, Ordering::Relaxed);
        });

        let t0 = Instant::now();
        let res = pacer.acquire(&stop);
        assert!(matches!(res, Err(ArchiveError::Stopped)));
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "acquire waited too long after stop: {:?}",
            t0.elapsed()
        );
        h.join().unwrap();
    }
}
