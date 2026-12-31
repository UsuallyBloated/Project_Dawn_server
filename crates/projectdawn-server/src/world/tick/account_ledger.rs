//! What leaving the world gives an account nothing back of: its budgets, and
//! the time somebody who quits out of a fight with another player stays out.
//!
//! What a character has running when it leaves is `cooldown_ledger.rs`'s. These
//! two are kept by account, since the next login may be another character's:
//!
//! 1. **The budgets** (`world/budgets.rs`). A login was a fresh set of them, and
//!    a quit and a login take a third of a second: a modified client could say
//!    sixty lines a second to everybody where two are allowed, and write in the
//!    books thirty times a second where four are (found by a review,
//!    2026-12-31).
//! 2. **A quit out of a fight with another player.** A clean quit takes the body
//!    out of the world at once, in a fight too, and that is as it should be (the
//!    user's decision of 2026-12-01). But somebody who logged in, turned /pvp
//!    on, struck a player and quit, all in one message, was never there to be
//!    struck back, and could be at it again as soon as their weapon could. So
//!    whoever quits while they could still be struck back (`pvp::in_a_fight`)
//!    comes in again no sooner than if their link had dropped: `LINKDEAD_SECS`
//!    later. (Who quits in mid-air has already stood there for as long.)
//!
//! Kept in memory only, like the other ledgers: a restart forgets it, with
//! everyone out of the world.

use super::*;
use crate::world::budgets::Allowance;

/// How long after a leave any of it can matter: as long as somebody is kept
/// out, by which time every budget is full again (a test holds that).
const KEPT: Duration = LINKDEAD_SECS;

/// What one account left the world with.
#[derive(Debug, Clone)]
pub(super) struct AccountLeft {
    at: Instant,
    allowance: Allowance,
    /// It quit while it could still be struck back.
    fled: bool,
}

/// The accounts that left within the last `KEPT`, by id.
pub(super) type AccountLedger = HashMap<i64, AccountLeft>;

/// Records what a departing character's account leaves with. Everything that
/// can no longer matter goes at the same time.
pub(super) fn note_departure(ledger: &mut AccountLedger, conn: &PerConnection, now: Instant) {
    ledger.retain(|_, left| now.saturating_duration_since(left.at) < KEPT);
    let left = AccountLeft {
        at: now,
        allowance: conn.allowance.clone(),
        fled: conn.clean_disconnect && conn.linkdead_since.is_none() && pvp::in_a_fight(conn, now),
    };
    ledger.insert(conn.account_id, left);
}

/// How much longer this account stays out of the world for having quit out of a
/// fight, if it does.
pub(super) fn kept_out_for(ledger: &AccountLedger, account: i64, now: Instant) -> Option<Duration> {
    let left = ledger.get(&account).filter(|left| left.fled)?;
    let to_go = KEPT.saturating_sub(now.saturating_duration_since(left.at));
    (!to_go.is_zero()).then_some(to_go)
}

/// Gives an account that comes in again the budgets it left with. Time has gone
/// on refilling them.
pub(super) fn note_return(ledger: &mut AccountLedger, conn: &mut PerConnection) {
    if let Some(left) = ledger.remove(&conn.account_id) {
        conn.allowance = left.allowance;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::budgets::IntentClass;

    const ACCOUNT: i64 = 3;

    fn somebody(account: i64, char_id: i64, now: Instant) -> PerConnection {
        let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), now);
        (conn.account_id, conn.char_id) = (account, char_id);
        conn
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    /// A quit and a login are no fresh budgets, with another character either;
    /// another account has its own; and by the time the ledger forgets an
    /// account its budgets are full anyway.
    #[test]
    fn a_relog_is_no_fresh_budget() {
        let start = Instant::now();
        let mut ledger = AccountLedger::new();
        let mut talker = somebody(ACCOUNT, 7, start);
        while talker.allowance.take(IntentClass::Speech, start) {}
        note_departure(&mut ledger, &talker, start);

        let mut other = somebody(ACCOUNT + 1, 9, start);
        note_return(&mut ledger, &mut other);
        assert!(other.allowance.take(IntentClass::Speech, start));

        let mut back = somebody(ACCOUNT, 8, start);
        note_return(&mut ledger, &mut back);
        assert!(!back.allowance.take(IntentClass::Speech, start));
        assert!(
            back.allowance.take(IntentClass::Speech, start + secs(1)),
            "time brings it back, as if nobody had left"
        );

        // Forgotten, and nothing is lost by it.
        note_departure(&mut ledger, &talker, start);
        note_departure(&mut ledger, &other, start + KEPT);
        assert_eq!(ledger.len(), 1, "the one who has just left");
        let whole = |allowance: &Allowance| {
            [
                IntentClass::Inventory,
                IntentClass::Books,
                IntentClass::Cosmetic,
                IntentClass::Speech,
            ]
            .map(|class| {
                let mut allowance = allowance.clone();
                while allowance.take(class, start) {}
                std::iter::repeat_with(|| allowance.take(class, start + KEPT))
                    .take_while(|within| *within)
                    .count()
            })
        };
        let fresh = Allowance::new(start);
        assert_eq!(whole(&talker.allowance), whole(&fresh));
        let most = [128, 40, 40, 20];
        assert_eq!(whole(&fresh), most, "every budget is full again by then");
    }

    /// Whoever quits while they could still be struck back stays out as long as
    /// a dropped link would have kept them. Nobody else does: not one who has
    /// struck nobody for ten seconds, nor one whose link dropped or who quit in
    /// mid-air, whose body has stood there to be struck (and whose DoT may have
    /// ticked on all the while).
    #[test]
    fn who_quits_out_of_a_fight_stays_out_for_a_while() {
        let start = Instant::now();
        for (what, struck, clean, stood_there, out) in [
            ("a quit in a fight", Some(5), true, false, true),
            ("a quit, and nobody struck", None, true, false, false),
            ("a quit ten seconds after", Some(0), true, false, false),
            ("a dropped link", Some(5), false, true, false),
            ("a quit in mid-air", Some(5), true, true, false),
        ] {
            let mut ledger = AccountLedger::new();
            let mut leaver = somebody(ACCOUNT, 7, start);
            leaver.struck_a_player_at = struck.map(|s| start + secs(s));
            leaver.clean_disconnect = clean;
            leaver.linkdead_since = stood_there.then_some(start);
            let left = start + secs(10);
            note_departure(&mut ledger, &leaver, left);
            let at = |s| kept_out_for(&ledger, ACCOUNT, left + secs(s));
            assert_eq!(at(0), out.then_some(LINKDEAD_SECS), "{what}");
            assert_eq!(at(12), out.then_some(LINKDEAD_SECS - secs(12)), "{what}");
            assert_eq!(at(LINKDEAD_SECS.as_secs()), None, "{what}: and no longer");
            assert_eq!(kept_out_for(&ledger, ACCOUNT + 1, left), None);
            // Whoever leaves after them clears nothing away for them.
            let next = somebody(ACCOUNT + 1, 9, start);
            note_departure(&mut ledger, &next, left + secs(12));
            let still = kept_out_for(&ledger, ACCOUNT, left + secs(12));
            assert_eq!(still.is_some(), out, "{what}, and the next one leaves");
        }
    }
}
