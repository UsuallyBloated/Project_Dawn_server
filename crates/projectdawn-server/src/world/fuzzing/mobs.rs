//! The mob soak: random chases through a mob's real AI step (`Entity::tick_ai`),
//! held to the rules of where a mob may be and how a fight with it may go. The
//! player soak (`super::walk`) has held the movement step since 2026-11-30;
//! nothing held the mobs until an integration test on 2026-12-12 found one
//! circling a crate for good below a player on its top, never giving up, and
//! open to a free kill from there. A chase is built from bytes on the player
//! soak's grounds (shelves, hills, cliffs, columns, crates, bridges, water): a
//! mob is set down as a spawn is (`Obstacles::place`), wounded and set on a
//! player who stands on the ground or on the highest top at a random spot and
//! moves now and then. The zone's own plate ends in mountains no mob or player
//! reaches (the walk-out tests), so a chase here is played on the plate: its
//! home and the player are on it, and a chase that takes the mob over the
//! plate's edge (where the soak's grounds drop to the floor with no face to
//! hold it) ends there and is counted. Every tick:
//!
//! * the mob's position is a number, out of every solid it meets, never in
//!   swimming depth (a land mob wades and stops at a shore), on a floor (the
//!   ground or a standable top) and never climbed onto more than a step;
//! * it swings only at a target within its reach (1.2 times its melee range,
//!   in three dimensions, the attack state's own hysteresis): never at a
//!   player on a perch above it;
//! * a chase of a player who has not moved ends (it reaches them, gives up or
//!   leashes) within a bound: a mob that cannot reach its target does not
//!   chase it for good, where a player on a perch could chip it down;
//! * a walk home ends at home, at full health;
//! * a door it opens is one it was held at, and no door shuts on it.
//!
//! Half the mobs open doors (`MobTemplate::opens_doors`), and the doors shut by
//! themselves as the door step has them do (tick/doors.rs).
//!
//! `cargo +nightly fuzz run mob_chase` is the coverage-guided run.

use super::*;
use crate::world::doors::DOOR_CLOSE_SECS;
use crate::world::entity::{EnemyState, Entity};
use crate::world::zones::MobTemplate;
use crate::world::MOB_STUCK_SECS;

/// How long a chase runs: long enough for a mob to give up, walk home and be
/// pulled again, and for a player to stand on one perch past every bound.
const MAX_CHASE_TICKS: u32 = 2_400;
/// The player's id on the mob's lists.
const PLAYER: u64 = 1;
/// How far a player's feet are from where a mob's swing is measured to them:
/// the attack state's own reach (`tick_attack`, 1.2 times the melee range),
/// with a hair for floats.
const REACH_SLACK: f32 = 1.2;
/// How long a chase of a player who has not moved may run, past the time the
/// straight line to them takes at the mob's speed three times over: the
/// stuck clock twice (a mob held, cleared by a metre of progress, held again)
/// and a little.
pub(super) fn chase_bound(dist: f32, speed: f32) -> f32 {
    dist / speed * 3.0 + 2.0 * MOB_STUCK_SECS + 5.0
}

/// What the chases did, so the test can require that they reached the rules.
#[derive(Debug, Default, Clone, Copy)]
pub struct ChaseReport {
    pub ticks: u64,
    /// Chases begun (each pull, a re-pull from home included).
    pub chases: u64,
    /// Swings at the player.
    pub swings: u64,
    /// Chases that ended in giving up or leashing (a walk home begun).
    pub gave_up: u64,
    /// Walks home that ended at home, healed.
    pub healed_home: u64,
    /// Ticks the mob spent evading.
    pub evading: u64,
    /// Ticks the player spent on a top over the ground.
    pub player_on_top: u64,
    /// Ticks the mob spent on a top over the ground.
    pub mob_on_top: u64,
    /// Chases ended because the mob left the plate.
    pub off_plate: u64,
    /// Doors the mob had opened.
    pub doors_opened: u64,
    /// Doors that shut by themselves again.
    pub doors_shut: u64,
    /// Ticks the mob spent in an open doorway.
    pub mob_in_a_doorway: u64,
}

/// A creature of the soaks: one to which a shut door is wall.
pub(super) fn template(speed: f32, aggro: f32) -> MobTemplate {
    MobTemplate {
        name: "Soak".into(),
        level: 1,
        hp: 100.0,
        dmg: 5,
        xp: 0,
        speed,
        aggro,
        leash: None,
        melee_range: None,
        attack_interval: None,
        named_id: None,
        faction: None,
        alignment: None,
        faction_hit: None,
        opens_doors: Some(false),
        assist: None,
    }
}

/// Where a player stands: at a random spot, on the ground or on the highest
/// top over it (as a player who climbed there would), set clear of solids as
/// a login is; afloat at the floating height over swimming depth.
pub(super) fn draw_player(
    u: &mut arbitrary::Unstructured,
    terrain: &Terrain,
) -> arbitrary::Result<Vec3f> {
    let (x, z) = draw_on_plate(u, terrain)?;
    let high = u.ratio(1u8, 2u8)?;
    let asked = Vec3f {
        x,
        y: if high { 1_000.0 } else { terrain.ground(x, z) },
        z,
    };
    let mut at = terrain.obstacles().place(terrain, asked);
    if let Some(float) = terrain.float_height(at.x, at.z) {
        if at.y <= float {
            at.y = float;
        }
    }
    Ok(at)
}

/// A point on the plate, at least a body's width in from its edge.
pub(super) fn draw_on_plate(
    u: &mut arbitrary::Unstructured,
    terrain: &Terrain,
) -> arbitrary::Result<(f32, f32)> {
    let (min_x, min_z) = terrain.min_corner();
    let extent = terrain.grid_size() as f32 * terrain.cell_size();
    let inset = (2.0 * BODY_RADIUS).min(extent * 0.25);
    let span = extent - 2.0 * inset;
    let x = min_x + inset + span * f32::from(u.int_in_range(0..=16u8)?) / 16.0;
    let z = min_z + inset + span * f32::from(u.int_in_range(0..=16u8)?) / 16.0;
    Ok((x, z))
}

/// The ground's solids and one or two tall standable blocks, two to five
/// metres over the ground under them: perches a mob cannot reach from beside
/// them (its reach is 1.8 m) and cannot climb, the crates and roofs that every
/// solid's being a floor made of the zone's scenery (2026-12-11). The player
/// soak's grounds stop at 1.6 m, which a mob reaches from beside.
pub(super) fn with_perches(
    u: &mut arbitrary::Unstructured,
    terrain: Terrain,
) -> arbitrary::Result<Terrain> {
    let obstacles = terrain.obstacles();
    let mut prisms: Vec<Prism> = (0..obstacles.len())
        .filter_map(|i| obstacles.prism(i))
        .collect();
    for _ in 0..u.int_in_range(1..=2u8)? {
        let (cx, cz) = draw_on_plate(u, &terrain)?;
        let half_x = f32::from(u.int_in_range(2..=12u8)?) * 0.25;
        let half_z = f32::from(u.int_in_range(2..=12u8)?) * 0.25;
        let (x0, z0, x1, z1) = (cx - half_x, cz - half_z, cx + half_x, cz + half_z);
        let (low, high) = ground_under(&terrain, x0, z0, x1, z1);
        let rise = *u.choose(&[2.0f32, 2.6, 3.5, 5.0])?;
        let mut block = Prism::rect(x0, z0, x1, z1, low - 1.0, high + rise);
        block.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
        prisms.push(block);
    }
    let Ok(perched) = Obstacles::from_prisms(&prisms) else {
        return Ok(terrain);
    };
    let terrain = terrain.with_obstacles(Arc::new(perched));
    let dry = tops_out_of_the_water(&terrain);
    Ok(terrain.with_obstacles(Arc::new(dry)))
}

/// A wall with a door in it across the way from the mob's home to the player,
/// most of the time: the doorway up to three metres to one side of the straight
/// line, and wall enough either side that the door is the shorter way.
pub(super) fn with_a_door_between(
    u: &mut arbitrary::Unstructured,
    terrain: &Terrain,
    home: Vec3f,
    player: Vec3f,
) -> arbitrary::Result<Terrain> {
    let (dx, dz) = (player.x - home.x, player.z - home.z);
    if u.len() < DOOR_BYTES || dx.hypot(dz) < 4.0 || !u.ratio(3u8, 4u8)? {
        return Ok(terrain.clone());
    }
    let along_x = dz.abs() > dx.abs();
    let part = f32::from(u.int_in_range(4..=12u8)?) / 16.0;
    let aside = f32::from(u.int_in_range(-12..=12i8)?) * 0.25;
    let (cx, cz) = (home.x + dx * part, home.z + dz * part);
    let wall = DoorWall {
        at: if along_x {
            (cx + aside, cz)
        } else {
            (cx, cz + aside)
        },
        way: *u.choose(&[0.55f32, 0.55, 1.0, 1.7])?,
        wings: f32::from(u.int_in_range(4..=16u8)?) * 0.5,
        along_x,
    };
    Ok(with_door_walls(terrain, &[wall]))
}

/// Whether a land mob's feet at `pos` are in swimming depth.
pub(super) fn in_swimming_depth(terrain: &Terrain, pos: Vec3f) -> bool {
    terrain
        .float_height(pos.x, pos.z)
        .is_some_and(|float| pos.y <= float + 0.05)
}

/// Where a land mob may be after a tick that took it from `before` to `after`
/// (the mob soaks' rule for every tick of every mob): its position a number,
/// out of swimming depth, out of every solid it meets (when it was before:
/// `free_before`), on a floor, and no higher than a step and the slope allow
/// at `speed` (unless its stuck clock `warped` it home). Returns whether it
/// stands on a top. `what` says what was going on, for the panic.
pub(super) fn where_a_mob_may_be(
    terrain: &Terrain,
    before: Vec3f,
    after: Vec3f,
    free_before: bool,
    warped: bool,
    speed: f32,
    what: &dyn Fn() -> String,
) -> bool {
    assert!(
        after.x.is_finite() && after.y.is_finite() && after.z.is_finite(),
        "a position that is not a number, {}",
        what()
    );
    assert!(
        !in_swimming_depth(terrain, after),
        "a land mob in swimming depth, {}",
        what()
    );
    // Out of every solid that meets the body where it ends, at the height
    // it ends at (a top it stood on is a wall from the ground below it).
    // A mob is set down clear (`place`), so this holds from the first
    // tick; the player soak judges by the height a step began at, which
    // would let a mob off a top end inside that top's side.
    if free_before {
        assert!(
            terrain
                .obstacles()
                .is_free_at(P2::of(after), BODY_RADIUS, Span::on_foot(after.y)),
            "a mob inside a solid it meets, {}",
            what()
        );
    }
    let ground = terrain.ground(after.x, after.z);
    let on_top = on_a_top(terrain, after.x, after.z, after.y);
    assert!(
        (after.y - ground).abs() <= WALK_EPS || on_top,
        "a mob on no floor (the ground is {ground}), {}",
        what()
    );
    let climb = STEP
        + speed * TICK_DT.as_secs_f32() * SLOPE_LIMIT_DEG.to_radians().tan() * (1.0 + SLOPE_SLACK)
        + WALK_EPS;
    assert!(
        warped || after.y - before.y <= climb,
        "a mob climbed {} m in a tick, {}",
        after.y - before.y,
        what()
    );
    on_top
}

struct Chase {
    terrain: Terrain,
    mob: Entity,
    player: Vec3f,
    speed: f32,
    start: Instant,
    tick: u32,
    /// When the present chase began, and how far off the player was then.
    chase_since: Option<(u32, f32)>,
    /// When the present walk home began, and how far off home was then.
    leash_since: Option<(u32, f32)>,
    /// The doors standing open, and the tick each was opened on.
    open_since: HashMap<u16, u32>,
    report: ChaseReport,
}

impl Chase {
    fn now(&self) -> Instant {
        self.start + TICK_DT * self.tick
    }

    fn secs(&self, ticks: u32) -> f32 {
        ticks as f32 * TICK_DT.as_secs_f32()
    }

    /// The player moves: a chase of them starts its clock again.
    fn move_player(&mut self, to: Vec3f) {
        self.player = to;
        if self.mob.state == EnemyState::Chase {
            self.chase_since = Some((self.tick, self.mob.pos.xz_distance_to(to)));
        }
    }

    /// The doors that have stood open long enough shut, or wait for whoever is
    /// in the doorway; and none shuts on the mob or the player.
    fn shut_doors(&mut self) {
        let obstacles = self.terrain.obstacles();
        let bodies = [self.mob.pos, self.player];
        let free = |at: Vec3f| obstacles.is_free_at(P2::of(at), BODY_RADIUS, Span::on_foot(at.y));
        let (tick, was_free) = (self.tick, bodies.map(free));
        let mut shut = 0;
        self.open_since.retain(|&id, since| {
            let open_for = (tick - *since) as f32 * TICK_DT.as_secs_f32();
            if open_for < DOOR_CLOSE_SECS
                || doorway_held(obstacles, id, &bodies.map(Passer::standing))
            {
                return true;
            }
            assert!(obstacles.set_open(id, false), "door {id} was shut already");
            shut += 1;
            false
        });
        self.report.doors_shut += shut;
        for (at, was) in bodies.into_iter().zip(was_free) {
            assert!(
                !was || free(at),
                "a door shut on a body at {at:?}\non {:?}",
                self.terrain
            );
        }
    }

    fn step(&mut self) {
        self.shut_doors();
        let terrain = &self.terrain;
        let before = self.mob.pos;
        let state_before = self.mob.state;
        let free_before =
            terrain
                .obstacles()
                .is_free_at(P2::of(before), BODY_RADIUS, Span::on_foot(before.y));
        let now = self.now();
        // No door is wall to a mob that stands in its doorway, wherever the
        // player has just gone: its next step would put it out of the leaf
        // as out of any solid, further than it steps.
        assert!(
            !matches!(state_before, EnemyState::Chase | EnemyState::Attack)
                || !self.mob.walled_in_a_doorway(terrain, self.player),
            "tick {}: a door is wall to a mob standing in its doorway at {before:?} \
             ({state_before:?}, shunning {:?}), the player at {:?}\non {:?}",
            self.tick,
            self.mob.shuns,
            self.player,
            self.terrain
        );
        // How long the mob's stuck clock had run: a walk home held for
        // MOB_STUCK_SECS warps it home (`tick_leash`).
        let stuck_for = self
            .mob
            .stuck
            .map(|c| now.duration_since(c.since).as_secs_f32());
        let events = self.mob.tick_ai(
            &[(PLAYER, self.player)],
            &[],
            &[],
            TICK_DT.as_secs_f32(),
            now,
            terrain,
        );
        let after = self.mob.pos;
        let state = self.mob.state;
        self.report.ticks += 1;
        if let Some(door) = self.mob.held_at_door.take() {
            assert!(
                self.mob.mob.opens_doors(),
                "a mob that opens no doors asked for door {door}"
            );
            // Held at it: its leaf is within a step of a body's width.
            assert!(
                terrain
                    .obstacles()
                    .door(door)
                    .is_some_and(|d| after.xz_distance_to(d.middle) < 3.0),
                "the mob at {after:?} asked for door {door}, which it is not at"
            );
            assert!(
                terrain.obstacles().set_open(door, true),
                "the mob was held at door {door}, which stands open"
            );
            self.open_since.insert(door, self.tick);
            self.report.doors_opened += 1;
        }
        if in_an_open_doorway(terrain, after) {
            self.report.mob_in_a_doorway += 1;
        }
        if !self.terrain.on_plate(after.x, after.z) {
            self.report.off_plate += 1;
            self.tick = MAX_CHASE_TICKS;
            return;
        }
        let what = || {
            format!(
                "tick {}: the mob from {before:?} ({state_before:?}) to {after:?} ({state:?}), \
                 home {:?}, the player at {:?}\non {:?}",
                self.tick, self.mob.spawn_pos, self.player, self.terrain
            )
        };

        // Warped home by its stuck clock on a walk home: from anywhere, onto
        // its home.
        let home_floor = terrain.support_vec(self.mob.spawn_pos, 0.0);
        let warped = state_before == EnemyState::Leash
            && after.distance_to(home_floor) < 1e-4
            && stuck_for.is_some_and(|s| s >= MOB_STUCK_SECS - 1e-3);
        let on_top = where_a_mob_may_be(
            terrain,
            before,
            after,
            free_before,
            warped,
            self.speed,
            &what,
        );
        if let Some(hit) = events.hit {
            assert_eq!(hit.target, PLAYER);
            let reach = self.mob.pos.distance_to(self.player);
            assert!(
                reach <= self.mob.melee_range() * REACH_SLACK + 0.01,
                "a swing from {reach:.2} m, past the mob's reach, {}",
                what()
            );
            self.report.swings += 1;
        }
        if self.mob.is_evading(now) {
            self.report.evading += 1;
        }
        if on_top {
            self.report.mob_on_top += 1;
        }
        if on_a_top(terrain, self.player.x, self.player.z, self.player.y) {
            self.report.player_on_top += 1;
        }

        // The chase's clock.
        if state == EnemyState::Chase && state_before != EnemyState::Chase {
            self.report.chases += 1;
            if state_before != EnemyState::Attack {
                self.chase_since = Some((self.tick, after.xz_distance_to(self.player)));
            }
        }
        if state != EnemyState::Chase && state != EnemyState::Attack {
            self.chase_since = None;
        }
        if state == EnemyState::Attack {
            // Reached them: a chase that starts again from here starts anew.
            self.chase_since = None;
        }
        if state == EnemyState::Chase && self.chase_since.is_none() {
            self.chase_since = Some((self.tick, after.xz_distance_to(self.player)));
        }
        if let Some((since, dist)) = self.chase_since {
            let bound = chase_bound(dist, self.speed);
            assert!(
                self.secs(self.tick - since) <= bound,
                "a chase of a player who has not moved ran past {bound:.1} s \
                 ({dist:.1} m off when it began), {}",
                what()
            );
        }

        // The walk home's clock, and its end: home, healed.
        if state == EnemyState::Leash && state_before != EnemyState::Leash {
            self.report.gave_up += 1;
            self.leash_since = Some((self.tick, after.xz_distance_to(self.mob.spawn_pos)));
        }
        if state_before == EnemyState::Leash && state != EnemyState::Leash {
            if state == EnemyState::Idle {
                assert!(
                    self.mob.hp == self.mob.max_hp,
                    "home without healing ({} of {}), {}",
                    self.mob.hp,
                    self.mob.max_hp,
                    what()
                );
                self.report.healed_home += 1;
                // Hurt again, so the next walk home has something to heal.
                self.mob.hp = self.mob.max_hp * 0.5;
            }
            self.leash_since = None;
        }
        if let Some((since, dist)) = self.leash_since {
            let bound = chase_bound(dist, self.speed);
            assert!(
                self.secs(self.tick - since) <= bound,
                "a walk home ran past {bound:.1} s ({dist:.1} m to go when it began), {}",
                what()
            );
        }
        self.tick += 1;
    }
}

fn play(u: &mut arbitrary::Unstructured, chase: &mut Chase) -> arbitrary::Result<()> {
    while chase.tick < MAX_CHASE_TICKS {
        // Now and then the player moves (a run elsewhere, a climb onto a top,
        // a jump down): a stand of two to twenty seconds, or of a minute (on a
        // perch, out of reach: longer than any chase may run), then another
        // spot.
        let stand = if u.ratio(1u8, 2u8)? {
            1_200
        } else {
            u.int_in_range(40..=400u32)?
        };
        for _ in 0..stand {
            if chase.tick >= MAX_CHASE_TICKS {
                return Ok(());
            }
            chase.step();
        }
        let to = draw_player(u, &chase.terrain)?;
        chase.move_player(to);
    }
    Ok(())
}

/// One chase from the fuzzer's bytes (above). Panics on a broken rule.
pub fn mob_chase(data: &[u8]) -> ChaseReport {
    let mut input = arbitrary::Unstructured::new(data);
    let Ok(terrain) = draw_ground(&mut input) else {
        return ChaseReport::default();
    };
    let Ok(terrain) = with_perches(&mut input, terrain) else {
        return ChaseReport::default();
    };
    let Ok((x, z)) = draw_on_plate(&mut input, &terrain) else {
        return ChaseReport::default();
    };
    let home = terrain.obstacles().place(
        &terrain,
        Vec3f {
            x,
            y: terrain.ground(x, z),
            z,
        },
    );
    // A land mob's home is dry (camps and wanderers are set on dry ground),
    // on the plate, and clear of every solid: `place` gives up and hands
    // back the nearest clear point only where it finds no floor in reach,
    // which the soak's packed perches can make and the zone's ground never
    // does (every camp spawn and wanderer spot is held clear by the zone's
    // own tests). A home inside a solid would put a warped mob in one.
    if in_swimming_depth(&terrain, home)
        || !terrain.on_plate(home.x, home.z)
        || !terrain
            .obstacles()
            .is_free_at(P2::of(home), BODY_RADIUS, Span::on_foot(home.y))
    {
        return ChaseReport::default();
    }
    let Ok(speed) = input.choose(&[1.5f32, 2.5, 3.0, 4.5, 6.0]).copied() else {
        return ChaseReport::default();
    };
    let Ok(aggro) = input.choose(&[0.5f32, 10.0, 25.0]).copied() else {
        return ChaseReport::default();
    };
    let Ok(player) = draw_player(&mut input, &terrain) else {
        return ChaseReport::default();
    };
    // The doors last, so an input from before there were any plays out as it
    // did; and only where neither of them stands in the new walls.
    let Ok(opens_doors) = input.ratio(1u8, 2u8) else {
        return ChaseReport::default();
    };
    let Ok(walled) = with_a_door_between(&mut input, &terrain, home, player) else {
        return ChaseReport::default();
    };
    let clear = [home, player].into_iter().all(|at| {
        walled
            .obstacles()
            .is_free_at(P2::of(at), BODY_RADIUS, Span::on_foot(at.y))
    });
    let terrain = if clear { walled } else { terrain };
    let start = Instant::now();
    let template = MobTemplate {
        opens_doors: Some(opens_doors),
        assist: None,
        ..template(speed, aggro)
    };
    let mut mob = Entity::from_spawn(0, home, template, start);
    // Wounded, and pulled: the player hit it.
    mob.hp = mob.max_hp * 0.5;
    mob.threat.insert(PLAYER, 10.0);
    mob.target = Some(PLAYER);
    mob.transition(EnemyState::Chase, start);
    let mut chase = Chase {
        terrain,
        mob,
        player,
        speed,
        start,
        tick: 0,
        chase_since: None,
        leash_since: None,
        open_since: HashMap::new(),
        report: ChaseReport {
            chases: 1,
            ..ChaseReport::default()
        },
    };
    chase.chase_since = Some((0, chase.mob.pos.xz_distance_to(player)));
    let _ = play(&mut input, &mut chase);
    chase.report
}

#[cfg(test)]
mod tests {
    use rand::{RngCore, SeedableRng};

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Chases the coverage-guided fuzzer found breaking a rule, each played
    /// again in every `cargo test` once its fault was fixed.
    #[test]
    fn the_chases_the_fuzzer_found_keep_the_rules() {
        // A mob beside a crate whose top is a step over the spot, the ground
        // falling away toward it: each step was slid straight back where it
        // began and judged clear, so the mob stood there for good, neither
        // giving up nor evading (2026-12-12).
        // The same crate a step over the spot, three steps toward the target
        // and a fourth slid back past the start: a loop of clear steps.
        //
        // Held along a wall, a metre closer, back out and held again, a lap
        // of five seconds that cleared the stuck clock every time.
        //
        // Through a door to somebody, who leaves; back through it after them,
        // standing open; and they are back where they stood with the mob in
        // the doorway: the door it had gone through was wall to it again, and
        // one step put it out of the leaf, 0.9 m up a steep bank (2026-12-24).
        const FOUND: [&[u8]; 4] = [
            &[
                0x00, 0x52, 0x09, 0x00, 0x00, 0x01, 0x29, 0x00, 0xc9, 0xfe, 0xff, 0xff, 0xff, 0x09,
                0x7c, 0x50, 0x21,
            ],
            &[
                0x91, 0x4c, 0xf2, 0x00, 0x19, 0xff, 0x5a, 0x19, 0x80, 0xff, 0xff, 0xff, 0xff, 0xff,
                0xff, 0xbc, 0x09, 0x7e, 0x49, 0x4d, 0x30, 0x3b,
            ],
            &[
                0xcb, 0xda, 0x25, 0x25, 0xb5, 0xb5, 0xb5, 0xb5, 0xbd, 0x5b, 0x09, 0x00, 0x00, 0xff,
                0x17, 0xff, 0x27, 0x61, 0xe4, 0x01, 0xc2, 0xff,
            ],
            &[
                0x5a, 0x41, 0xbe, 0xc9, 0x04, 0x04, 0xc9, 0x5a, 0x09, 0x3a, 0x00, 0x50, 0xf6, 0xff,
                0xf5, 0xf6, 0x00, 0x5a, 0x09, 0x3a, 0x00, 0x00, 0x09, 0x3a, 0x00, 0x40, 0xf6, 0xff,
                0xff, 0xff, 0xf6, 0xf5, 0x00, 0x28, 0xff, 0xff, 0xff, 0xff, 0xaf, 0xff, 0x00, 0x03,
                0x09, 0x4e, 0xff, 0xff, 0xff, 0xff, 0x3a, 0x00, 0x40, 0xf6, 0x00, 0x00, 0x09, 0x6e,
                0xff, 0xff, 0xff, 0x43, 0x09, 0x00, 0x00, 0xf6, 0xff, 0x40, 0xf6, 0xff, 0xff, 0xff,
                0xf5, 0xf6, 0x03,
            ],
        ];
        for bytes in FOUND {
            super::mob_chase(bytes);
        }
    }

    /// Random chases (above) through a mob's real AI step: in every tick of
    /// every one the mob is out of every solid and every water it cannot
    /// wade, on a floor it stepped onto, swinging only within reach, never
    /// chasing a player who stands still for longer than the stuck clock
    /// allows, and home healed after every walk home. More on request, the
    /// first thousand the same ones: `PD_SOAK_CHASES=20000 cargo test --release
    /// random_chases`. A failure prints the chase's bytes;
    /// `PD_SOAK_CHASE_HEX=<bytes>` plays that one alone.
    #[test]
    fn random_chases_never_break_the_rules_of_a_fight_with_a_mob() {
        if let Ok(asked) = std::env::var("PD_SOAK_CHASE_HEX") {
            let bytes: Vec<u8> = asked
                .as_bytes()
                .chunks(2)
                .filter_map(|pair| {
                    std::str::from_utf8(pair)
                        .ok()
                        .and_then(|h| u8::from_str_radix(h, 16).ok())
                })
                .collect();
            super::mob_chase(&bytes);
            return;
        }
        let mut rng = rand::rngs::StdRng::seed_from_u64(0x0050_445f_4d4f_4253);
        let mut buf: Vec<u8> = Vec::with_capacity(1024);
        let mut total = super::ChaseReport::default();
        let chases = std::env::var("PD_SOAK_CHASES")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map_or(1_000, |asked| asked.max(1_000));
        for i in 0..chases {
            buf.clear();
            buf.resize(96 + (rng.next_u32() as usize) % 400, 0);
            rng.fill_bytes(&mut buf);
            let r = match std::panic::catch_unwind(|| super::mob_chase(&buf)) {
                Ok(r) => r,
                Err(why) => {
                    eprintln!("chase {i} failed; PD_SOAK_CHASE_HEX={}", hex(&buf));
                    std::panic::resume_unwind(why);
                }
            };
            total.ticks += r.ticks;
            total.chases += r.chases;
            total.swings += r.swings;
            total.gave_up += r.gave_up;
            total.healed_home += r.healed_home;
            total.evading += r.evading;
            total.player_on_top += r.player_on_top;
            total.mob_on_top += r.mob_on_top;
            total.off_plate += r.off_plate;
            total.doors_opened += r.doors_opened;
            total.doors_shut += r.doors_shut;
            total.mob_in_a_doorway += r.mob_in_a_doorway;
        }
        // The soak means nothing if the mobs never reached anyone, never
        // gave up and never went home: it has to have swung, been held and
        // evaded, given up, walked home and healed, many times, with the
        // player up on tops and the mob on them too.
        let enough = total.ticks > 600_000
            && total.chases > 800
            && total.swings > 6_000
            && total.gave_up > 250
            && total.healed_home > 250
            && total.evading > 50_000
            && total.player_on_top > 30_000
            && total.mob_on_top > 3_000
            && total.doors_opened > 40
            && total.doors_shut > 40
            && total.mob_in_a_doorway > 1_500;
        assert!(
            enough,
            "the chases did not go where the rules bite: {total:?}"
        );
    }
}
