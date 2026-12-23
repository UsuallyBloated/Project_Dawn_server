//! The keep-away soak: random fights with a mob that can never get to the
//! people it is after, held to what such a place is worth: one second.
//!
//! The mob soak (`mobs.rs`) sets a mob on a player who stands still between
//! moves, and a move starts its bound again, so it could not see what a player
//! who never stands still for long is worth out of reach. That was found by
//! hand on 2026-12-22: a mob under a bridge whose target paced it, or on a
//! point of land with a swimmer going round, or under a gorge's rim, was open
//! to every blow for seconds at a time, and some of them for good.
//!
//! A fight is built from bytes on the mob soak's grounds (shelves, hills,
//! cliffs, solids, water, tall perches) with a wide deck to walk under. Where
//! the mob can ever get to is worked out first, by a flood of its own steps
//! from its home, and one or two players are put where no place it can get to
//! is within its reach. From there they stand, walk, run, swim and hop as the
//! bytes say, never leaving such places, and strike the mob in every tick a
//! blow would land. From the first tick the mob is held, or is under the deck
//! somebody stands on:
//!
//! * a blow lands in no more than one second's ticks, however they move and
//!   however many they are (rule C5: `EVADE_GRACE_SECS`, once a fight), and
//!   the mob gives up and walks home in the stuck clock's time for each;
//! * unless one of them has stood on the ground (a terrace, a far bank, a
//!   spot shut in by solids). A mob that has come round the end of a wall runs
//!   at them in the open as it would at anyone, and only finds the last gap
//!   too narrow when it gets there: it may be struck for as long as it takes
//!   to come as much nearer to each of them as it has, and for a second more,
//!   and a metre nearer starts the giving up again. Nobody lives on that: it
//!   is a few seconds a fight, and never the same metre twice.
//!
//! What a mob may do is asked of its own step; whether a place is out of
//! reach is worked out here, and nothing here asks the evade rule's own
//! question (`Entity::cut_off_from`), so a hole in that one shows. Before a
//! fight is called broken, and when a mob comes free of its clock with nobody
//! on the ground to run at, the map is drawn again with finer steps
//! (`Places::FINE`): along a steep slope there can be a way between two of the
//! coarse one's eight, and a mob that can get to somebody may be struck.
//!
//! A runner no mob is ever held by (round and round the rim of a pit it is in
//! the middle of) is not counted: a mob that is running free after somebody
//! faster is kited, as it is on open ground.
//!
//! `cargo +nightly fuzz run mob_keep_away` is the coverage-guided run.

use super::mobs::{draw_on_plate, draw_player, in_swimming_depth, template, with_perches};
use super::*;
use crate::world::entity::{EnemyState, Entity};
use crate::world::{EVADE_GRACE_SECS, MOB_STUCK_SECS};

/// How long a fight runs at most: two minutes.
const MAX_TICKS: u32 = 2_400;
/// The ids of the two players on the mob's lists.
const PLAYERS: [u64; 2] = [1, 2];
/// The widest ground played on: the flood is a map of all of it.
const MAX_EXTENT: f32 = 30.0;
/// The most places a flood keeps before the ground is passed over.
const MAX_PLACES: usize = 60_000;
/// How much further off than a mob's reach a player keeps from every place
/// the flood kept: the mob may stand anywhere in a square, not only where the
/// flood stood in it.
const FLOOD_MARGIN: f32 = 0.75;
/// The ticks of the second a place out of reach is worth, and two for its
/// edges.
const GRACE_TICKS: u32 = (EVADE_GRACE_SECS * 20.0) as u32 + 2;

/// What the fights did, so the test can require that they reached the rule.
#[derive(Debug, Default, Clone, Copy)]
pub struct KeepAwayReport {
    pub ticks: u64,
    /// Fights with somebody out of reach.
    pub fights: u64,
    /// Those with two of them.
    pub in_twos: u64,
    /// Fights in which the mob was held or came under the deck.
    pub held: u64,
    /// Ticks from then on in which a blow landed, all told, and the most of
    /// them in one fight.
    pub open: u64,
    pub most_open: u32,
    /// Fights the mob gave up.
    pub gave_up: u64,
    /// Times one of two drew the mob off the other.
    pub drawn: u64,
    /// Ticks from the first hold on in which a player moved.
    pub on_the_move: u64,
    /// Ticks from the first hold on with a player afloat, on a top, and on
    /// the ground (a terrace, a far bank); and with the mob under a deck one
    /// of them stood on.
    pub afloat: u64,
    pub on_top: u64,
    pub on_ground: u64,
    pub under_deck: u64,
    /// Fights ended because the mob walked off the plate, and because it got
    /// within reach of them by a way the flood had missed (a gap too narrow
    /// for its squares).
    pub off_plate: u64,
    pub misjudged: u64,
}

/// Where the mob can get to: one place in each square of the flood.
struct Places {
    /// By squares wider than a reach and its margin.
    near: HashMap<(i32, i32), Vec<Vec3f>>,
    seen: std::collections::HashSet<(i32, i32, i32)>,
    kept: usize,
    /// Takes the flood's steps.
    walker: Entity,
    look: Look,
}

/// How closely a flood looks: the length of its steps in metres (it keeps one
/// place in each square that wide) and how many ways it tries from each place.
#[derive(Clone, Copy)]
struct Look {
    step: f32,
    ways: usize,
}

impl Places {
    const SQUARE: f32 = 3.0;
    /// Every fight's map.
    const COARSE: Look = Look { step: 0.5, ways: 8 };
    /// The second look at a fight that seems to break the rule.
    const FINE: Look = Look {
        step: 0.25,
        ways: 32,
    };

    fn square(p: Vec3f) -> (i32, i32) {
        (
            (p.x / Self::SQUARE).floor() as i32,
            (p.z / Self::SQUARE).floor() as i32,
        )
    }

    /// Whether any place is within `dist` of `p` (no more than a square).
    fn within(&self, p: Vec3f, dist: f32) -> bool {
        let (cx, cz) = Self::square(p);
        (-1..=1).any(|dx| {
            (-1..=1).any(|dz| {
                self.near
                    .get(&(cx + dx, cz + dz))
                    .is_some_and(|at| at.iter().any(|q| q.distance_to(p) <= dist))
            })
        })
    }

    /// Everywhere a mob at `home` can walk to. `None` when the ground is too
    /// much to map.
    fn flood(terrain: &Terrain, home: Vec3f, start: Instant, look: Look) -> Option<Self> {
        let mut places = Self {
            near: HashMap::new(),
            seen: std::collections::HashSet::new(),
            kept: 0,
            walker: Entity::from_spawn(0, home, template(2.5, 10.0), start),
            look,
        };
        places.grow(terrain, home).then_some(places)
    }

    /// Adds `from` and everywhere it leads to by the mob's own step, so many
    /// ways from each place it gets to: from its home, and from anywhere it
    /// turns out to have got to by a way the flood's longer steps missed.
    /// False when that is too much to map.
    fn grow(&mut self, terrain: &Terrain, from: Vec3f) -> bool {
        let Look { step, ways } = self.look;
        let key = |p: Vec3f| {
            (
                (p.x / step).floor() as i32,
                (p.z / step).floor() as i32,
                (p.y / 0.5).round() as i32,
            )
        };
        self.seen.insert(key(from));
        let mut queue = vec![from];
        while let Some(at) = queue.pop() {
            self.near.entry(Self::square(at)).or_default().push(at);
            self.kept += 1;
            if self.kept > MAX_PLACES {
                return false;
            }
            for k in 0..ways {
                let (sin, cos) = (k as f32 / ways as f32 * std::f32::consts::TAU).sin_cos();
                let toward = Vec3f {
                    x: at.x + cos * 2.0,
                    y: at.y,
                    z: at.z + sin * 2.0,
                };
                let to = self.walker.step_from(terrain, at, toward, step);
                // Off the plate is not on the way to anywhere on it: a
                // fight that takes the mob there ends.
                if terrain.on_plate(to.x, to.z) && self.seen.insert(key(to)) {
                    queue.push(to);
                }
            }
        }
        true
    }
}

/// A wide deck over the ground: three to twelve metres by one and a half to
/// six, its underside a head and more over the highest ground under it, its
/// top out of a mob's reach from there. Half the grounds have one.
fn with_deck(u: &mut arbitrary::Unstructured, terrain: Terrain) -> arbitrary::Result<Terrain> {
    if !u.ratio(1u8, 2u8)? {
        return Ok(terrain);
    }
    let (cx, cz) = draw_on_plate(u, &terrain)?;
    let long = f32::from(u.int_in_range(3..=12u8)?) * 0.5;
    let wide = f32::from(u.int_in_range(3..=12u8)?) * 0.25;
    let (half_x, half_z) = if u.arbitrary()? {
        (long, wide)
    } else {
        (wide, long)
    };
    let (x0, z0, x1, z1) = (cx - half_x, cz - half_z, cx + half_x, cz + half_z);
    let (_, high) = ground_under(&terrain, x0, z0, x1, z1);
    let base = high + *u.choose(&[2.2f32, 2.7, 3.5])?;
    let mut deck = Prism::rect(x0, z0, x1, z1, base, base + 0.4);
    deck.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
    let obstacles = terrain.obstacles();
    let mut prisms: Vec<Prism> = (0..obstacles.len())
        .filter_map(|i| obstacles.prism(i))
        .collect();
    prisms.push(deck);
    let Ok(decked) = Obstacles::from_prisms(&prisms) else {
        return Ok(terrain);
    };
    let terrain = terrain.with_obstacles(Arc::new(decked));
    let dry = tops_out_of_the_water(&terrain);
    Ok(terrain.with_obstacles(Arc::new(dry)))
}

/// One player out of the mob's reach, and what they are doing.
struct Away {
    id: u64,
    /// Where they stand or float.
    at: Vec3f,
    heading: f32,
    pace: f32,
    hopping: bool,
    /// Ticks left of what they are doing, and of the hop they are in.
    left: u32,
    hop: u32,
}

impl Away {
    /// The next thing they do: stand (a cast), walk, swim, run or run hasted
    /// one of sixteen ways, for a quarter of a second to four.
    fn next_leg(&mut self, u: &mut arbitrary::Unstructured) -> arbitrary::Result<()> {
        self.heading = std::f32::consts::TAU * f32::from(u.int_in_range(0..=15u8)?) / 16.0;
        self.pace = *u.choose(&[0.0f32, 2.0, 3.5, 5.0, 5.0, 6.5])?;
        self.hopping = u.ratio(1u8, 6u8)?;
        self.left = u.int_in_range(5..=80u32)?;
        Ok(())
    }

    /// One tick of it, never to a place the mob could reach them in: at the
    /// edge of those they turn back. Where the mob sees them.
    fn step(&mut self, terrain: &Terrain, safe: impl Fn(Vec3f) -> bool) -> Vec3f {
        self.left = self.left.saturating_sub(1);
        if self.pace > 0.0 {
            let far = self.pace * TICK_DT.as_secs_f32();
            let (x, z) = (
                self.at.x + self.heading.cos() * far,
                self.at.z + self.heading.sin() * far,
            );
            match stands_at(terrain, self.at, x, z).filter(|to| safe(*to)) {
                Some(to) => self.at = to,
                None => self.heading += std::f32::consts::PI,
            }
        }
        // A jump's arc, as the server flies it: fourteen ticks.
        self.hop = if self.hopping || self.hop > 0 {
            (self.hop + 1) % 14
        } else {
            0
        };
        let s = self.hop as f32 * TICK_DT.as_secs_f32();
        let up = Vec3f {
            y: self.at.y + (7.0 * s - 10.0 * s * s).max(0.0),
            ..self.at
        };
        if safe(up) {
            up
        } else {
            self.at
        }
    }
}

/// Where a player at `from` is after a step to (x, z): afloat over swimming
/// depth, or on the floor there if that is no more than a step up or down and
/// they have room on it. `None` where they cannot go, or would fall.
fn stands_at(terrain: &Terrain, from: Vec3f, x: f32, z: f32) -> Option<Vec3f> {
    if !terrain.on_plate(x, z) {
        return None;
    }
    let y = floor_at(terrain, x, z, from.y, STEP);
    if let Some(float) = terrain.float_height(x, z).filter(|float| y <= *float) {
        return Some(Vec3f { x, y: float, z });
    }
    let to = Vec3f { x, y, z };
    let room = terrain
        .obstacles()
        .is_free_at(P2::new(x, z), BODY_RADIUS, Span::on_foot(y));
    ((y - from.y).abs() <= STEP && room).then_some(to)
}

/// Whether `under` has its feet under a deck `over` stands on: worked out
/// from the pieces of the ground's scenery themselves.
fn under_the_deck_of(pieces: &[Prism], under: Vec3f, over: Vec3f) -> bool {
    pieces.iter().any(|p| {
        p.flags & FLAG_STAND != 0
            && (p.top - over.y).abs() <= ON_TOP
            && p.base >= under.y + 2.0
            && holds(&p.corners, over.x, over.z)
            && holds(&p.corners, under.x, under.z)
    })
}

/// One fight from the fuzzer's bytes (above). Panics on a broken rule.
pub fn mob_keep_away(data: &[u8]) -> KeepAwayReport {
    let mut input = arbitrary::Unstructured::new(data);
    fight(&mut input).unwrap_or_default()
}

fn fight(u: &mut arbitrary::Unstructured) -> arbitrary::Result<KeepAwayReport> {
    let nothing = Ok(KeepAwayReport::default());
    let terrain = draw_ground(u)?;
    if terrain.grid_size() as f32 * terrain.cell_size() > MAX_EXTENT {
        return nothing;
    }
    let terrain = with_perches(u, terrain)?;
    let terrain = with_deck(u, terrain)?;
    let (x, z) = draw_on_plate(u, &terrain)?;
    let home = terrain.obstacles().place(
        &terrain,
        Vec3f {
            x,
            y: terrain.ground(x, z),
            z,
        },
    );
    // A home as the mob soak has it: dry, on the plate, clear of solids.
    if in_swimming_depth(&terrain, home)
        || !terrain.on_plate(home.x, home.z)
        || !terrain
            .obstacles()
            .is_free_at(P2::of(home), BODY_RADIUS, Span::on_foot(home.y))
    {
        return nothing;
    }
    let speed = *u.choose(&[1.5f32, 2.5, 3.0, 4.5, 6.0])?;
    let start = Instant::now();
    let mut mob = Entity::from_spawn(0, home, template(speed, 10.0), start);
    let Some(mut places) = Places::flood(&terrain, home, start, Places::COARSE) else {
        return nothing;
    };
    let keep = mob.melee_range() + FLOOD_MARGIN;
    let safe = |places: &Places, p: Vec3f| terrain.on_plate(p.x, p.z) && !places.within(p, keep);

    // One or two players, each where the mob cannot reach them.
    let mut away: Vec<Away> = Vec::new();
    for id in PLAYERS
        .into_iter()
        .take(if u.ratio(1u8, 3u8)? { 2 } else { 1 })
    {
        for _ in 0..12 {
            let at = draw_player(u, &terrain)?;
            if safe(&places, at) {
                away.push(Away {
                    id,
                    at,
                    heading: 0.0,
                    pace: 0.0,
                    hopping: false,
                    left: 0,
                    hop: 0,
                });
                break;
            }
        }
    }
    let Some(first) = away.first() else {
        return nothing;
    };
    let mut report = KeepAwayReport {
        fights: 1,
        in_twos: u64::from(away.len() > 1),
        ..KeepAwayReport::default()
    };
    mob.target = Some(first.id);
    for a in &away {
        mob.threat.insert(a.id, 10.0);
    }
    mob.transition(EnemyState::Chase, start);

    let pieces: Vec<Prism> = {
        let all = terrain.obstacles();
        (0..all.len()).filter_map(|i| all.prism(i)).collect()
    };
    // The tick the mob was first held or came under the deck.
    let mut since: Option<u32> = None;
    let mut open = 0u32;
    // Whether one of them has stood on the ground since; and of each one it
    // has been after since, how far off they were at first and at the least.
    let mut on_foot = false;
    let mut came: HashMap<u64, (f32, f32)> = HashMap::new();
    // Whether its clock ran after the tick before.
    let mut clock = false;
    for tick in 1..=MAX_TICKS {
        let now = start + TICK_DT * tick;
        let mut targets = Vec::with_capacity(2);
        for a in &mut away {
            if a.left == 0 && a.next_leg(u).is_err() {
                // Out of bytes: they stand where they are to the end.
                (a.pace, a.hopping, a.left) = (0.0, false, u32::MAX);
            }
            targets.push((a.id, a.step(&terrain, |p| safe(&places, p))));
        }
        let _ = mob.tick_ai(&targets, &[], &[], TICK_DT.as_secs_f32(), now, &terrain);
        report.ticks += 1;
        if !terrain.on_plate(mob.pos.x, mob.pos.z) {
            report.off_plate = 1;
            return Ok(report);
        }
        // Somewhere the flood had not been: it goes on from there, and the
        // fight with it if they are out of reach of that too.
        let known = places.within(mob.pos, FLOOD_MARGIN) || places.grow(&terrain, mob.pos);
        if mob.state == EnemyState::Attack || !known || away.iter().any(|a| !safe(&places, a.at)) {
            report.misjudged = 1;
            return Ok(report);
        }
        let under = away
            .iter()
            .any(|a| mob.target == Some(a.id) && under_the_deck_of(&pieces, mob.pos, a.at));
        if since.is_none() && (mob.stuck.is_some() || under) {
            since = Some(tick);
            report.held = 1;
        }
        if mob.state != EnemyState::Chase {
            report.gave_up = u64::from(since.is_some());
            break;
        }
        let Some(since) = since else { continue };
        for (id, at) in targets.iter().filter(|t| mob.target == Some(t.0)) {
            let off = mob.pos.distance_to(*at);
            let (_, least) = came.entry(*id).or_insert((off, off));
            *least = least.min(off);
        }
        report.on_the_move += u64::from(away.iter().any(|a| a.pace > 0.0));
        report.under_deck += u64::from(under);
        for a in &away {
            if in_swimming_depth(&terrain, a.at) {
                report.afloat += 1;
            } else if on_a_top(&terrain, a.at.x, a.at.z, a.at.y) {
                report.on_top += 1;
            } else {
                report.on_ground += 1;
                on_foot = true;
            }
        }
        // Whether it can get to one of them after all, by a closer look.
        let looked_again = |mob: &Entity| {
            Places::flood(&terrain, mob.pos, start, Places::FINE)
                .is_some_and(|fine| away.iter().any(|a| !safe(&fine, a.at)))
        };
        // A mob that comes free of its clock with nobody on the ground to run
        // at may have found a way the coarse map lacks (down a steep bank to
        // somebody swimming past the foot of it).
        let came_free = clock && mob.stuck.is_none();
        clock = mob.stuck.is_some();
        if came_free && !on_foot && looked_again(&mob) {
            report.misjudged = 1;
            return Ok(report);
        }
        let what = || {
            format!(
                "tick {tick}, held since {since}: the mob ({speed} m/s) at {:?} after {:?}, \
                 stuck {:?}, home {home:?}, the players at {targets:?}\non {terrain:?}",
                mob.pos, mob.target, mob.stuck
            )
        };
        if !mob.is_evading(now) {
            open += 1;
            // Coming so much nearer, twice over: it does not run straight,
            // and they do not stand still.
            let nearer: f32 = came.values().map(|(first, least)| first - least).sum();
            let coming = 2.0 * nearer / (speed * TICK_DT.as_secs_f32());
            let worth = if on_foot {
                2 * GRACE_TICKS + coming as u32
            } else {
                GRACE_TICKS
            };
            if open > worth && looked_again(&mob) {
                report.misjudged = 1;
                return Ok(report);
            }
            assert!(
                open <= worth,
                "open to people it cannot reach for {open} ticks, {}",
                what()
            );
            // Everyone strikes while it is open, which puts whoever was
            // given up on back on its list.
            for a in &away {
                *mob.threat.entry(a.id).or_insert(0.0) += 10.0;
                *mob.aggro.entry(a.id).or_insert(0.0) += 10.0;
            }
        }
        // Now and then the one it is not after draws it (a taunt, a heal).
        if away.len() > 1 && !u.is_empty() && u.ratio(1u8, 24u8)? {
            let most = mob.threat.values().copied().fold(0.0f32, f32::max);
            if let Some(other) = away.iter().find(|a| mob.target != Some(a.id)) {
                if let Some(hate) = mob.threat.get_mut(&other.id) {
                    *hate = most * 1.5 + 1.0;
                    report.drawn += 1;
                }
            }
        }
        // (Each turn from one to the other starts the giving up again.)
        let goes = away.len() as f32 + report.drawn as f32;
        let limit = MOB_STUCK_SECS * goes + EVADE_GRACE_SECS;
        let late = !on_foot && (tick - since) as f32 * TICK_DT.as_secs_f32() > limit;
        if late && looked_again(&mob) {
            report.misjudged = 1;
            return Ok(report);
        }
        assert!(!late, "it has not given up in {limit} s, {}", what());
    }
    report.open = u64::from(open);
    report.most_open = open;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use rand::{RngCore, SeedableRng};

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Fights that broke the rule, each played again in every `cargo test`
    /// since its fault was fixed.
    #[test]
    fn the_keep_aways_that_broke_the_rule_keep_it() {
        const FOUND: [&str; 3] = [
            // Two people shut in behind one wall, moving about: each time the
            // mob gave up on one it was open for a tick before the other was
            // its goal, and what landed then put the first back on its list.
            // It never went home (the soak's first find, 2026-12-22).
            "b6c73280c224c4c8b9cd8c7d255beb2228321236aaebec50412f10a2ac0cb742924c844cc3e824be\
             9044f479bba52ba946844b4052aaa1b897ec",
            // Somebody shut in behind a wall whose end sends the mob back
            // along it: open all the way back, two and a half seconds.
            "730a2ea5d716e28ebf5c036c7046d4a96377e7f2ad9f9e57b114aceb9d793184ad7002564e92b996\
             3453b2dd7e5959143491ad41ac2f559124d442791efa0cb088584b3bab67d323ec",
            "26c2a997daaea7e2a09b89e569579020a4633b2ab79d810b905f105a85e6c226b5dc858758c5b1cc\
             dcb3535f713c427d60f7b7d5c34c20b98f3f0b3e70",
        ];
        for asked in FOUND {
            let r = super::mob_keep_away(&unhex(asked));
            assert_eq!((r.fights, r.held, r.gave_up), (1, 1, 1), "{r:?}");
            assert!(r.most_open <= super::GRACE_TICKS, "{r:?}");
        }
    }

    fn unhex(asked: &str) -> Vec<u8> {
        asked
            .as_bytes()
            .chunks(2)
            .filter_map(|pair| {
                std::str::from_utf8(pair)
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
            })
            .collect()
    }

    /// Random fights (above) with a mob that can never get to the people it
    /// is after: whatever they do up there, out there or over there, a blow
    /// of theirs lands in one second's ticks and no more, and the mob goes
    /// home. More on request, the first the same ones:
    /// `PD_SOAK_KEEP_AWAYS=20000 cargo test --release random_keep_aways`. A
    /// failure prints the fight's bytes; `PD_SOAK_KEEP_AWAY_HEX=<bytes>` plays
    /// that one alone.
    #[test]
    fn random_keep_aways_are_worth_one_second() {
        const EVERY_DAY: usize = 300;
        if let Ok(asked) = std::env::var("PD_SOAK_KEEP_AWAY_HEX") {
            println!("{:?}", super::mob_keep_away(&unhex(&asked)));
            return;
        }
        let mut rng = rand::rngs::StdRng::seed_from_u64(0x0050_445f_4b45_4550);
        let mut buf: Vec<u8> = Vec::with_capacity(1024);
        let mut total = super::KeepAwayReport::default();
        let fights = std::env::var("PD_SOAK_KEEP_AWAYS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map_or(EVERY_DAY, |asked| asked.max(EVERY_DAY));
        for i in 0..fights {
            buf.clear();
            buf.resize(96 + (rng.next_u32() as usize) % 300, 0);
            rng.fill_bytes(&mut buf);
            let r = match std::panic::catch_unwind(|| super::mob_keep_away(&buf)) {
                Ok(r) => r,
                Err(why) => {
                    eprintln!("fight {i} failed; PD_SOAK_KEEP_AWAY_HEX={}", hex(&buf));
                    std::panic::resume_unwind(why);
                }
            };
            total.ticks += r.ticks;
            total.fights += r.fights;
            total.in_twos += r.in_twos;
            total.held += r.held;
            total.open += r.open;
            total.most_open = total.most_open.max(r.most_open);
            total.gave_up += r.gave_up;
            total.drawn += r.drawn;
            total.on_the_move += r.on_the_move;
            total.afloat += r.afloat;
            total.on_top += r.on_top;
            total.on_ground += r.on_ground;
            total.under_deck += r.under_deck;
            total.off_plate += r.off_plate;
            total.misjudged += r.misjudged;
        }
        // The soak means nothing if nobody was ever out of reach, or stood
        // still there, or if the mobs were never held: people on tops, on the
        // mob's own roof, in the water and across it, on the move, and mobs
        // that gave them up.
        let enough = total.fights > 80
            && total.in_twos > 12
            && total.held > 75
            && total.gave_up > 60
            && total.on_the_move > 9_000
            && total.on_top > 9_000
            && total.under_deck > 3_500
            && total.on_ground > 4_000
            && total.afloat > 800
            && total.misjudged * 10 < total.fights;
        assert!(
            enough,
            "the fights did not go where the rule bites: {total:?}"
        );
    }
}
