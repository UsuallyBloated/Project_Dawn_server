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
//!
//! Two more things ended with the connection and are kept here since
//! 2026-12-30. **A fight** (`FightLeft`): a relog was a way out of the ten
//! seconds in which nobody struck may take a seat, of the six in which sitting
//! rests no faster, and of the wait between two swings of one hand (a login, a
//! swing and a quit in one message, over and over, struck as fast as the
//! logins went). **A Beast Master's warder**: every login brings a
//! whole one, and nothing but a spell heals a pet, so a relog healed a hurt
//! warder for nothing and skipped the wait for a dead one.

use super::*;
use crate::world::{regen, VEHICLE_COMBAT_LOCKOUT};

/// How long a fight is remembered: the longest of the windows that ask about
/// one (the seat's, the resting rate's, and the slowest weapon's swing, which a
/// test holds under it).
const FIGHT_KEPT: Duration = VEHICLE_COMBAT_LOCKOUT;
const _: () = assert!(FIGHT_KEPT.as_millis() >= regen::COMBAT_REGEN_LOCKOUT.as_millis());

/// How long a warder takes to go from nothing to whole while its owner is out
/// of the world. A quick relog heals nothing worth having; a night's sleep
/// brings back a whole warder.
const WARDER_REST: Duration = Duration::from_secs(300);

/// The share of its health a warder that died comes back with.
pub(in crate::world) const WARDER_RETURN_SHARE: f32 = 0.3;

/// When this character last fought: what `board_refusal`, the resting rate and
/// the swing-rate limit ask (`PerConnection`'s fields of the same names).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(in crate::world) struct FightLeft {
    pub last_struck_at: Option<Instant>,
    pub last_damaged_at: Option<Instant>,
    pub last_attack_at: Option<Instant>,
    pub last_hostile_cast_at: Option<Instant>,
    /// The main hand's last swing and the off hand's.
    pub last_swing_at: [Option<Instant>; 2],
}

impl FightLeft {
    /// The clocks of `conn` that still matter at `now`.
    fn of(conn: &PerConnection, now: Instant) -> Self {
        let recent =
            |t: Option<Instant>| t.filter(|&t| now.saturating_duration_since(t) < FIGHT_KEPT);
        Self {
            last_struck_at: recent(conn.last_struck_at),
            last_damaged_at: recent(conn.last_damaged_at),
            last_attack_at: recent(conn.last_attack_at),
            last_hostile_cast_at: recent(conn.last_hostile_cast_at),
            last_swing_at: conn.last_swing_at.map(recent),
        }
    }

    /// Whether any of it still matters at `now`.
    fn running(&self, now: Instant) -> bool {
        [
            self.last_struck_at,
            self.last_damaged_at,
            self.last_attack_at,
            self.last_hostile_cast_at,
            self.last_swing_at[0],
            self.last_swing_at[1],
        ]
        .iter()
        .flatten()
        .any(|&t| now.saturating_duration_since(t) < FIGHT_KEPT)
    }
}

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
    /// The fight it left, if it left one.
    pub fight: FightLeft,
    /// When its dead warder is due back, if it was waiting for one.
    pub warder_due: Option<Instant>,
    /// When its warder will be whole again, if it left one hurt or dead.
    pub warder_whole_at: Option<Instant>,
}

impl CooldownsLeft {
    /// Whether anything in it is still running at `now`.
    fn running(&self, now: Instant) -> bool {
        self.gcd_until.is_some_and(|t| t > now)
            || self.spells.values().any(|&t| t > now)
            || self.skills.values().any(|&t| t > now)
            || self.fight.running(now)
            || self.warder_due.is_some_and(|t| t > now)
            || self.warder_whole_at.is_some_and(|t| t > now)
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

/// When a warder with `share` of its health left will be whole again, resting
/// from `from`. `None` for one that is whole.
fn whole_again_at(share: f32, from: Instant) -> Option<Instant> {
    let hurt = 1.0 - share.clamp(0.0, 1.0);
    (hurt > 0.0).then(|| from + WARDER_REST.mul_f32(hurt))
}

/// The share of its health a warder comes back with at `now`, if it will be
/// whole at `whole_at`: all of it when nothing was noted.
pub(in crate::world) fn warder_share(whole_at: Option<Instant>, now: Instant) -> f32 {
    let left = whole_at.map_or(Duration::ZERO, |t| t.saturating_duration_since(now));
    (1.0 - left.as_secs_f32() / WARDER_REST.as_secs_f32()).clamp(0.0, 1.0)
}

/// Writes down how hurt a leaving character's living warder is, on its
/// connection: how much is left of the health it has without its buffs, which
/// end here and with which it is not summoned again. Called just before its pets are taken out of the world
/// (`despawn_owned_pets`), at a quit and at a dropped link alike; the ledger
/// reads it when the connection itself goes.
pub(in crate::world) fn note_warder(
    conn: &mut PerConnection,
    enemies: &HashMap<EntityId, Entity>,
    now: Instant,
) {
    let warder = enemies.values().find(|e| {
        e.owner == Some(conn.char_id as EntityId)
            && e.is_alive()
            && e.charm_expires_at.is_none()
            && pet_templates::is_warder_template(&e.mob.name)
    });
    if let Some(warder) = warder {
        conn.warder_whole_at = whole_again_at(warder.hp / warder.mob.hp.max(1.0), now);
    }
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
        fight: FightLeft::of(conn, now),
        warder_due: conn.warder_respawn_at.filter(|&t| t > now),
        // A dead one rests from the moment it would have come back.
        warder_whole_at: match conn.warder_respawn_at {
            Some(due) => whole_again_at(WARDER_RETURN_SHARE, due),
            None => conn.warder_whole_at,
        }
        .filter(|&t| t > now),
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
    // The later of each pair (`None` is before every instant).
    let fight = left.fight;
    conn.last_struck_at = conn.last_struck_at.max(fight.last_struck_at);
    conn.last_damaged_at = conn.last_damaged_at.max(fight.last_damaged_at);
    conn.last_attack_at = conn.last_attack_at.max(fight.last_attack_at);
    conn.last_hostile_cast_at = conn.last_hostile_cast_at.max(fight.last_hostile_cast_at);
    for (held, left) in conn.last_swing_at.iter_mut().zip(fight.last_swing_at) {
        *held = (*held).max(left);
    }
    // A warder still away is waited for, as if its owner had stayed; one whose
    // wait is over comes in with its owner, as whole as the rest has made it.
    match left.warder_due.filter(|&t| t > now) {
        Some(due) => conn.warder_respawn_at = conn.warder_respawn_at.max(Some(due)),
        None => conn.warder_whole_at = conn.warder_whole_at.max(left.warder_whole_at),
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

    /// The hole: a blow taken, a swing or a hostile cast was forgotten by a
    /// quit and a login, so a relog was the way out of the ten seconds in
    /// which nobody in a fight may take a seat. What has run out is not kept.
    #[test]
    fn leaving_is_no_way_out_of_a_fight() {
        let start = Instant::now();
        let mut ledger = CooldownLedger::new();
        let mut leaver = character(7, start);
        leaver.note_damage_taken(start + secs(5));
        leaver.last_attack_at = Some(start + secs(4));
        leaver.last_hostile_cast_at = Some(start);
        note_departure(&mut ledger, &leaver, start + secs(6));
        assert_eq!(ledger.len(), 1);

        let back_at = start + secs(8);
        let mut back = character(7, back_at);
        let seat = |conn: &PerConnection, at: Instant| {
            crate::world::tick::vehicles::board_refusal(conn, false, at)
        };
        assert_eq!(
            seat(&back, back_at),
            None,
            "a fresh connection is in no fight"
        );
        note_return(&mut ledger, &mut back, back_at);
        assert_eq!(back.last_struck_at, Some(start + secs(5)));
        assert_eq!(back.last_damaged_at, Some(start + secs(5)));
        assert_eq!(back.last_attack_at, Some(start + secs(4)));
        assert_eq!(back.last_hostile_cast_at, Some(start));
        assert!(seat(&back, back_at).is_some(), "still in the fight it left");
        assert!(seat(&back, start + secs(14)).is_some());
        assert_eq!(
            seat(&back, start + secs(15)),
            None,
            "ten seconds from the last blow, whoever quit in between"
        );

        // Gone longer than a fight is remembered: nothing is kept for it.
        note_departure(&mut ledger, &leaver, start + secs(16));
        assert!(ledger.is_empty());
    }

    /// A relog is no fresh swing. The swing-rate limit starts anew with a
    /// connection, so a login, a swing and a quit, over and over, struck as
    /// fast as the logins went (found by a review, 2026-12-30). Each hand's
    /// last swing is kept like the rest of the fight, and longer than the
    /// slowest weapon there is needs between two.
    #[test]
    fn a_relog_is_no_fresh_swing() {
        use crate::world::tick::swing::{
            honest_swing_pace, min_swing_interval_secs, swing_too_fast,
        };
        let start = Instant::now();
        let mut ledger = CooldownLedger::new();
        let mut leaver = character(7, start);
        leaver.last_swing_at = [Some(start), None];
        note_departure(&mut ledger, &leaver, start);
        let back_at = start + Duration::from_millis(300);
        let mut back = character(7, back_at);
        assert!(
            !swing_too_fast(back.last_swing_at[0], back_at, 2.85),
            "a fresh connection has never swung"
        );
        note_return(&mut ledger, &mut back, back_at);
        assert!(
            swing_too_fast(back.last_swing_at[0], back_at, 2.85),
            "too soon"
        );
        assert!(!swing_too_fast(
            back.last_swing_at[0],
            start + secs(3),
            2.85
        ));
        assert_eq!(back.last_swing_at[1], None, "the off hand never swung");

        for item in items::items().values() {
            for off_hand in [false, true] {
                let wait =
                    min_swing_interval_secs(honest_swing_pace(item.weapon_delay, off_hand, 0.0));
                assert!(
                    wait < FIGHT_KEPT.as_secs_f32(),
                    "{}: {wait} s between two swings",
                    item.name
                );
            }
        }
    }

    /// A login is no skill roll: the clock of the meditate skill's roll starts
    /// with the connection, so a login, a seat and a quit over and over do not
    /// each win one (found by a review, 2026-12-30).
    #[test]
    fn a_login_is_no_meditation() {
        let now = Instant::now();
        assert_eq!(character(7, now).last_meditate_at, Some(now));
    }

    /// A warder is measured by the health it has without its buffs: under a
    /// Cleric's Valor a whole one stands at its old health of a larger whole,
    /// and a quit or a dropped link would have brought it back hurt (found by
    /// a review, 2026-12-30). One that is hurt is hurt all the same.
    #[test]
    fn a_warder_is_measured_without_its_buffs() {
        let now = Instant::now();
        let template = pet_templates::lookup("warder").expect("the warder");
        let mut warder = Entity::from_pet_summon(7, Vec3f::ZERO, template, now);
        let whole = warder.max_hp;
        warder.max_hp += 50.0;
        let mut enemies = HashMap::from([(warder.id, warder)]);
        let mut left_at = |hp: f32| {
            enemies.values_mut().for_each(|w| w.hp = hp);
            let mut conn = character(7, now);
            note_warder(&mut conn, &enemies, now);
            warder_share(conn.warder_whole_at, now)
        };
        assert!((left_at(whole) - 1.0).abs() < 1e-3, "nothing had hurt it");
        assert!((left_at(whole * 0.4) - 0.4).abs() < 1e-3);
        assert!(
            (left_at(whole + 50.0) - 1.0).abs() < 1e-3,
            "healed past its whole"
        );
    }

    /// The other hole: nothing but a spell heals a pet, and every login brings
    /// a whole warder. One left hurt comes back as hurt, less what the time
    /// away has mended; one that died is waited for as if its owner had
    /// stayed, by way of the lobby or not.
    #[test]
    fn a_relog_heals_no_warder() {
        let start = Instant::now();
        let near = |a: f32, b: f32| (a - b).abs() < 1e-3;

        // Left at two fifths of its health, back six seconds later.
        let mut ledger = CooldownLedger::new();
        let mut leaver = character(7, start);
        leaver.warder_whole_at = whole_again_at(0.4, start);
        note_departure(&mut ledger, &leaver, start);
        let mut back = character(7, start + secs(6));
        note_return(&mut ledger, &mut back, start + secs(6));
        let share = warder_share(back.warder_whole_at, start + secs(6));
        assert!(near(share, 0.4 + 6.0 / 300.0), "{share}");

        // Out of the lobby again without going in: still noted. Back after
        // five minutes: whole, and nothing is kept.
        note_departure(&mut ledger, &back, start + secs(10));
        assert_eq!(ledger.len(), 1);
        let mut late = character(7, start + secs(300));
        note_return(&mut ledger, &mut late, start + secs(300));
        assert!(near(
            warder_share(late.warder_whole_at, start + secs(300)),
            1.0
        ));

        // Dead, due back in fifteen seconds; its owner quits at once.
        let mut mourner = character(8, start);
        mourner.warder_respawn_at = Some(start + secs(15));
        note_departure(&mut ledger, &mourner, start + secs(1));
        let mut early = character(8, start + secs(5));
        note_return(&mut ledger, &mut early, start + secs(5));
        assert_eq!(early.warder_respawn_at, Some(start + secs(15)));
        assert_eq!(early.warder_whole_at, None, "it is not here to be hurt");

        // Back once the wait is over: it comes in hurt, as it would have come
        // back, with the rest since then.
        note_departure(&mut ledger, &early, start + secs(6));
        let mut later = character(8, start + secs(45));
        note_return(&mut ledger, &mut later, start + secs(45));
        assert_eq!(later.warder_respawn_at, None);
        let share = warder_share(later.warder_whole_at, start + secs(45));
        assert!(near(share, WARDER_RETURN_SHARE + 30.0 / 300.0), "{share}");

        // One that is whole, or was never there, is nothing to note.
        assert_eq!(whole_again_at(1.0, start), None);
        assert!(near(warder_share(None, start), 1.0));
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
