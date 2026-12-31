//! What the login port gives to anybody who reaches it: so many connections at
//! once, so many messages a second on each, so many lines in the journal.
//!
//! None of it asks who somebody is; a stranger comes this far before any
//! password. Until 2026-12-31 there were no such limits, and one person could
//! use up what the whole server had: every file handle the process may open,
//! which the database needs one of for every save; the disk, with a journal
//! line a message; and the database's one writer, with a write a message.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

// ── Connections ──────────────────────────────────────────────────────────────

/// The most connections open at once, whatever the process may have open.
const MOST_OPEN: usize = 4096;

/// The longest message read, in bytes. An honest one is under a thousand; a
/// password that is too long is told so far beyond that.
pub(super) const MOST_IN_A_MESSAGE: usize = 64 * 1024;

/// How long the port waits after a connection could not be taken. It is the
/// process that has run out of something then, and asking again at once spun a
/// thread and wrote a line each time round.
const AFTER_A_FAILED_ACCEPT: Duration = Duration::from_millis(100);

/// The connections the login port has open.
pub(super) struct Open(Arc<Semaphore>);

impl Open {
    /// As many as leave half of what the process may have open for everything
    /// else: the world's own socket, and the files of the database.
    pub(super) fn half_of_what_may_be() -> Self {
        let handles = std::fs::read_to_string("/proc/self/limits")
            .ok()
            .and_then(|limits| most_handles(&limits));
        Self::so_many(handles.map_or(MOST_OPEN, |handles| (handles / 2).min(MOST_OPEN)))
    }

    pub(super) fn so_many(most: usize) -> Self {
        tracing::info!(most_connections = most, "auth connections open at once");
        Self(Arc::new(Semaphore::new(most)))
    }

    /// A place for one more connection, held for as long as what this answers
    /// is; none when they are all taken.
    pub(super) fn take(&self) -> Option<OwnedSemaphorePermit> {
        let place = self.0.clone().try_acquire_owned().ok();
        if place.is_none() {
            static FULL: LineBudget = LineBudget::new();
            if let Some(unwritten_before) = FULL.line() {
                tracing::warn!(
                    unwritten_before,
                    "auth connection closed: as many are open as may be"
                );
            }
        }
        place
    }
}

/// How many files a process may have open, out of Linux's `/proc/self/limits`:
/// the soft limit, which is the one that holds.
fn most_handles(limits: &str) -> Option<usize> {
    let row = limits.lines().find(|l| l.starts_with("Max open files"))?;
    row.split_whitespace().nth(3)?.parse().ok()
}

/// A connection could not be taken: says so, and waits a moment.
pub(super) async fn accept_failed(error: &std::io::Error) {
    static FAILED: LineBudget = LineBudget::new();
    if let Some(unwritten_before) = FAILED.line() {
        tracing::warn!(%error, unwritten_before, "accept failed");
    }
    tokio::time::sleep(AFTER_A_FAILED_ACCEPT).await;
}

// ── Messages ─────────────────────────────────────────────────────────────────

/// How fast one connection's messages are seen to: twenty at once, and then two
/// a second. What comes faster waits where it is, in the socket. Somebody at
/// the launcher sends one for each button they press.
pub(super) struct Pace {
    /// Each message seen to takes `EACH` of this connection's time, and this is
    /// how far it has come.
    spent_until: Instant,
}

impl Pace {
    const EACH: Duration = Duration::from_millis(500);
    const AT_ONCE: u32 = 20;

    pub(super) fn new(now: Instant) -> Self {
        Self { spent_until: now }
    }

    /// How long the message that came `now` waits before it is seen to.
    pub(super) fn wait(&mut self, now: Instant) -> Duration {
        self.spent_until = self.spent_until.max(now) + Self::EACH;
        self.spent_until
            .saturating_duration_since(now + Self::EACH * Self::AT_ONCE)
    }
}

// ── The journal ──────────────────────────────────────────────────────────────

/// How many lines of one kind are written in a `LINE_WINDOW`. Past them each is
/// only counted, and the next one written says how many were.
const LINES: u32 = 10;
const LINE_WINDOW: Duration = Duration::from_secs(60);

/// The budget for one kind of journal line that a stranger can bring about:
/// one for the whole service, not one for each address, so that more addresses
/// buy no more lines.
pub(super) struct LineBudget(Mutex<Written>);

struct Written {
    since: Option<Instant>,
    lines: u32,
    unwritten: u32,
}

impl LineBudget {
    pub(super) const fn new() -> Self {
        Self(Mutex::new(Written {
            since: None,
            lines: 0,
            unwritten: 0,
        }))
    }

    /// Whether the line is written: how many like it were not, since the last
    /// one that was.
    pub(super) fn line(&self) -> Option<u32> {
        self.line_at(Instant::now())
    }

    fn line_at(&self, now: Instant) -> Option<u32> {
        // A poisoned lock still holds a usable count.
        let mut w = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let over = w
            .since
            .is_none_or(|since| now.saturating_duration_since(since) >= LINE_WINDOW);
        if over {
            w.since = Some(now);
            w.lines = 0;
        }
        if w.lines >= LINES {
            w.unwritten = w.unwritten.saturating_add(1);
            return None;
        }
        w.lines += 1;
        Some(std::mem::take(&mut w.unwritten))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A flood writes a bounded number of lines: the window's, then nothing
    /// until it is over, and the first one after that says how many were not.
    #[test]
    fn lines_are_bounded_and_the_unwritten_are_counted() {
        let budget = LineBudget::new();
        let t = Instant::now();
        for _ in 0..LINES {
            assert_eq!(budget.line_at(t), Some(0), "the window's are written");
        }
        for _ in 0..3 {
            assert_eq!(budget.line_at(t), None, "past them nothing is");
        }
        let almost = t + LINE_WINDOW - Duration::from_millis(1);
        assert_eq!(budget.line_at(almost), None, "the window is not over");
        let next = t + LINE_WINDOW;
        assert_eq!(budget.line_at(next), Some(4), "the four that were not");
        assert_eq!(budget.line_at(next), Some(0), "and the count starts again");
    }

    /// Twenty at once and two a second, however long it goes on; and somebody
    /// who presses buttons never waits.
    #[test]
    fn a_connection_is_answered_so_many_times_a_second() {
        let start = Instant::now();
        let mut pace = Pace::new(start);
        let mut now = start;
        for sent in 1..=200 {
            now += pace.wait(now);
            let most = Pace::AT_ONCE + 2 * (now - start).as_secs() as u32 + 1;
            assert!(sent <= most, "{sent} after {:?}", now - start);
        }
        assert_eq!(now - start, Pace::EACH * (200 - Pace::AT_ONCE));

        let mut pace = Pace::new(start);
        for pressed in 0..300 {
            let now = start + Pace::EACH * pressed;
            assert_eq!(pace.wait(now), Duration::ZERO, "button {pressed}");
        }
        // An hour's quiet is worth twenty messages, not an hour's.
        let later = start + Duration::from_secs(3600);
        let free = std::iter::repeat_with(|| pace.wait(later))
            .take_while(|w| w.is_zero())
            .count();
        assert_eq!(free, Pace::AT_ONCE as usize);
    }

    #[test]
    fn the_handles_a_process_may_have_are_read_off_linuxs_own_table() {
        let table = "Limit                     Soft Limit           Hard Limit           Units     \n\
                     Max processes             95849                95849                processes \n\
                     Max open files            1024                 524288               files     \n";
        assert_eq!(most_handles(table), Some(1024));
        assert_eq!(
            most_handles("Max open files unlimited unlimited files"),
            None
        );
        assert_eq!(most_handles("no such table"), None);
    }

    #[test]
    fn a_place_is_free_again_when_its_connection_ends() {
        let open = Open::so_many(2);
        let (first, second) = (open.take(), open.take());
        assert!(first.is_some() && second.is_some());
        assert!(open.take().is_none(), "both are taken");
        drop(first);
        assert!(open.take().is_some());
        let of_this_process = Open::half_of_what_may_be();
        assert!(of_this_process.take().is_some(), "the real port has some");
    }
}
