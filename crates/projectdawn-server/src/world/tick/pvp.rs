//! Whoever strikes another player can be struck back: how long that lasts, when
//! the /pvp flag goes off (step 3b), and what counts as a blow.

use super::*;

/// How long whoever strikes another player can be struck back, from the last
/// blow of theirs. So long /pvp stays on once it is turned off, and so long a
/// quit is a quit out of a fight (`tick/account_ledger.rs`).
///
/// The flag went off at once until 2026-12-31. Somebody who turned it on in the
/// tick their blow landed and off in the next could be struck back in one tick
/// in forty, for as long as they liked, and a chat macro would do it.
pub(in crate::world) const PVP_OFF_AFTER: Duration = Duration::from_secs(10);

/// `striker` has struck another player, or somebody's pet: with a weapon, a
/// skill or a spell, whether or not it did them harm, or through a pet or a
/// song of theirs. Every place that does so says so here, or to `note_tick`.
pub(super) fn note_blow(
    connections: &mut HashMap<ClientId, PerConnection>,
    striker: EntityId,
    now: Instant,
) {
    if let Some(conn) = connections.get_mut(&(striker as ClientId)) {
        conn.struck_a_player_at = Some(now);
        conn.attacked_a_player_at = Some(now);
    }
}

/// A DoT of `caster`'s has ticked on another player, or on somebody's pet:
/// they can be struck back for it as for any blow, though it is no new one.
pub(super) fn note_tick(
    connections: &mut HashMap<ClientId, PerConnection>,
    caster: EntityId,
    now: Instant,
) {
    if let Some(conn) = connections.get_mut(&(caster as ClientId)) {
        conn.struck_a_player_at = Some(now);
    }
}

/// Whether this player has attacked another since `began`, when a port that
/// would take them away began to be cast. It does not: a blow in the tick it
/// went off was one that nobody could answer (a review, 2026-12-31). A port is
/// still a way out of a fight, as it was in EverQuest, for whoever lets the
/// whole of its bar pass without a blow of theirs; the other has that long.
///
/// (What their DoTs do meanwhile is not held against them. Those end with the
/// port.)
pub(super) fn attacked_since(conn: &PerConnection, began: Option<Instant>) -> bool {
    let blow = conn.attacked_a_player_at;
    blow.zip(began).is_some_and(|(blow, began)| blow > began)
}

/// Whether this player struck another so lately that they can still be struck
/// back.
pub(super) fn in_a_fight(conn: &PerConnection, now: Instant) -> bool {
    conn.struck_a_player_at
        .is_some_and(|at| now.saturating_duration_since(at) < PVP_OFF_AFTER)
}

/// When /pvp goes off, once its owner has asked for it: `PVP_OFF_AFTER` later,
/// and as long after the last blow of theirs. (Counted from the asking alone, a
/// blow in the last tick of the ten seconds could be answered by nobody.)
pub(in crate::world) fn goes_off_at(conn: &PerConnection) -> Option<Instant> {
    let asked = conn.pvp_off_at?;
    let struck = conn.struck_a_player_at.map(|at| at + PVP_OFF_AFTER);
    struck.max(Some(asked))
}

pub(super) fn turn_pvp_off(world: &mut WorldState, now: Instant) {
    let WorldState {
        server,
        connections,
        ..
    } = world;
    for (cid, conn) in connections.iter_mut() {
        if goes_off_at(conn).is_none_or(|at| now < at) {
            continue;
        }
        conn.pvp_off_at = None;
        conn.pvp_override_on = false;
        tracing::info!(char_id = conn.char_id, "PvP override went off");
        handlers::send_system_line(&mut *server, *cid, "PvP override: off");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A port asks who has attacked a player since it began to be cast. What
    /// was done before that is over, and so is a DoT that goes on ticking,
    /// though its caster can be struck back for every tick of it.
    #[test]
    fn a_tick_keeps_a_fight_going_and_holds_up_no_port() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let body = PerConnection::from_spawn(crate::world::fuzzing::spawn(), start);
        let mut all = HashMap::from([(1, body)]);
        assert!(!attacked_since(&all[&1], Some(start)), "nobody has");
        note_blow(&mut all, 1, at(5));
        for (began, since) in [(4, true), (5, false), (6, false)] {
            let fought_on = attacked_since(&all[&1], Some(at(began)));
            assert_eq!(fought_on, since, "struck at 5, and begun at {began}");
        }
        note_tick(&mut all, 1, at(8));
        assert!(!attacked_since(&all[&1], Some(at(6))));
        assert!(in_a_fight(&all[&1], at(17)) && !in_a_fight(&all[&1], at(18)));
    }
}
