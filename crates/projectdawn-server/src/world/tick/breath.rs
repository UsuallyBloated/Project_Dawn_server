//! Air (step 5a-air, after the movement step): every living body in the world
//! breathes or holds its breath, drowns once its air is gone, and learns to
//! swim by swimming. The client repo's docs/design/water_and_swimming.md,
//! slice 2; the numbers are `world/water.rs`'s.
//!
//! The server keeps the air and deals the drowning. A client is told how much
//! is left (`BreathUpdate`, to the owner alone) and draws a bar; nothing it
//! sends changes either.
//!
//! The open sea (the client repo's docs/design/coast_and_ocean.md, slice 3,
//! WoW's fatigue as an amount): a swimmer past a sea's open sea line is
//! fatigued, and the same bar drains there whether its head is under or not,
//! refills only back inside the line, and runs into the same drowning. Water
//! breathing covers air, not fatigue.

use super::*;
use crate::world::terrain::Terrain;
use crate::world::water;

/// How often the owner is told its air while it is moving, seconds.
const BREATH_SEND_SECS: f32 = 0.5;

pub(super) fn run_breath(world: &mut WorldState, now: Instant, dt: f32) {
    let WorldState {
        server,
        connections,
        terrain,
        ..
    } = world;
    for (client_id, conn) in connections
        .iter_mut()
        .filter(|(_, c)| c.ready && c.in_world)
    {
        if let Some(event) = breathe(conn, terrain, dt) {
            match event {
                Breath::Hurt(damage) => {
                    regen::mark_dirty(conn);
                    conn.note_damage_taken(now);
                    handlers::send_system_line(
                        &mut *server,
                        *client_id,
                        &format!("You are drowning! You take {} damage.", damage as i64),
                    );
                    tracing::info!(
                        char_id = conn.char_id,
                        damage,
                        step = conn.drown_step,
                        hp = conn.hp,
                        "drowning"
                    );
                }
            }
        }
        if let Some(new_score) = train(conn) {
            handlers::send_skill_progress_update(
                &mut *server,
                *client_id,
                skills::Skill::Utility.as_protocol(),
                "swimming".to_string(),
                new_score,
            );
        }
        // The owner's bar: at once when the air fills or runs out or the
        // body enters or leaves the open sea, and twice a second while the
        // air moves between.
        let air = conn.air.unwrap_or(0.0);
        let full = air_capacity_of(conn);
        let fatigue = fatigued(conn, terrain);
        let due = match conn.air_sent {
            None => true,
            Some((sent, sent_fatigue, at)) => {
                let changed = (sent - air).abs() > 1e-3;
                let at_an_end = air <= 0.0 || air >= full;
                sent_fatigue != fatigue
                    || (changed
                        && (at_an_end || now.duration_since(at).as_secs_f32() >= BREATH_SEND_SECS))
            }
        };
        if due {
            conn.air_sent = Some((air, fatigue, now));
            handlers::send_breath_update(&mut *server, *client_id, air, full, fatigue);
        }
    }
}

/// What a tick of breathing did to a body, when it did more than move its air.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::world) enum Breath {
    /// Out of air: the body was hurt for this much.
    Hurt(f32),
}

/// The seconds of air a body holds: what its Swimming skill gives it.
pub(in crate::world) fn air_capacity_of(conn: &PerConnection) -> f32 {
    water::air_capacity(conn.utility_skills.get("swimming").copied().unwrap_or(0))
}

/// Whether a body's head is under water: afloat or diving (the movement step
/// says so each tick) with its feet more than `HEAD_UNDER` below the floating
/// height there. The dead and a flier hold no breath.
pub(in crate::world) fn head_under(conn: &PerConnection, terrain: &Terrain) -> bool {
    conn.swimming
        && conn.flight.is_none()
        && conn.hp > 0.0
        && !conn.death_processed
        && terrain
            .float_height(conn.pos.x, conn.pos.z)
            .is_some_and(|float| conn.pos.y < float - water::HEAD_UNDER)
}

/// Whether a body is fatigued: swimming (afloat or diving) in a sea's open
/// sea, past its open sea line, at swimming depth. The dead and a GM's flight
/// are not (a dev tool; a player's flight over the open sea, when it is
/// built, is: WoW's rule, noted in the vehicles design).
pub(in crate::world) fn fatigued(conn: &PerConnection, terrain: &Terrain) -> bool {
    conn.swimming
        && conn.flight.is_none()
        && conn.hp > 0.0
        && !conn.death_processed
        && terrain.waters().in_open_sea(conn.pos.x, conn.pos.z)
        && terrain.float_height(conn.pos.x, conn.pos.z).is_some()
}

/// Whether a body bears water breathing (Enduring Breath): it needs no air
/// while the buff holds.
pub(in crate::world) fn breathes_water(conn: &PerConnection) -> bool {
    conn.active_buffs
        .iter()
        .any(|b| matches!(b.effect, buffs::BuffEffect::WaterBreathing))
}

/// One body's breath for one tick. With its head under, or fatigued in the
/// open sea (`fatigued`, head under or not, and once if both), its air runs
/// down a second a second; with none left it is hurt every `DROWN_INTERVAL_SECS`,
/// `DROWN_FIRST_DAMAGE` the first time and double each time after (the first
/// hit comes one interval after the air runs out). With its head out the air
/// comes back `AIR_REFILL_RATE` times as fast and the doubling starts over.
/// The dead hold no breath (`head_under` is never true of them), so a body
/// that drowned has its air back before it can respawn. A body bearing water
/// breathing (`breathes_water`) breathes under water as above it: its air
/// comes back and it never drowns, except in the open sea, where fatigue
/// drains it all the same. The hit points are taken here; the caller tells the
/// player and marks the damage.
pub(in crate::world) fn breathe(
    conn: &mut PerConnection,
    terrain: &Terrain,
    dt: f32,
) -> Option<Breath> {
    let full = air_capacity_of(conn);
    let mut air = conn.air.unwrap_or(full).clamp(0.0, full);
    let mut event = None;
    let drains = (head_under(conn, terrain) && !breathes_water(conn)) || fatigued(conn, terrain);
    if drains {
        air = (air - dt).max(0.0);
        if air <= 0.0 {
            conn.drown_clock += dt;
            if conn.drown_clock >= water::DROWN_INTERVAL_SECS {
                conn.drown_clock -= water::DROWN_INTERVAL_SECS;
                let damage = water::drown_damage(conn.drown_step);
                conn.drown_step = conn.drown_step.saturating_add(1);
                conn.hp = (conn.hp - damage).max(0.0);
                event = Some(Breath::Hurt(damage));
            }
        }
    } else {
        air = (air + dt * water::AIR_REFILL_RATE).min(full);
        conn.drown_step = 0;
        conn.drown_clock = 0.0;
    }
    conn.air = Some(air);
    event
}

/// The Swimming skill: one roll per `SWIM_TRAIN_SECS` of swimming that moved
/// the body (the movement step counts the seconds). The new score when the
/// roll landed.
pub(in crate::world) fn train(conn: &mut PerConnection) -> Option<i32> {
    if conn.swim_train_secs < water::SWIM_TRAIN_SECS {
        return None;
    }
    conn.swim_train_secs = 0.0;
    skills::try_advance(conn, skills::Skill::Utility, "swimming")
}

/// What a body left the world with, kept so that leaving is no way to a
/// fresh breath: a body that comes back takes up its air where it left it
/// (`AirLedger`). Kept in memory only: a server restart forgets it, and
/// everyone starts with full air.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::world) struct AirLeft {
    pub air: f32,
    pub drown_step: u32,
    pub drown_clock: f32,
}

/// The air each departed character left with, by character id. An entry is
/// written only for a body that left short of air, and taken out when the
/// character comes back.
pub(in crate::world) type AirLedger = HashMap<i64, AirLeft>;

/// Records what a departing body's air was, when it was short of it.
pub(in crate::world) fn note_departure(ledger: &mut AirLedger, conn: &PerConnection) {
    let full = air_capacity_of(conn);
    match conn.air {
        Some(air) if air < full || conn.drown_step > 0 => {
            ledger.insert(
                conn.char_id,
                AirLeft {
                    air,
                    drown_step: conn.drown_step,
                    drown_clock: conn.drown_clock,
                },
            );
        }
        _ => {
            ledger.remove(&conn.char_id);
        }
    }
}

/// Gives a returning body the air it left with.
pub(in crate::world) fn note_return(ledger: &mut AirLedger, conn: &mut PerConnection) {
    if let Some(left) = ledger.remove(&conn.char_id) {
        conn.air = Some(left.air);
        conn.drown_step = left.drown_step;
        conn.drown_clock = left.drown_clock;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::water::{Water, Waters};
    use std::sync::Arc;

    const DT: f32 = 0.05;
    const LEVEL: f32 = 9.0;
    const BED: f32 = 4.0;
    const FLOAT: f32 = LEVEL - water::FLOAT_DRAFT;

    /// A level bed at 4 m under water whose level is 9 m.
    fn pool() -> Terrain {
        let waters = Waters::new(vec![Water {
            name: "the test pool".into(),
            center: [0.0, 0.0],
            level: LEVEL,
            radius: 30.0,
        }])
        .unwrap();
        Terrain::from_heights(10, 2.0, [0.0; 3], 0.0, vec![BED; 11 * 11])
            .unwrap()
            .with_waters(Arc::new(waters))
    }

    /// A living swimmer in the pool with its feet at `y`.
    fn swimmer(y: f32) -> PerConnection {
        let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), Instant::now());
        conn.ready = true;
        conn.in_world = true;
        conn.swimming = true;
        conn.pos = Vec3f { x: 0.0, y, z: 0.0 };
        conn.max_hp = 5_000.0;
        conn.hp = 5_000.0;
        conn
    }

    fn breathe_for(conn: &mut PerConnection, terrain: &Terrain, secs: f32) -> Vec<f32> {
        let mut hurts = Vec::new();
        for _ in 0..(secs / DT).round() as u32 {
            if let Some(Breath::Hurt(d)) = breathe(conn, terrain, DT) {
                hurts.push(d);
            }
        }
        hurts
    }

    /// A bed at 10 m under a sea at 0 over the whole plate (40 m square, its
    /// middle at the origin), whose open sea is the half north of z = 0.
    fn sea() -> Terrain {
        let waters = Waters::new(Vec::new())
            .unwrap()
            .with_seas(vec![water::Sea {
                name: "the test sea".into(),
                level: 0.0,
                outline: vec![[-30.0, -30.0], [30.0, -30.0], [30.0, 30.0], [-30.0, 30.0]],
                open_sea: vec![[-30.0, -30.0], [30.0, -30.0], [30.0, 0.0], [-30.0, 0.0]],
            }])
            .unwrap();
        Terrain::from_heights(20, 2.0, [0.0; 3], -60.0, vec![-10.0; 21 * 21])
            .unwrap()
            .with_waters(Arc::new(waters))
    }

    /// A living swimmer afloat on the sea at (0, z).
    fn sea_swimmer(z: f32) -> PerConnection {
        let mut conn = swimmer(-water::FLOAT_DRAFT);
        conn.pos.z = z;
        conn
    }

    #[test]
    fn a_swimmer_is_fatigued_past_the_open_sea_line_and_nowhere_else() {
        let terrain = sea();
        let open = sea_swimmer(-10.0);
        assert!(fatigued(&open, &terrain), "afloat in the open sea");
        assert!(!head_under(&open, &terrain), "with its head out");
        assert!(!fatigued(&sea_swimmer(10.0), &terrain), "inside the line");
        // The dead, a GM's flight and a body not in the water are not.
        let mut dead = sea_swimmer(-10.0);
        dead.hp = 0.0;
        assert!(!fatigued(&dead, &terrain));
        let mut dry = sea_swimmer(-10.0);
        dry.swimming = false;
        assert!(!fatigued(&dry, &terrain));
        // No sea, no fatigue: a lake is never open sea.
        assert!(!fatigued(&swimmer(FLOAT), &pool()));
    }

    #[test]
    fn fatigue_drains_with_the_head_out_and_refills_only_inside_the_line() {
        let terrain = sea();
        let mut conn = sea_swimmer(-10.0);
        assert!(breathe_for(&mut conn, &terrain, 5.0).is_empty());
        let air = conn.air.unwrap();
        assert!(
            (air - 25.0).abs() < 0.01,
            "five seconds used afloat in the open sea: {air}"
        );
        // Out of it, the drowning as under water: 10, then 20.
        let hurts = breathe_for(&mut conn, &terrain, 25.0 + 4.5);
        assert_eq!(hurts, vec![10.0, 20.0]);
        // Back inside the line it refills at once, ten times as fast.
        conn.pos.z = 10.0;
        breathe_for(&mut conn, &terrain, 1.0);
        assert!((conn.air.unwrap() - 10.0).abs() < 0.01);
        assert_eq!(conn.drown_step, 0);
    }

    #[test]
    fn under_and_in_the_open_sea_drains_once() {
        let terrain = sea();
        let mut conn = sea_swimmer(-10.0);
        conn.pos.y = -5.0;
        assert!(head_under(&conn, &terrain) && fatigued(&conn, &terrain));
        breathe_for(&mut conn, &terrain, 5.0);
        let air = conn.air.unwrap();
        assert!(
            (air - 25.0).abs() < 0.01,
            "a second a second, not two: {air}"
        );
    }

    #[test]
    fn water_breathing_covers_air_and_not_fatigue() {
        let terrain = sea();
        let mut conn = sea_swimmer(-10.0);
        conn.pos.y = -5.0;
        conn.active_buffs.push(ActiveBuff::new_water_breathing(
            "Enduring Breath".into(),
            1_080.0,
            Instant::now(),
        ));
        breathe_for(&mut conn, &terrain, 5.0);
        let air = conn.air.unwrap();
        assert!(
            (air - 25.0).abs() < 0.01,
            "Enduring Breath does not save a body in the open sea: {air}"
        );
        // Inside the line, under water, the buff holds as ever.
        conn.pos.z = 10.0;
        breathe_for(&mut conn, &terrain, 5.0);
        assert_eq!(conn.air, Some(water::AIR_SECS_UNSKILLED));
    }

    #[test]
    fn the_head_is_under_three_tenths_below_the_floating_height() {
        let terrain = pool();
        assert!(!head_under(&swimmer(FLOAT), &terrain), "afloat");
        assert!(!head_under(&swimmer(FLOAT - 0.25), &terrain), "chin in");
        assert!(head_under(&swimmer(FLOAT - 0.35), &terrain), "under");
        assert!(head_under(&swimmer(BED), &terrain), "on the bed");
        // On land, dead or flying, nobody holds a breath.
        let mut dry = swimmer(BED);
        dry.swimming = false;
        assert!(!head_under(&dry, &terrain));
        let mut dead = swimmer(BED);
        dead.hp = 0.0;
        assert!(!head_under(&dead, &terrain));
    }

    #[test]
    fn air_runs_down_under_water_and_comes_back_ten_times_as_fast() {
        let terrain = pool();
        let mut conn = swimmer(BED);
        assert!(breathe_for(&mut conn, &terrain, 5.0).is_empty());
        let air = conn.air.unwrap();
        assert!(
            (air - 25.0).abs() < 0.01,
            "five seconds used of thirty: {air}"
        );
        // Half a second with the head out gives the five seconds back.
        conn.pos.y = FLOAT;
        breathe_for(&mut conn, &terrain, 0.5);
        let air = conn.air.unwrap();
        assert!((air - 30.0).abs() < 0.01, "full again: {air}");
        // And never more than the skill gives.
        breathe_for(&mut conn, &terrain, 2.0);
        assert_eq!(conn.air, Some(water::AIR_SECS_UNSKILLED));
    }

    #[test]
    fn out_of_air_the_drowning_doubles_until_the_body_breathes() {
        let terrain = pool();
        let mut conn = swimmer(BED);
        // Thirty seconds of air, then a hit every two seconds: 10, 20, 40.
        let hurts = breathe_for(&mut conn, &terrain, 30.0 + 6.5);
        assert_eq!(hurts, vec![10.0, 20.0, 40.0]);
        assert!((conn.hp - (5_000.0 - 70.0)).abs() < 0.01);
        // One breath starts the doubling over.
        conn.pos.y = FLOAT;
        breathe_for(&mut conn, &terrain, 0.1);
        assert_eq!(conn.drown_step, 0);
        conn.pos.y = BED;
        // A second of air was won back; it runs out and the next hit is 10.
        let hurts = breathe_for(&mut conn, &terrain, 1.0 + 2.5);
        assert_eq!(hurts, vec![10.0]);
    }

    #[test]
    fn water_breathing_needs_no_air_and_its_end_brings_the_need_back() {
        let terrain = pool();
        let mut conn = swimmer(BED);
        // Half the air gone and the drowning yet to come.
        breathe_for(&mut conn, &terrain, 15.0);
        let spent = conn.air.unwrap();
        assert!((spent - 15.0).abs() < 0.01, "fifteen seconds used: {spent}");
        conn.active_buffs.push(ActiveBuff::new_water_breathing(
            "Enduring Breath".into(),
            1_080.0,
            Instant::now(),
        ));
        // Ten minutes on the bed: no hurt, and the air comes back.
        assert!(breathe_for(&mut conn, &terrain, 600.0).is_empty());
        assert_eq!(conn.air, Some(water::AIR_SECS_UNSKILLED));
        assert_eq!(conn.drown_step, 0);
        // The buff gone, the air runs down again from full.
        conn.active_buffs.clear();
        breathe_for(&mut conn, &terrain, 5.0);
        let air = conn.air.unwrap();
        assert!((air - 25.0).abs() < 0.01, "running down again: {air}");
    }

    #[test]
    fn hit_points_decide_who_drowns_and_when() {
        let terrain = pool();
        // A level 1 Warrior's 28 hit points: the second hit ends it, four
        // seconds after the air ran out.
        let mut weak = swimmer(BED);
        weak.max_hp = 28.0;
        weak.hp = 28.0;
        weak.air = Some(0.0);
        breathe_for(&mut weak, &terrain, 3.9);
        assert!(weak.hp > 0.0, "alive after one hit: {}", weak.hp);
        breathe_for(&mut weak, &terrain, 0.2);
        assert_eq!(weak.hp, 0.0);
        // 1,900 hit points last eight hits (10 to 1,280): sixteen seconds.
        let mut strong = swimmer(BED);
        strong.max_hp = 1_900.0;
        strong.hp = 1_900.0;
        strong.air = Some(0.0);
        breathe_for(&mut strong, &terrain, 15.9);
        assert!(strong.hp > 0.0, "alive after seven hits: {}", strong.hp);
        breathe_for(&mut strong, &terrain, 0.2);
        assert_eq!(strong.hp, 0.0);
    }

    /// A drowned body lying on the bed is hurt no more, and its air is back
    /// within three seconds (thirty seconds at ten times the rate).
    #[test]
    fn the_dead_hold_no_breath_and_come_back_with_all_of_it() {
        let terrain = pool();
        let mut conn = swimmer(BED);
        conn.air = Some(0.0);
        conn.drown_step = 3;
        conn.hp = 0.0;
        assert!(breathe_for(&mut conn, &terrain, 0.05).is_empty());
        assert_eq!(conn.drown_step, 0, "the drowning stops with the death");
        assert!(breathe_for(&mut conn, &terrain, 3.0).is_empty());
        assert_eq!(conn.air, Some(water::AIR_SECS_UNSKILLED));
    }

    #[test]
    fn the_swimming_skill_gives_more_air() {
        let terrain = pool();
        let mut conn = swimmer(BED);
        conn.utility_skills.insert("swimming".into(), 200);
        assert_eq!(air_capacity_of(&conn), water::AIR_SECS_MASTER);
        assert!(breathe_for(&mut conn, &terrain, 89.0).is_empty());
        assert_eq!(breathe_for(&mut conn, &terrain, 3.5), vec![10.0]);
    }

    #[test]
    fn leaving_is_no_way_to_a_fresh_breath() {
        let terrain = pool();
        let mut ledger = AirLedger::new();
        let mut leaver = swimmer(BED);
        breathe_for(&mut leaver, &terrain, 26.0);
        note_departure(&mut ledger, &leaver);
        // The same character comes back: four seconds of air, not thirty.
        let mut back = swimmer(BED);
        note_return(&mut ledger, &mut back);
        let air = back.air.unwrap();
        assert!((air - 4.0).abs() < 0.01, "{air}");
        assert!(ledger.is_empty(), "the entry is taken out on the return");
        // A drowning body that leaves comes back drowning as hard.
        let mut drowning = swimmer(BED);
        drowning.air = Some(0.0);
        breathe_for(&mut drowning, &terrain, 4.5);
        note_departure(&mut ledger, &drowning);
        let mut back = swimmer(BED);
        note_return(&mut ledger, &mut back);
        assert_eq!((back.air, back.drown_step), (Some(0.0), 2));
        // A body that left with all its air leaves no entry, and clears an
        // old one.
        note_departure(&mut ledger, &drowning);
        let mut rested = swimmer(FLOAT);
        breathe_for(&mut rested, &terrain, 1.0);
        note_departure(&mut ledger, &rested);
        assert!(ledger.is_empty());
    }

    #[test]
    fn swimming_teaches_swimming_six_seconds_a_roll() {
        let mut conn = swimmer(FLOAT);
        conn.swim_train_secs = water::SWIM_TRAIN_SECS - 0.1;
        assert_eq!(train(&mut conn), None, "not yet");
        assert!(conn.swim_train_secs > 0.0, "and the seconds are kept");
        // A roll lands one time in five at no skill: in two hundred rolls
        // one does.
        let mut learned = None;
        for _ in 0..200 {
            conn.swim_train_secs = water::SWIM_TRAIN_SECS;
            if let Some(score) = train(&mut conn) {
                learned = Some(score);
                break;
            }
            assert_eq!(conn.swim_train_secs, 0.0, "a roll spends the seconds");
        }
        assert_eq!(learned, Some(1));
        assert_eq!(conn.utility_skills.get("swimming"), Some(&1));
        assert!(conn.skills_dirty, "and the score is saved");
    }
}
