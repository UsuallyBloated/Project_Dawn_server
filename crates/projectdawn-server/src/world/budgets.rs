//! What one client may have the world do, and how fast.
//!
//! Every message costs somebody something: the tick that carries it out, the
//! database or the books it is written in, the other players who are told of
//! it, the journal. Until 2026-12-31 everything a client had waiting was
//! carried out in one tick, up to sixty-five thousand messages of it, and one
//! modified client could put so much on everybody else's channel that the
//! network library cut them all off.
//!
//! Two limits, for two kinds of trouble:
//!
//! 1. **So many messages a tick, and so many a second** (`Allowance::due`).
//!    What is over waits its turn in the network library's keeping: nothing is
//!    lost or out of order, and an honest client's is seen to a tick or two
//!    later. Somebody who goes on sending faster than this fills what the
//!    library keeps for them and is disconnected by it, alone
//!    (`tick/intake.rs`).
//! 2. **So many of the kinds that cost others more** (`IntentClass`). What is
//!    over is dropped, and the player told where an honest one could come to it
//!    (`over_budget_line`). What is written in the database waits its turn
//!    besides: `BOOKS_PER_TICK` of them a tick.
//!
//! A quit and a login are no way to fresh ones (`tick/account_ledger.rs`).
//!
//! Everything the game itself sends comes from a click or a key, but for a few
//! things that send a handful at once: Stack All (one move for each pair of
//! stacks, forty at the most), a chat macro (five lines), a GM's Test Panel
//! (thirty-four gifts), and a coin field dragged in the trade window, which
//! sent one offer a drawn frame until 2026-12-31. The numbers are several times
//! those.

use std::time::Instant;

/// A budget that time refills: what may be spent at once, and how much comes
/// back in a second.
#[derive(Debug, Clone, Copy)]
struct Budget {
    burst: f32,
    per_sec: f32,
}

/// Messages of every kind but Moves, which the world reads the last few of
/// (`tick/intake.rs`). A fighter with two weapons, a pet and a finger on every
/// key sends some fifteen a second.
const MESSAGES: Budget = Budget {
    burst: 160.0,
    per_sec: 40.0,
};

/// The most messages of one client carried out in one tick.
pub const MESSAGES_PER_TICK: usize = 16;

/// The most of them that are written down (`IntentClass::Books`). A write is a
/// few milliseconds in the middle of everybody's tick, so a burst of them is
/// spread out: the next one, and all that was sent after it, waits for the next
/// tick (`tick/intake.rs`). Nobody clicks twice in one.
pub const BOOKS_PER_TICK: usize = 2;

/// The kinds of message that have a budget of their own
/// (`handlers::intent_class` says which is which).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntentClass {
    /// Things moved about in one's own bags, and in the trade window.
    Inventory,
    /// What is written down each time: in the database in the middle of the
    /// tick, or as a row in the books of items and coin.
    Books,
    /// What other players are shown, or the journal is told.
    Cosmetic,
    /// What is said to other players who have not asked: chat, an invitation,
    /// an offer to trade.
    Speech,
}

impl IntentClass {
    const ALL: [IntentClass; 4] = [
        IntentClass::Inventory,
        IntentClass::Books,
        IntentClass::Cosmetic,
        IntentClass::Speech,
    ];

    const fn budget(self) -> Budget {
        let (burst, per_sec) = match self {
            IntentClass::Inventory => (128.0, 16.0),
            IntentClass::Books => (40.0, 4.0),
            IntentClass::Cosmetic => (40.0, 20.0),
            IntentClass::Speech => (20.0, 2.0),
        };
        Budget { burst, per_sec }
    }

    /// What a player whose intents were dropped is told, where an honest one
    /// could come to it or be left with a wrong view: the game moves an item
    /// on the screen before the server has answered.
    pub const fn over_budget_line(self) -> Option<&'static str> {
        match self {
            IntentClass::Inventory | IntentClass::Books => Some(
                "That was too much at once, and some of it was not done. If your bags look wrong, log out and back in.",
            ),
            IntentClass::Speech => {
                Some("You are talking too fast. Some of what you said was not heard.")
            }
            IntentClass::Cosmetic => None,
        }
    }
}

/// What is left of a budget, and when it was last counted.
#[derive(Debug, Clone, Copy)]
struct Bucket {
    left: f32,
    counted: Instant,
}

impl Bucket {
    fn full(budget: Budget, now: Instant) -> Self {
        Self {
            left: budget.burst,
            counted: now,
        }
    }

    /// Adds what time has brought back since it was last counted.
    fn refill(&mut self, budget: Budget, now: Instant) {
        let gone = now.saturating_duration_since(self.counted).as_secs_f32();
        self.left = (self.left + gone * budget.per_sec).min(budget.burst);
        self.counted = now;
    }

    fn take(&mut self) -> bool {
        if self.left < 1.0 {
            return false;
        }
        self.left -= 1.0;
        true
    }
}

/// Counts what a client can bring about as fast as it can send, for a line
/// about it once a second at the most.
#[derive(Debug, Clone, Copy, Default)]
pub struct OnceASecond {
    count: u32,
    told: Option<Instant>,
}

impl OnceASecond {
    fn one(&mut self) {
        self.count = self.count.saturating_add(1);
    }

    /// How many there have been since this last answered, if there were any
    /// and that is a second ago.
    fn due(&mut self, now: Instant) -> Option<u32> {
        let due = self
            .told
            .is_none_or(|t| now.saturating_duration_since(t).as_secs_f32() >= 1.0);
        if self.count == 0 || !due {
            return None;
        }
        self.told = Some(now);
        Some(std::mem::take(&mut self.count))
    }

    /// One more; how many of them the line that is due speaks for.
    pub fn one_more(&mut self, now: Instant) -> Option<u32> {
        self.one();
        self.due(now)
    }
}

/// What one connection has left of each budget.
#[derive(Debug, Clone)]
pub struct Allowance {
    messages: Bucket,
    classes: [Bucket; IntentClass::ALL.len()],
    dropped: [OnceASecond; IntentClass::ALL.len()],
}

impl Allowance {
    pub fn new(now: Instant) -> Self {
        Self {
            messages: Bucket::full(MESSAGES, now),
            classes: IntentClass::ALL.map(|class| Bucket::full(class.budget(), now)),
            dropped: Default::default(),
        }
    }

    /// How many of the messages this client has waiting are carried out in
    /// this tick.
    pub fn due(&mut self, now: Instant) -> usize {
        self.messages.refill(MESSAGES, now);
        (self.messages.left as usize).min(MESSAGES_PER_TICK)
    }

    /// One of those has been read.
    pub fn read_one(&mut self) {
        self.messages.take();
    }

    /// Whether an intent of `class` is within its budget, which it then uses
    /// one of; if not, it is counted as dropped.
    pub fn take(&mut self, class: IntentClass, now: Instant) -> bool {
        let bucket = &mut self.classes[class as usize];
        bucket.refill(class.budget(), now);
        let within = bucket.take();
        if !within {
            self.dropped[class as usize].one();
        }
        within
    }

    /// How many intents of `class` have been dropped since this last answered
    /// for it, once a second at the most.
    pub fn drop_report(&mut self, class: IntentClass, now: Instant) -> Option<u32> {
        self.dropped[class as usize].due(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Each class has a budget of its own: a flood of one leaves the others
    /// whole, the burst is the ceiling, and time brings it back at its rate.
    #[test]
    fn a_class_has_its_burst_and_then_its_rate() {
        for class in IntentClass::ALL {
            let t0 = Instant::now();
            let mut a = Allowance::new(t0);
            let Budget { burst, per_sec } = class.budget();
            for i in 0..burst as u32 {
                assert!(a.take(class, t0), "{class:?} {i}");
            }
            assert!(!a.take(class, t0), "{class:?}: the burst is the ceiling");
            for other in IntentClass::ALL.into_iter().filter(|c| *c != class) {
                assert!(a.take(other, t0), "{other:?} after a flood of {class:?}");
            }
            let t1 = t0 + Duration::from_secs(1);
            for i in 0..per_sec as u32 {
                assert!(a.take(class, t1), "{class:?} brought back {i}");
            }
            assert!(!a.take(class, t1), "{class:?}: and no more than that");
            // An hour brings back the burst, not an hour's worth.
            let t2 = t1 + Duration::from_secs(3600);
            let back = std::iter::repeat_with(|| a.take(class, t2))
                .take_while(|within| *within)
                .count();
            assert_eq!(back, burst as usize, "{class:?}");
        }
    }

    /// What the game sends at once fits: Stack All over every bag, four macros
    /// one after another, a corpse emptied a click at a time.
    #[test]
    fn what_the_game_sends_at_once_is_within_budget() {
        let t = Instant::now();
        let mut a = Allowance::new(t);
        for _ in 0..40 {
            assert!(a.take(IntentClass::Inventory, t), "Stack All");
        }
        for _ in 0..4 * 5 {
            assert!(a.take(IntentClass::Speech, t), "a chat macro");
        }
        for i in 0..60 {
            let click = t + Duration::from_millis(250) * i;
            assert!(a.take(IntentClass::Books, click), "click {i}");
        }
    }

    /// So many a tick; over a minute of sending all it can, so many a second.
    #[test]
    fn a_flood_is_carried_out_at_the_worlds_pace() {
        let t0 = Instant::now();
        let mut a = Allowance::new(t0);
        assert_eq!(a.due(t0), MESSAGES_PER_TICK);
        let mut read = 0;
        for tick in 0..20 * 60 {
            let now = t0 + Duration::from_millis(50) * tick;
            let due = a.due(now);
            assert!(due <= MESSAGES_PER_TICK);
            for _ in 0..due {
                a.read_one();
                read += 1;
            }
        }
        let most = MESSAGES.burst + MESSAGES.per_sec * 60.0;
        assert!(read as f32 <= most && read as f32 > 0.95 * most, "{read}");
        // Somebody who sends as the game does never waits.
        let later = t0 + Duration::from_secs(120);
        assert_eq!(a.due(later), MESSAGES_PER_TICK);
    }

    /// Of each kind by itself: a player whose chat ran over is told so, and
    /// told as well when an item of theirs is not moved in the same second.
    #[test]
    fn what_was_dropped_is_told_once_a_second_for_each_kind() {
        let t = Instant::now();
        let mut a = Allowance::new(t);
        for class in IntentClass::ALL {
            assert_eq!(a.drop_report(class, t), None, "nothing was");
            for _ in 0..class.budget().burst as u32 {
                assert!(a.take(class, t));
            }
            assert!(!a.take(class, t));
            assert_eq!(a.drop_report(class, t), Some(1), "{class:?}");
            for _ in 0..3 {
                assert!(!a.take(class, t));
            }
            assert_eq!(a.drop_report(class, t + Duration::from_millis(999)), None);
            assert_eq!(a.drop_report(class, t + Duration::from_secs(1)), Some(3));
            assert_eq!(a.drop_report(class, t + Duration::from_secs(9)), None);
        }
    }
}
