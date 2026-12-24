//! Cooldowns outlive the connection that earned them.
//!
//! A spell's or a skill's cooldown is kept on the connection
//! (`PerConnection::spell_cooldowns`, `skill_cooldowns`, `gcd_until`), and a
//! connection ends when its character leaves the world. Without this ledger a
//! relog was a fresh set of cooldowns: Gate's five minutes, a long skill's, or
//! any other, for the price of a quit and a login (found by the review of
//! 2026-12-23; the user: "def needs to be fixed").
//!
//! So what is still running when a character leaves is written here, by
//! character id, and handed back when the same character comes in again, by
//! way of the lobby or not. The instants are the server's own, so a cooldown
//! keeps running while its owner is away and is over when it would have been.
//! Kept in memory only, as the air ledger is (`tick/breath.rs`): a server
//! restart forgets it, and everyone starts with nothing on cooldown.

use super::*;

/// The cooldowns one character left the world with: only those that were
/// still running at the time.
#[derive(Debug, Clone, Default, PartialEq)]
pub(in crate::world) struct CooldownsLeft {
    /// Spell name to the instant it is ready again.
    pub spells: HashMap<String, Instant>,
    /// Skill name to the instant it is ready again.
    pub skills: HashMap<String, Instant>,
    /// The end of the global cooldown, if one was running.
    pub gcd_until: Option<Instant>,
}

impl CooldownsLeft {
    /// Whether anything in it is still running at `now`.
    fn running(&self, now: Instant) -> bool {
        self.gcd_until.is_some_and(|t| t > now)
            || self.spells.values().any(|&t| t > now)
            || self.skills.values().any(|&t| t > now)
    }
}

/// What each departed character had on cooldown, by character id. An entry is
/// written only for a character that left with something still running, and
/// taken out when the character comes back or when all of it has run out.
pub(in crate::world) type CooldownLedger = HashMap<i64, CooldownsLeft>;

/// Only the entries of `from` that are not yet ready at `now`.
fn still_running(from: &HashMap<String, Instant>, now: Instant) -> HashMap<String, Instant> {
    from.iter()
        .filter(|&(_, &ready_at)| ready_at > now)
        .map(|(name, &ready_at)| (name.clone(), ready_at))
        .collect()
}

/// Records what a departing character still has on cooldown. Every entry
/// whose cooldowns have all run out goes at the same time, so the ledger
/// holds nothing for a character who never comes back.
pub(in crate::world) fn note_departure(
    ledger: &mut CooldownLedger,
    conn: &PerConnection,
    now: Instant,
) {
    let left = CooldownsLeft {
        spells: still_running(&conn.spell_cooldowns, now),
        skills: still_running(&conn.skill_cooldowns, now),
        gcd_until: conn.gcd_until.filter(|&t| t > now),
    };
    if left.running(now) {
        ledger.insert(conn.char_id, left);
    } else {
        ledger.remove(&conn.char_id);
    }
    ledger.retain(|_, left| left.running(now));
}

/// Gives a returning character the cooldowns it left with. What ran out
/// while it was away is not handed back. A cooldown the connection already
/// holds is kept if it ends later (none does on a fresh connection; this is
/// so the rule cannot shorten one, whatever order it is called in).
pub(in crate::world) fn note_return(
    ledger: &mut CooldownLedger,
    conn: &mut PerConnection,
    now: Instant,
) {
    let Some(left) = ledger.remove(&conn.char_id) else {
        return;
    };
    for (name, ready_at) in left.spells {
        if ready_at > now {
            let kept = conn.spell_cooldowns.entry(name).or_insert(ready_at);
            *kept = (*kept).max(ready_at);
        }
    }
    for (name, ready_at) in left.skills {
        if ready_at > now {
            let kept = conn.skill_cooldowns.entry(name).or_insert(ready_at);
            *kept = (*kept).max(ready_at);
        }
    }
    if let Some(until) = left.gcd_until.filter(|&t| t > now) {
        conn.gcd_until = Some(conn.gcd_until.map_or(until, |held| held.max(until)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn character(char_id: i64, now: Instant) -> PerConnection {
        let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), now);
        conn.char_id = char_id;
        conn
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    /// The hole: a relog was a fresh set of cooldowns. Fails with either
    /// function emptied.
    #[test]
    fn leaving_is_no_way_to_a_fresh_cooldown() {
        let start = Instant::now();
        let mut ledger = CooldownLedger::new();
        let mut leaver = character(7, start);
        leaver
            .spell_cooldowns
            .insert("Gate".into(), start + secs(300));
        leaver
            .spell_cooldowns
            .insert("Rune".into(), start + secs(6));
        leaver
            .skill_cooldowns
            .insert("Feign Death".into(), start + secs(20));
        leaver.gcd_until = Some(start + secs(2));

        // Ten seconds on it quits, and is back five seconds after that.
        note_departure(&mut ledger, &leaver, start + secs(10));
        let back_at = start + secs(15);
        let mut back = character(7, back_at);
        note_return(&mut ledger, &mut back, back_at);

        assert_eq!(
            back.spell_cooldowns.get("Gate"),
            Some(&(start + secs(300))),
            "Gate is ready when it would have been, not now"
        );
        assert_eq!(
            back.skill_cooldowns.get("Feign Death"),
            Some(&(start + secs(20)))
        );
        assert!(
            !back.spell_cooldowns.contains_key("Rune") && back.gcd_until.is_none(),
            "what had run out by the time it left is not carried"
        );
        assert!(ledger.is_empty(), "the entry is taken out on the return");
    }

    /// What runs out while its owner is away is over: nothing is handed back
    /// late, and nothing is kept for a character who stays away.
    #[test]
    fn a_cooldown_runs_on_while_its_owner_is_away() {
        let start = Instant::now();
        let mut ledger = CooldownLedger::new();
        let mut leaver = character(7, start);
        leaver
            .spell_cooldowns
            .insert("Rune".into(), start + secs(6));
        leaver
            .skill_cooldowns
            .insert("Kick".into(), start + secs(8));
        note_departure(&mut ledger, &leaver, start + secs(1));
        assert_eq!(ledger.len(), 1);

        // Back after both have run out: a clean bar.
        let back_at = start + secs(9);
        let mut back = character(7, back_at);
        note_return(&mut ledger, &mut back, back_at);
        assert!(back.spell_cooldowns.is_empty() && back.skill_cooldowns.is_empty());

        // One who never comes back: its entry goes when somebody else leaves
        // after it has run out.
        note_departure(&mut ledger, &leaver, start + secs(1));
        let other = character(8, start);
        note_departure(&mut ledger, &other, start + secs(30));
        assert!(ledger.is_empty(), "nothing is kept past its time");
    }

    /// One character's cooldowns are its own, and a departure with nothing
    /// running clears what an earlier one wrote.
    #[test]
    fn a_ledger_entry_is_one_characters() {
        let start = Instant::now();
        let mut ledger = CooldownLedger::new();
        let mut leaver = character(7, start);
        leaver
            .spell_cooldowns
            .insert("Gate".into(), start + secs(300));
        note_departure(&mut ledger, &leaver, start);

        let mut stranger = character(8, start);
        note_return(&mut ledger, &mut stranger, start);
        assert!(stranger.spell_cooldowns.is_empty());
        assert_eq!(ledger.len(), 1, "another character takes nothing out");

        // The same character leaves again with nothing running (by way of
        // the lobby, say, after the return took the entry): no entry.
        let mut again = character(7, start);
        note_return(&mut ledger, &mut again, start);
        assert!(ledger.is_empty());
        note_departure(&mut ledger, &again, start + secs(301));
        assert!(ledger.is_empty());

        // And one that goes out by way of the lobby before the cooldown is
        // over leaves it behind once more.
        let mut lobby = character(7, start);
        lobby
            .spell_cooldowns
            .insert("Gate".into(), start + secs(300));
        note_departure(&mut ledger, &lobby, start + secs(40));
        let mut in_again = character(7, start + secs(50));
        note_return(&mut ledger, &mut in_again, start + secs(50));
        assert_eq!(
            in_again.spell_cooldowns.get("Gate"),
            Some(&(start + secs(300)))
        );
    }

    /// The return never shortens a cooldown the connection already holds.
    #[test]
    fn a_return_never_shortens_a_cooldown() {
        let start = Instant::now();
        let mut ledger = CooldownLedger::new();
        let mut leaver = character(7, start);
        leaver
            .spell_cooldowns
            .insert("Gate".into(), start + secs(100));
        leaver.gcd_until = Some(start + secs(2));
        note_departure(&mut ledger, &leaver, start);

        let mut back = character(7, start);
        back.spell_cooldowns
            .insert("Gate".into(), start + secs(300));
        back.gcd_until = Some(start + secs(5));
        note_return(&mut ledger, &mut back, start);
        assert_eq!(back.spell_cooldowns.get("Gate"), Some(&(start + secs(300))));
        assert_eq!(back.gcd_until, Some(start + secs(5)));
    }
}
