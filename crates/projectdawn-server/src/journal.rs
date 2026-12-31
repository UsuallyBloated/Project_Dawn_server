//! The journal: one event, one line, and so many lines a player.

use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use tracing::callsite::Identifier;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

// ── One event, one line ──────────────────────────────────────────────────────

/// A place to write the journal to, every event on one line of its own.
///
/// A line may hold what a client sent, a spell's name or the place of a slot,
/// and the logging library puts it down as it came. A line break in it, or the
/// NUL that systemd's journal breaks a line at as well, began what read as an
/// event of the server's own: a modified client could put anything there, a GM
/// who logged in or a save that failed (found 2026-12-31). So every control
/// character is written out (`\n`, `\x00`).
pub struct OneLineEach<W> {
    pub to: W,
    /// Whether the library colours what it writes, for a terminal: that takes
    /// an escape character, which is let through then.
    pub colours: bool,
}

impl<W: Write> Write for OneLineEach<W> {
    /// One event, as the logging library hands it over: whole, its own line
    /// break last.
    fn write(&mut self, event: &[u8]) -> io::Result<usize> {
        const ESCAPE: u8 = 0x1B;
        let spell_out =
            |b: u8| b.is_ascii_control() && b != b'\t' && !(self.colours && b == ESCAPE);
        let text = event.strip_suffix(b"\n").unwrap_or(event);
        if text.iter().any(|b| spell_out(*b)) {
            let mut line = Vec::with_capacity(event.len() + 16);
            for b in text {
                if spell_out(*b) {
                    line.extend(b.escape_ascii());
                } else {
                    line.push(*b);
                }
            }
            line.extend_from_slice(&event[text.len()..]);
            self.to.write_all(&line)?;
        } else {
            self.to.write_all(event)?;
        }
        Ok(event.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

// ── So many lines a player ───────────────────────────────────────────────────

/// Lines of each kind that are always written about a player in a minute.
const EACH_KIND: u32 = 3;
/// And past those, for all the kinds together: so many at once, and then so
/// many a second. A minute of hard play writes some fifteen.
const AT_ONCE: f32 = 120.0;
const A_SECOND: f32 = 1.0;
/// The most of one kind in a minute. Less than time brings back in it, so that
/// noise of one kind hides nothing of another: the hundredth refusal like it
/// says nothing new.
const MOST_OF_A_KIND: u32 = 30;
const _: () = assert!(((MOST_OF_A_KIND - EACH_KIND) as f32) < A_SECOND * 60.0);

const MINUTE: Duration = Duration::from_secs(60);

/// Once this many are remembered, the ones nothing has been written about for
/// as long as it takes to have everything back are forgotten.
const PRUNE_AT: usize = 1024;

/// How many lines about each have been left out, for the world to say once a
/// minute (`say_what_was_left_out`).
static LEFT_OUT: Mutex<Option<HashMap<Who, u64>>> = Mutex::new(None);

/// Whose each character is, as the world was told when it last logged in.
static WHOSE: Mutex<Option<HashMap<u64, u64>>> = Mutex::new(None);

/// Once so many are known they are all forgotten, and each is known again from
/// its next login.
const MOST_KNOWN: usize = 4096;

/// `character` is one of `account`'s, and what is written about it is written
/// about them: an account that went on to its next character every three
/// seconds had a fresh page each time.
pub fn belongs_to(character: u64, account: u64) {
    let mut whose = WHOSE.lock().unwrap_or_else(PoisonError::into_inner);
    let whose = whose.get_or_insert_with(HashMap::new);
    if whose.len() >= MOST_KNOWN {
        whose.clear();
    }
    whose.insert(character, account);
}

/// What one player can have the journal say, whatever they send.
///
/// Nearly every message a client can send ends in a line, a refusal as much as
/// a deed, and a modified client sent some forty a second. The journal of a
/// machine is only so long: that pushed everybody's history out of it at the
/// far end, and the lines about whoever did it with them (2026-12-31).
#[derive(Default)]
pub struct SoManyAPlayer(Mutex<HashMap<Who, Written>>);

/// Whom a line is about: the account of the character it names, where that is
/// known (`belongs_to`). A character and an account may have the same number.
/// A line that names neither is held to as much by itself, or the next one that
/// forgets to would be without any limit.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Who {
    Character(u64),
    Account(u64),
    Nobody(Identifier),
}

impl Who {
    fn or_whose_they_are(self) -> Self {
        let Who::Character(id) = self else {
            return self;
        };
        let whose = WHOSE.lock().unwrap_or_else(PoisonError::into_inner);
        let account = whose.as_ref().and_then(|whose| whose.get(&id));
        account.map_or(self, |account| Who::Account(*account))
    }
}

/// What has been written about one of them.
struct Written {
    minute: Instant,
    kinds: HashMap<Identifier, u32>,
    left: f32,
    counted: Instant,
}

impl SoManyAPlayer {
    /// Whether one more line of `kind` is written about `who`.
    fn one_more(&self, who: &Who, kind: Identifier, now: Instant) -> bool {
        // A poisoned lock still holds a usable count.
        let mut had = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if had.len() >= PRUNE_AT {
            let whole_again = Duration::from_secs_f32(AT_ONCE / A_SECOND).max(MINUTE);
            had.retain(|_, w| now.saturating_duration_since(w.counted) < whole_again);
        }
        let w = had.entry(who.clone()).or_insert_with(|| Written {
            minute: now,
            kinds: HashMap::new(),
            left: AT_ONCE,
            counted: now,
        });
        if now.saturating_duration_since(w.minute) >= MINUTE {
            w.minute = now;
            w.kinds.clear();
        }
        let gone = now.saturating_duration_since(w.counted).as_secs_f32();
        w.left = (w.left + gone * A_SECOND).min(AT_ONCE);
        w.counted = now;

        let of_its_kind = w.kinds.entry(kind).or_insert(0);
        if *of_its_kind >= EACH_KIND {
            if *of_its_kind >= MOST_OF_A_KIND || w.left < 1.0 {
                return false;
            }
            w.left -= 1.0;
        }
        *of_its_kind += 1;
        true
    }
}

impl<S: Subscriber> Layer<S> for SoManyAPlayer {
    fn event_enabled(&self, event: &Event<'_>, _: Context<'_, S>) -> bool {
        let kind = event.metadata().callsite();
        let mut named = Named(None);
        event.record(&mut named);
        let who = named
            .0
            .map_or_else(|| Who::Nobody(kind.clone()), Who::or_whose_they_are);
        let written = self.one_more(&who, kind, Instant::now());
        if !written {
            let mut left_out = LEFT_OUT.lock().unwrap_or_else(PoisonError::into_inner);
            *left_out
                .get_or_insert_with(HashMap::new)
                .entry(who)
                .or_insert(0) += 1;
        }
        written
    }
}

/// One line for each player some of whose lines were left out since this was
/// last called, and how many: whoever fills the journal is named in it.
pub fn say_what_was_left_out() {
    let left_out = LEFT_OUT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    for (who, lines) in left_out.into_iter().flatten() {
        const WHAT: &str = "more lines than the journal takes: this many were left out";
        match who {
            Who::Character(id) => tracing::warn!(char_id = id, lines, "{WHAT}"),
            Who::Account(id) => tracing::warn!(account_id = id, lines, "{WHAT}"),
            Who::Nobody(_) => tracing::warn!(lines, "{WHAT}"),
        }
    }
}

/// Reads whom a line is about out of its fields: the first that names a
/// character, or else the account. (A number written with `%` or `?` is text by
/// the time it comes here, and names nobody.)
struct Named(Option<Who>);

impl Visit for Named {
    fn record_u64(&mut self, field: &Field, value: u64) {
        let who = match field.name() {
            "char_id" | "client_id" | "owner" | "caster" | "attacker" | "looter" | "singer"
            | "killer" | "inviter" | "leader" | "user" | "member" | "trader" | "a" => {
                Who::Character(value)
            }
            "account_id" => Who::Account(value),
            _ => return,
        };
        if !matches!(self.0, Some(Who::Character(_))) {
            self.0 = Some(who);
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.record_u64(field, value as u64);
    }

    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tracing_subscriber::layer::SubscriberExt;

    /// A page that can be read when the logging library is done with it.
    #[derive(Clone, Default)]
    struct Page(Arc<Mutex<Vec<u8>>>);

    impl Write for Page {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// What is on the page after `write` has written to a journal that ends in
    /// it.
    fn page_of(colours: bool, write: impl FnOnce()) -> String {
        let page = Page::default();
        let to = page.clone();
        let journal = tracing_subscriber::fmt()
            .with_ansi(colours)
            .with_writer(move || OneLineEach {
                to: to.clone(),
                colours,
            })
            .finish()
            .with(SoManyAPlayer::default());
        tracing::subscriber::with_default(journal, write);
        let page = page.0.lock().unwrap().clone();
        String::from_utf8(page).unwrap()
    }

    #[test]
    fn what_a_client_wrote_begins_no_line_of_its_own() {
        let sent = "Smite\r\n\0\u{1B}[2K2027-01-01T00:00:00Z  INFO projectdawn_server: GM account connected";
        for colours in [false, true] {
            let text = page_of(colours, || {
                tracing::info!(spell = %sent, "unknown spell");
                tracing::info!("the next event");
            });
            let lines: Vec<&str> = text.split('\n').collect();
            let [first, second, ""] = &lines[..] else {
                panic!("two events, two lines: {text}");
            };
            assert!(first.contains("unknown spell") && first.contains(r"Smite\r\n\x00"));
            assert!(second.contains("the next event"));
            assert!(!text.contains(['\r', '\0']), "{text:?}");
            assert_eq!(text.contains('\u{1B}'), colours, "{text:?}");
        }
    }

    /// One player's noise is bounded, it leaves out nothing else about them or
    /// about anybody else, and whose lines were left out is said, and how many.
    #[test]
    fn a_players_noise_is_bounded_and_hides_nothing_else() {
        let _ = LEFT_OUT.lock().unwrap().take();
        let text = page_of(false, || {
            for n in 0..1000 {
                tracing::info!(char_id = 7_000_001u64, account_id = 1i64, n, "refused");
            }
            for _ in 0..20 {
                tracing::info!(account_id = 1i64, caster = 7_000_001u64, "a deed");
            }
            for _ in 0..1000 {
                tracing::info!(from = 7_000_001u64, "names nobody");
            }
            tracing::info!(char_id = 7_000_002u64, "somebody else");
            for _ in 0..1000 {
                tracing::info!(account_id = 7_000_001i64, "an account so numbered");
            }
            // Three characters of one account, one after the other.
            for char_id in [7_000_011u64, 7_000_012, 7_000_013] {
                belongs_to(char_id, 7_000_010);
                for _ in 0..1000 {
                    tracing::info!(char_id, "one of three");
                }
            }
            say_what_was_left_out();
        });
        let of = |what: &str| text.lines().filter(|l| l.contains(what)).count();
        assert_eq!(of("refused"), MOST_OF_A_KIND as usize);
        assert_eq!(of("a deed"), 20, "every one");
        assert_eq!(of("names nobody"), MOST_OF_A_KIND as usize);
        assert_eq!(of("somebody else"), 1);
        assert_eq!(of("so numbered"), MOST_OF_A_KIND as usize);
        assert_eq!(of("one of three"), MOST_OF_A_KIND as usize);
        for (whose, lines) in [
            ("char_id=7000001 ", 970),
            ("account_id=7000001 ", 970),
            ("account_id=7000010 ", 2970),
            ("", 970),
        ] {
            let line = format!("were left out {whose}lines={lines}");
            assert_eq!(of(&line), 1, "{line}: {text}");
        }
    }

    /// So many a minute of each kind and so many a second of all of them, for
    /// as long as it goes on; and a player at play loses none.
    #[test]
    fn a_player_has_so_many_lines_a_minute_however_long_it_goes_on() {
        struct Kind(#[expect(dead_code, reason = "or two of them were one")] u8);
        impl tracing::Callsite for Kind {
            fn set_interest(&self, _: tracing::subscriber::Interest) {}
            fn metadata(&self) -> &tracing::Metadata<'_> {
                unreachable!()
            }
        }
        static KINDS: [Kind; 8] = [
            Kind(0),
            Kind(1),
            Kind(2),
            Kind(3),
            Kind(4),
            Kind(5),
            Kind(6),
            Kind(7),
        ];
        let kinds: Vec<Identifier> = KINDS.iter().map(|k| Identifier(k)).collect();
        let start = Instant::now();
        let one = Who::Character(1);

        // Ten minutes of forty lines a second, of one kind and of eight.
        for (of, most) in [
            (1, 10 * MOST_OF_A_KIND),
            (8, AT_ONCE as u32 + 600 + 10 * 8 * EACH_KIND),
        ] {
            let journal = SoManyAPlayer::default();
            let mut written = 0;
            for i in 0..40 * 600u32 {
                let now = start + Duration::from_millis(25) * i;
                let kind = kinds[i as usize % of].clone();
                written += u32::from(journal.one_more(&one, kind, now));
            }
            assert!(
                written <= most && written > most - 30,
                "{written} of {most}"
            );
        }

        let journal = SoManyAPlayer::default();
        for i in 0..600 {
            let now = start + Duration::from_secs(1) * i;
            let kind = kinds[i as usize % 4].clone();
            assert!(journal.one_more(&one, kind, now), "line {i}");
        }

        // Forgetting is for those who have everything back, or a crowd would
        // give a flood a new budget.
        let journal = SoManyAPlayer::default();
        while journal.one_more(&one, kinds[0].clone(), start) {}
        for other in 2..=2 * PRUNE_AT as u64 {
            journal.one_more(&Who::Character(other), kinds[0].clone(), start);
        }
        assert!(!journal.one_more(&one, kinds[0].clone(), start));
        let later = start + Duration::from_secs(120);
        assert!(journal.one_more(&Who::Account(1), kinds[0].clone(), later));
        assert_eq!(journal.0.lock().unwrap().len(), 1, "and then they are");
    }
}
