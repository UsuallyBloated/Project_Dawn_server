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
//! cliffs, solids, water, tall perches) with a wide deck to walk under, and
//! one in eight with a wall right across it. Where the mob can ever get to is
//! worked out first, by a flood of its own steps from its home, and one or two
//! players are put where no place it can get to is within its reach. From
//! there they stand, walk, run, swim and hop as the bytes say, never leaving
//! such places, and strike the mob in every tick a blow would land. They use
//! what else a player has, too (`Wiles::All`): they taunt it off each other;
//! step within its reach for a tick and out again, or in and out from one
//! tick to the next, or stay until it has swung at them; come down into the
//! open for a moment and go back; and stun, mez, root and snare it whenever
//! that would land.
//!
//! A hold runs from the first tick the mob is held, or is under the deck
//! somebody stands on, or is turned aside by anything on its way to somebody
//! on a top no straight line leads to, or is turned off one of them onto the
//! other, until it swings at one of them, has had one of them in the open to
//! run at for a second (`STUCK_CLEAN_SECS`), or goes home. (They strike it and
//! draw it off each other from the first tick on. When only the mob's own
//! clock began a hold, a mob that was never held showed nothing: one that slid
//! round a rock after somebody on top of it, and one turned back each time
//! before it got to either of two, were open for good, and were found by
//! reading; the review of 2026-12-23.) In one hold (rule C5):
//!
//! * a blow lands in no more than one second's ticks (`EVADE_GRACE_SECS`),
//!   however they move, however many they are and whatever they do to it, and
//!   it gives up and walks home in the stuck clock's time for each time it
//!   was turned from one to another. Coming down into the open is no way to
//!   strike one that evades either, until they have been there for half a
//!   second (`EVADE_REFUSAL_RECENT_SECS`);
//! * those are all its ticks, where they are on a top; all in which nothing
//!   but solids is between it and whoever it is after (a wall, a pen, a house:
//!   the ground lets it straight at them); all from the tick on in which the
//!   ground itself first stopped it (a gorge's rim, a far bank, the shore
//!   beside a swimmer); and all from the first time on that it was turned off
//!   one of them, whatever is in the way: a mob turned off somebody it cannot
//!   get to looks the whole way to the next (`Entity::kept_off`);
//! * which leaves a mob that has bumped something and runs on at somebody the
//!   ground will keep it from, and has not yet. It is as open as it is to
//!   anybody on its way: for two seconds, for twice as long as it takes to
//!   come as much nearer to each of them as it has, and all through a root;
//!   and a metre nearer starts the giving up again. Once it has run straight
//!   at one of them for a whole second it is held no more, if it has not been
//!   drawn off the other. Nobody lives on that: it is a few seconds a fight,
//!   and never the same metre twice.
//!
//! What a mob may do is asked of its own step; whether a place is out of
//! reach is worked out here, and nothing here asks the evade rule's own
//! questions (`Entity::cut_off_from`, `Entity::own_walk`), so a hole in
//! those shows. The map has gaps: along a steep slope there can be a way
//! between two of its eight, and a mob that can get to somebody may be struck.
//! So before a fight is called broken, and whenever the mob comes free of its
//! clock or takes a step it counts as clear, a fresh one is sent at each of
//! them from where it is (`sent_at`), and at the first two of those the map is
//! drawn again with finer steps (`Places::FINE`). Fights with such a way in
//! them are passed over, and counted; the test holds them to a few in a
//! hundred, so that no fault can hide by it.
//!
//! A runner no mob is ever held by (round and round the rim of a pit it is in
//! the middle of) is not counted: a mob that is running free after somebody
//! faster is kited, as it is on open ground.
//!
//! One fight in eight has doors on the ground and a mob that opens them
//! (`MobTemplate::opens_doors`): a house round its home or round a spot, with
//! a door or more in its walls, or a wall or two with a door in it. Where
//! such a mob can ever get to is asked with every door open, and from one
//! side of a door it gets to the other; the fight is fought with the doors as
//! they stand, opened when the mob asks and shut again by themselves as the
//! door step has it (tick/doors.rs). A door is opened where the mob's own walk
//! through it gets to somebody, and here no walk does: one it opens all the
//! same, for somebody down in the open for a moment or by a fault, leads it
//! to no more than its second. (No fight had a door before 2026-12-23, when a
//! creature on its way round a house to the door was found open to every
//! blow for six seconds, by a test of one house.)
//!
//! `cargo +nightly fuzz run mob_keep_away` is the coverage-guided run.

use super::mobs::{draw_on_plate, draw_player, in_swimming_depth, template, with_perches};
use super::*;
use crate::world::doors::DOOR_CLOSE_SECS;
use crate::world::entity::{ActiveCc, CcKind, EnemyState, Entity, OnItsWay, StuckClock};
use crate::world::zones::MobTemplate;
use crate::world::{EVADE_GRACE_SECS, EVADE_REFUSAL_RECENT_SECS, MOB_STUCK_SECS, STUCK_CLEAN_SECS};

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
/// The same of the finer second look: no more than that a place could be
/// struck from. (Looked at as widely as the first, it passed a broken fight
/// over whenever a finer place was a little nearer, with the mob still most
/// of a metre out of reach of anybody.)
const FINE_MARGIN: f32 = 0.35;
/// The ticks of the second a place out of reach is worth, and two for its
/// edges.
const GRACE_TICKS: u32 = (EVADE_GRACE_SECS * 20.0) as u32 + 2;
/// The ticks an evading mob goes on evading for after the last one that held
/// it.
const RECENT_TICKS: u32 = (EVADE_REFUSAL_RECENT_SECS * 20.0) as u32;
/// The ticks of running free after which a mob is held no more.
const CLEAN_TICKS: u32 = (STUCK_CLEAN_SECS * 20.0) as u32;

/// What else than moving about and striking the players do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wiles {
    /// A taunt now and then. The fights that broke the rule before there was
    /// more are played again as they were found, and only they.
    #[cfg_attr(not(test), allow(dead_code))]
    Taunts,
    /// Everything the header says.
    All,
}

/// What the fights did, so the test can require that they reached the rule.
#[derive(Debug, Default, Clone, Copy)]
pub struct KeepAwayReport {
    pub ticks: u64,
    /// Fights with somebody out of reach.
    pub fights: u64,
    /// Those with two of them.
    pub in_twos: u64,
    /// Holds; and those that began with a step turned aside that did not start
    /// the mob's own clock, and with a turn from one of them to the other.
    pub held: u64,
    pub by_touch: u64,
    pub by_turn: u64,
    /// Ticks of them in which a blow landed, all told, and the most of them
    /// in one hold.
    pub open: u64,
    pub most_open: u32,
    /// Fights the mob gave up.
    pub gave_up: u64,
    /// Times one of two drew the mob off the other.
    pub drawn: u64,
    /// Times somebody touched its reach and was gone, went in and out of it
    /// tick by tick, stayed until it swung, and came down into the open for a
    /// moment.
    pub touches: u64,
    pub dances: u64,
    pub swings: u64,
    pub dips: u64,
    /// Stuns and mezzes, roots, and snares that landed on a mob in a hold.
    pub frozen: u64,
    pub rooted: u64,
    pub snared: u64,
    /// Ticks from the first hold on in which a player moved.
    pub on_the_move: u64,
    /// Ticks of a hold with a player afloat, on a top, on the ground beyond
    /// a face or water, and shut in by solids; and with the mob under a deck
    /// one of them stood on.
    pub afloat: u64,
    pub on_top: u64,
    pub beyond: u64,
    pub shut_in: u64,
    pub under_deck: u64,
    /// Holds in which the ground stopped the mob with nobody shut in.
    pub by_ground: u64,
    /// Fights with doors on the ground and a mob that opens them; the doors
    /// it had opened for it; and its ticks on the way to a doorway.
    pub with_doors: u64,
    pub doors_opened: u64,
    pub to_a_door: u64,
    /// Fights that ended because the mob walked off the plate; because it got
    /// within reach of somebody; because the ground was too much to map; and
    /// because a closer look found it a way to one of them.
    pub off_plate: u64,
    pub reached: u64,
    pub unmapped: u64,
    pub looked: u64,
}

/// The creature of a fight: one that opens doors, where the ground has them.
pub(super) fn creature(speed: f32, opens: bool) -> MobTemplate {
    MobTemplate {
        opens_doors: Some(opens),
        assist: None,
        ..template(speed, 10.0)
    }
}

/// The ground with doors of its own, all standing open or all shut (a copy
/// of a ground shares its doors with it). Where a mob that opens doors can
/// ever get to is asked with them open.
pub(super) fn with_doors_of_its_own(terrain: &Terrain, open: bool) -> Terrain {
    let all = terrain.obstacles();
    let prisms: Vec<Prism> = (0..all.len()).filter_map(|i| all.prism(i)).collect();
    let Ok(own) = Obstacles::from_prisms(&prisms) else {
        return terrain.clone();
    };
    for id in 0..own.door_count() as u16 {
        own.set_open(id, open);
    }
    terrain.clone().with_obstacles(Arc::new(own))
}

/// Where the mob can get to: one place in each square of the flood.
struct Places {
    /// All of them, in the order they were found.
    all: Vec<Vec3f>,
    /// By squares wider than a reach and its margin.
    near: HashMap<(i32, i32), Vec<Vec3f>>,
    seen: std::collections::HashSet<(i32, i32, i32)>,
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
            all: Vec::new(),
            near: HashMap::new(),
            seen: std::collections::HashSet::new(),
            walker: Entity::from_spawn(0, home, template(2.5, 10.0), start),
            look,
        };
        (places.grow(terrain, home) && places.through_doors(terrain)).then_some(places)
    }

    /// From one side of an open door to the other, wherever it has got to
    /// one of them: the flood's steps are too long to find every doorway,
    /// and a mob that opens doors makes for them. False when that is too
    /// much to map. (No ground has an open door but the one a mob that opens
    /// them is mapped on.)
    fn through_doors(&mut self, terrain: &Terrain) -> bool {
        /// How far before a door and beyond it a body stands, past its own
        /// edge and half the leaf.
        const CLEAR: f32 = 0.2;
        let obstacles = terrain.obstacles();
        loop {
            let mut grew = false;
            for id in obstacles.open_doors() {
                let Some(door) = obstacles.door(id) else {
                    continue;
                };
                let off = door.thick + BODY_RADIUS + CLEAR;
                let sides = [-1.0f32, 1.0].map(|k| {
                    let x = door.middle.x + door.through.x * off * k;
                    let z = door.middle.z + door.through.z * off * k;
                    Vec3f {
                        x,
                        y: terrain.ground(x, z),
                        z,
                    }
                });
                let stands = |at: Vec3f| {
                    terrain.on_plate(at.x, at.z)
                        && !in_swimming_depth(terrain, at)
                        && obstacles.is_free_at(P2::of(at), BODY_RADIUS, Span::on_foot(at.y))
                };
                let got_to = sides.map(|at| self.within(at, 1.0));
                for (at, other) in [(sides[0], got_to[1]), (sides[1], got_to[0])] {
                    if other && !self.within(at, self.look.step) && stands(at) {
                        if !self.grow(terrain, at) {
                            return false;
                        }
                        grew = true;
                    }
                }
            }
            if !grew {
                return true;
            }
        }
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
            self.all.push(at);
            if self.all.len() > MAX_PLACES {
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

/// A wall from edge to edge of the ground, too high to be stepped onto and no
/// higher than that from the highest ground under it: with two people behind
/// it, far apart along it, a mob runs at them down the length of it.
fn with_wall(u: &mut arbitrary::Unstructured, terrain: Terrain) -> arbitrary::Result<Terrain> {
    let (min_x, min_z) = terrain.min_corner();
    let extent = terrain.grid_size() as f32 * terrain.cell_size();
    let at = extent * f32::from(u.int_in_range(4..=12u8)?) / 16.0;
    let (x0, z0, x1, z1) = if u.arbitrary()? {
        (
            min_x - 1.0,
            min_z + at,
            min_x + extent + 1.0,
            min_z + at + 0.2,
        )
    } else {
        (
            min_x + at,
            min_z - 1.0,
            min_x + at + 0.2,
            min_z + extent + 1.0,
        )
    };
    let (low, high) = ground_under(&terrain, x0, z0, x1, z1);
    let mut wall = Prism::rect(x0, z0, x1, z1, low - 1.0, high + 1.1);
    wall.flags = FLAG_WALK | FLAG_SIGHT | if u.arbitrary()? { FLAG_STAND } else { 0 };
    let obstacles = terrain.obstacles();
    let mut prisms: Vec<Prism> = (0..obstacles.len())
        .filter_map(|i| obstacles.prism(i))
        .collect();
    prisms.push(wall);
    let Ok(walled) = Obstacles::from_prisms(&prisms) else {
        return Ok(terrain);
    };
    let terrain = terrain.with_obstacles(Arc::new(walled));
    let dry = tops_out_of_the_water(&terrain);
    Ok(terrain.with_obstacles(Arc::new(dry)))
}

/// Doors on the ground, for a mob that opens them: two times in three a
/// house, four walls three metres high round the mob's home or round a spot
/// anywhere, with a door in one or more of them; else a wall or two with a
/// door in it, anywhere (the mob soak's).
fn with_doors_about(
    u: &mut arbitrary::Unstructured,
    terrain: &Terrain,
    home: Vec3f,
) -> arbitrary::Result<Terrain> {
    if u.ratio(1u8, 3u8)? {
        let mut walls = Vec::new();
        for _ in 0..u.int_in_range(1..=2u8)? {
            walls.push(DoorWall {
                at: draw_on_plate(u, terrain)?,
                way: *u.choose(&[0.55f32, 0.55, 1.0])?,
                wings: f32::from(u.int_in_range(2..=16u8)?) * 0.5,
                along_x: u.arbitrary()?,
            });
        }
        return Ok(with_door_walls(terrain, &walls));
    }
    let (cx, cz) = if u.arbitrary()? {
        (home.x, home.z)
    } else {
        draw_on_plate(u, terrain)?
    };
    let half_x = f32::from(u.int_in_range(6..=16u8)?) * 0.25;
    let half_z = f32::from(u.int_in_range(6..=16u8)?) * 0.25;
    let way = *u.choose(&[0.55f32, 0.55, 0.8])?;
    // Which of its four walls have a door: one at least.
    let doors = u.int_in_range(1..=15u8)?;
    const THICK: f32 = 0.15;
    let (low, high) = ground_under(
        terrain,
        cx - half_x - THICK,
        cz - half_z - THICK,
        cx + half_x + THICK,
        cz + half_z + THICK,
    );
    let (foot, head, top) = (low - 1.0, high + 2.3, high + 3.0);
    let obstacles = terrain.obstacles();
    let mut prisms: Vec<Prism> = (0..obstacles.len())
        .filter_map(|i| obstacles.prism(i))
        .collect();
    for side in 0..4u8 {
        // The wall's line, the half of its length, and whether it runs
        // along x.
        let (line, half, along_x) = match side {
            0 => (cx - half_x, half_z, false),
            1 => (cx + half_x, half_z, false),
            2 => (cz - half_z, half_x, true),
            _ => (cz + half_z, half_x, true),
        };
        let middle = if along_x { cx } else { cz };
        let outline = |from: f32, to: f32| {
            if along_x {
                (middle + from, line - THICK, middle + to, line + THICK)
            } else {
                (line - THICK, middle + from, line + THICK, middle + to)
            }
        };
        let mut wall = |from: f32, to: f32, base: f32| {
            let (x0, z0, x1, z1) = outline(from, to);
            let mut piece = Prism::rect(x0, z0, x1, z1, base, top);
            piece.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
            prisms.push(piece);
        };
        let ends = half + THICK;
        if doors & (1 << side) == 0 {
            wall(-ends, ends, foot);
            continue;
        }
        // The doorway anywhere along the wall that leaves a post either side.
        let room = (half - way - 0.3).max(0.0);
        let at = room * f32::from(u.int_in_range(-8..=8i8)?) / 8.0;
        wall(-ends, at - way, foot);
        wall(at + way, ends, foot);
        wall(at - way, at + way, head);
        let (x0, z0, x1, z1) = outline(at - way, at + way);
        prisms.push(Prism::door(x0, z0, x1, z1, foot, head));
    }
    let Ok(housed) = Obstacles::from_prisms(&prisms) else {
        return Ok(terrain.clone());
    };
    let housed = terrain.clone().with_obstacles(Arc::new(housed));
    let dry = tops_out_of_the_water(&housed);
    Ok(housed.with_obstacles(Arc::new(dry)))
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
    /// one of sixteen ways, for a quarter of a second to four. Out of bytes
    /// they stand where they are to the end. (The byte source never says it is
    /// empty: it answers with the least of what was asked, and everybody
    /// hopped on the spot.)
    fn next_leg(&mut self, u: &mut arbitrary::Unstructured, wiles: Wiles) -> arbitrary::Result<()> {
        if u.is_empty() && wiles == Wiles::All {
            (self.pace, self.hopping, self.left) = (0.0, false, u32::MAX);
            return Ok(());
        }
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

/// Whether `mob` went a whole step straight at the one it is after in the tick
/// that began with it at `from`.
fn ran_at_them(mob: &Entity, from: Vec3f, targets: &[(u64, Vec3f)]) -> bool {
    let Some((_, at)) = targets.iter().find(|t| mob.target == Some(t.0)) else {
        return false;
    };
    let snare = |cc: &ActiveCc| matches!(cc.kind, CcKind::Snare { .. });
    let snared = mob.active_cc.iter().any(snare);
    let step = mob.mob.speed * TICK_DT.as_secs_f32() * if snared { SNARED } else { 1.0 };
    let (dx, dz) = (mob.pos.x - from.x, mob.pos.z - from.z);
    let (tx, tz) = (at.x - from.x, at.z - from.z);
    let far = (tx * tx + tz * tz).sqrt();
    far > 0.0 && (dx * tx + dz * tz) / far >= 0.95 * step
}

/// Whether something turned `mob` aside in the tick that began with it at
/// `from`: it is not where a whole step straight at the one it is after would
/// have it.
fn turned_aside(mob: &Entity, from: Vec3f, targets: &[(u64, Vec3f)]) -> bool {
    let Some((_, at)) = targets.iter().find(|t| mob.target == Some(t.0)) else {
        return false;
    };
    let snare = |cc: &ActiveCc| matches!(cc.kind, CcKind::Snare { .. });
    let snared = mob.active_cc.iter().any(snare);
    let step = mob.mob.speed * TICK_DT.as_secs_f32() * if snared { SNARED } else { 1.0 };
    mob.pos.xz_distance_to(from.step_toward(*at, step)) > ON_TOP
}

/// Whether there is no dry ground a body can stand on within `reach` of
/// somebody at `at`. (One on a ledge or a low stone, or swimming by a bank,
/// with ground near enough to be struck from is kept from the mob, if they
/// are, by what lies between: a face, deep water, solids.)
fn nowhere_beside(terrain: &Terrain, at: Vec3f, reach: f32) -> bool {
    !(0..32).any(|k| {
        let (sin, cos) = (k as f32 / 32.0 * std::f32::consts::TAU).sin_cos();
        (1..=9).any(|ring| {
            let off = reach * ring as f32 / 9.0;
            let (x, z) = (at.x + cos * off, at.z + sin * off);
            let spot = Vec3f {
                x,
                y: terrain.ground(x, z),
                z,
            };
            spot.distance_to(at) <= reach
                && !in_swimming_depth(terrain, spot)
                && terrain
                    .obstacles()
                    .is_free_at(P2::new(x, z), BODY_RADIUS, Span::on_foot(spot.y))
        })
    })
}

/// Whether somebody at `at` is on a top that holds them up out of the reach of
/// anything on the ground beside it.
fn held_up(terrain: &Terrain, at: Vec3f, reach: f32) -> bool {
    on_a_top(terrain, at.x, at.z, at.y) && nowhere_beside(terrain, at, reach)
}

/// Whether a body is let down a straight line from `from` to within `reach` of
/// `to` by the ground and the tops it would walk on, whatever solids stand in
/// its way: a hand's breadth at a time, never up onto a face nor into swimming
/// depth.
pub(super) fn straight_down_to(terrain: &Terrain, from: Vec3f, to: Vec3f, reach: f32) -> bool {
    let len = from.xz_distance_to(to);
    let pieces = (len / 0.1).ceil().max(1.0) as usize;
    let mut at = from;
    for k in 1..=pieces {
        if at.distance_to(to) <= reach {
            return true;
        }
        let s = k as f32 / pieces as f32;
        let next = Vec3f {
            x: from.x + (to.x - from.x) * s,
            y: at.y,
            z: from.z + (to.z - from.z) * s,
        };
        if !terrain.foot_step_ok(at, next) {
            return false;
        }
        at = terrain.footing(at, next);
        if in_swimming_depth(terrain, at) {
            return false;
        }
    }
    at.distance_to(to) <= reach
}

/// Whether a straight line leads from `from` to dry room within `reach` of `to`
/// over the ground however steep or wet it is, and over the tops a walker would
/// step onto. (Where one does, what is between them besides solids is ground a
/// mob has not met until it has stopped it.)
fn straight_over_to(terrain: &Terrain, from: Vec3f, to: Vec3f, reach: f32) -> bool {
    let len = from.xz_distance_to(to);
    let pieces = (len / 0.1).ceil().max(1.0) as usize;
    let mut at = from;
    for k in 0..=pieces {
        let s = k as f32 / pieces as f32;
        let next = Vec3f {
            x: from.x + (to.x - from.x) * s,
            y: at.y,
            z: from.z + (to.z - from.z) * s,
        };
        at = terrain.footing(at, next);
        let room = terrain
            .obstacles()
            .is_free_at(P2::of(at), BODY_RADIUS, Span::on_foot(at.y));
        if at.distance_to(to) <= reach && room && !in_swimming_depth(terrain, at) {
            return true;
        }
    }
    false
}

/// Everyone strikes it, which puts whoever was given up on back on its list,
/// and ends a mez.
fn strike(mob: &mut Entity, away: &[Away]) {
    for a in away {
        *mob.threat.entry(a.id).or_insert(0.0) += 10.0;
        *mob.aggro.entry(a.id).or_insert(0.0) += 10.0;
    }
    mob.clear_mez();
}

/// The one it is not after draws it off the other (a taunt, a heal). False
/// when there is nobody to do it.
fn taunt(mob: &mut Entity, away: &[Away]) -> bool {
    let most = mob.threat.values().copied().fold(0.0f32, f32::max);
    let hate = away
        .iter()
        .find(|a| mob.target != Some(a.id))
        .and_then(|other| mob.threat.get_mut(&other.id));
    let Some(hate) = hate else { return false };
    *hate = most * 1.5 + 1.0;
    true
}

/// How fast a mob runs, metres a second, and whether it opens doors.
pub(super) type Gait = (f32, bool);

/// How a mob fares that is sent at somebody (`sent_at`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Sent {
    /// It gets within its reach of them.
    There,
    /// It does not, and the ground stops it on the way.
    ByGround,
    /// It does not, and nothing but solids does.
    BySolids,
}

/// How a mob at `from`, fresh and unhindered, fares that is sent at somebody
/// who stands at `to`.
pub(super) fn sent_at(
    terrain: &Terrain,
    from: Vec3f,
    to: Vec3f,
    (speed, opens): Gait,
    start: Instant,
) -> Sent {
    sent_on(terrain, from, None, to, (speed, opens), start)
}

/// The same of one that is on its `way` along something that held it, as the
/// mob of the fight may be: round a wall by the end it has set off for, where
/// a fresh one would turn for the other.
///
/// A door it asks for is opened for it, on the ground it is sent on: one that
/// opens doors is sent on a ground with doors of its own
/// (`with_doors_of_its_own`), never on a fight's.
fn sent_on(
    terrain: &Terrain,
    from: Vec3f,
    way: Option<(f32, f32)>,
    to: Vec3f,
    gait: Gait,
    start: Instant,
) -> Sent {
    sent_with(terrain, from, to, gait, start, |mob| mob.detour = way)
}

fn sent_with(
    terrain: &Terrain,
    from: Vec3f,
    to: Vec3f,
    (speed, opens): Gait,
    start: Instant,
    set_off: impl FnOnce(&mut Entity),
) -> Sent {
    let (who, dt) = (PLAYERS[0], TICK_DT.as_secs_f32());
    let mut mob = Entity::from_spawn(0, from, creature(speed, opens), start);
    // (However far off they are: a leash is nothing that stands between them.)
    mob.mob.leash = Some(f32::INFINITY);
    mob.target = Some(who);
    mob.threat.insert(who, 10.0);
    mob.transition(EnemyState::Chase, start);
    set_off(&mut mob);
    for tick in 1..MAX_TICKS {
        let now = start + TICK_DT * tick;
        let by_ground = mob.held_by_ground;
        let _ = mob.tick_ai(&[(who, to)], &[], &[], dt, now, terrain);
        if let Some(door) = mob.held_at_door.take() {
            terrain.obstacles().set_open(door, true);
        }
        match mob.state {
            EnemyState::Chase => {}
            EnemyState::Attack => return Sent::There,
            _ if by_ground => return Sent::ByGround,
            _ => return Sent::BySolids,
        }
    }
    Sent::BySolids
}

/// Whether a mob at `from`, fresh and unhindered, gets within its reach of
/// somebody who stands at `to`.
pub(super) fn gets_to(
    terrain: &Terrain,
    from: Vec3f,
    to: Vec3f,
    gait: Gait,
    start: Instant,
) -> bool {
    sent_at(terrain, from, to, gait, start) == Sent::There
}

/// The same of one that is on its way already, as another is: along a wall by
/// the end that one has set off for, through the doorway it has lined up
/// before, at its pace.
pub(super) fn sent_as(
    terrain: &Terrain,
    from: Vec3f,
    way: OnItsWay,
    to: Vec3f,
    gait: Gait,
    start: Instant,
) -> Sent {
    sent_with(terrain, from, to, gait, start, |mob| mob.set_off_as(way))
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

/// What one of the two is up to besides (`Wiles::All`), in this tick.
#[derive(Debug, Clone, Copy)]
enum Trick {
    /// Within the mob's reach: for this one tick, or until it has swung.
    Touch { until_swung: bool, ticks: u32 },
    /// Within its reach in every other tick, for so many ticks yet.
    Dance { left: u32 },
    /// In the open, at a place the mob can get to, for so many ticks yet; and
    /// whether it evaded when they came down.
    Down { at: Vec3f, left: u32, evading: bool },
}

impl Trick {
    /// Whether whoever is up to it is somewhere else than their own place in
    /// this tick.
    fn elsewhere(self) -> bool {
        match self {
            Trick::Dance { left } => left % 2 == 1,
            Trick::Touch { .. } | Trick::Down { .. } => true,
        }
    }
}

/// Whether whoever `mob` is after is up to something in this tick.
fn tricked(trick: Option<(u64, Trick)>, mob: &Entity) -> bool {
    trick.is_some_and(|(id, _)| mob.target == Some(id))
}

/// A tick of a hold in which a blow landed: where the mob was and whoever it
/// was after, and which of the hold's counts it went into.
#[derive(Debug, Clone, Copy)]
struct Blow {
    from: Vec3f,
    at: Vec3f,
    by_ground: bool,
    turned: bool,
    walled: bool,
}

/// One hold (above), and what it has come to.
#[derive(Debug, Default, Clone)]
struct Hold {
    since: u32,
    open: u32,
    /// Somebody has stood on the ground in it, shut in by solids alone, or
    /// with a face or water between.
    shut_in: bool,
    beyond: bool,
    /// Since the ground itself first stopped the mob in it: that tick, and
    /// the ticks a blow landed in from then on.
    by_ground: Option<(u32, u32)>,
    /// How far off each of those it has been after was at first and at the
    /// least: on the map, and through the air, as it measures it itself
    /// (somebody hopping at a cliff's foot comes a metre nearer to a mob at
    /// the top of it).
    came: HashMap<u64, [(f32, f32); 2]>,
    /// How often it was turned from one to the other.
    drawn: u32,
    /// The ticks a blow landed in since the first of those turns, and those it
    /// landed in with nothing but solids between them (since it was last let go
    /// to go round those and would have met the ground there).
    since_turned: Option<u32>,
    walled: u32,
    /// Ticks in which it stood rooted, stunned or mezzed, how often that was
    /// done to it, and whether it was snared.
    still: u32,
    stills: u32,
    snared: bool,
    /// How often it had somebody in the open to run at for a moment, which
    /// starts the giving up again as a metre nearer does.
    dips: u32,
    /// How often its clock began again on somebody beyond the ground: a
    /// straight line to them there is, but for a solid on it that the ground
    /// lets nobody round.
    again: u32,
    /// The ticks a blow landed in.
    blows: Vec<Blow>,
}

impl Hold {
    /// The hold without the blows that landed while whoever the mob was after
    /// stood where a mob sent from its place `gets_to`: those landed in a fight
    /// like any other. (It stands rooted, one of two comes down to where it
    /// could walk to them, and the other strikes it from a rock: a root and a
    /// nuke, with somebody for it to come for.)
    fn less_the_fair(&self, gets_to: &dyn Fn(Vec3f, Vec3f) -> bool) -> Hold {
        let same = |a: Vec3f, b: Vec3f| a.distance_to(b) == 0.0;
        let mut less = self.clone();
        let mut asked: Vec<(Blow, bool)> = Vec::new();
        for blow in &self.blows {
            let known = asked
                .iter()
                .find(|(b, _)| same(b.from, blow.from) && same(b.at, blow.at));
            let fair = match known {
                Some((_, fair)) => *fair,
                None => {
                    let fair = gets_to(blow.from, blow.at);
                    asked.push((*blow, fair));
                    fair
                }
            };
            if !fair {
                continue;
            }
            less.open = less.open.saturating_sub(1);
            if let Some((_, open)) = less.by_ground.as_mut().filter(|_| blow.by_ground) {
                *open = open.saturating_sub(1);
            }
            if let Some(open) = less.since_turned.as_mut().filter(|_| blow.turned) {
                *open = open.saturating_sub(1);
            }
            less.walled = less.walled.saturating_sub(u32::from(blow.walled));
        }
        less
    }

    /// Whether it may have come round whatever it bumped and be running free
    /// at somebody, with ground between that has not stopped it yet. (Not one
    /// that was drawn off somebody it was kept from: the way to and fro between
    /// two of them is free, and leads to neither.)
    fn ground_unmet(&self) -> bool {
        self.drawn == 0 && self.by_ground.is_none()
    }

    /// How much nearer it has come to them, all told: on the map, and
    /// through the air.
    fn nearer(&self) -> [f32; 2] {
        let by = |how: usize| self.came.values().map(|off| off[how].0 - off[how].1).sum();
        [by(0), by(1)]
    }

    /// How many ticks a blow may land in, by now, of those `open` counts.
    fn worth(&self, speed: f32) -> u32 {
        if !self.shut_in && !self.beyond {
            return GRACE_TICKS;
        }
        // Coming so much nearer, twice over: it does not run straight, and
        // they do not stand still.
        let speed = speed * if self.snared { SNARED } else { 1.0 };
        let coming = 2.0 * self.nearer()[0] / (speed * TICK_DT.as_secs_f32());
        2 * GRACE_TICKS + coming as u32 + self.still
    }

    /// How long it may be before the mob gives up, in seconds.
    fn limit(&self, players: usize) -> f32 {
        let mut turns = (players as u32 + self.drawn + self.dips) as f32;
        let [_, nearer] = self.nearer();
        if self.shut_in {
            turns += nearer.ceil() + 2.0 * self.stills as f32;
        } else if self.beyond {
            turns += nearer.ceil().min(self.again as f32);
        }
        let still = if self.shut_in {
            self.still as f32 * TICK_DT.as_secs_f32()
        } else {
            0.0
        };
        MOB_STUCK_SECS * turns + EVADE_GRACE_SECS + still
    }
}

/// What a snare leaves a mob of its speed.
const SNARED: f32 = 0.5;

/// One fight from the fuzzer's bytes (above). Panics on a broken rule.
pub fn mob_keep_away(data: &[u8]) -> KeepAwayReport {
    let mut input = arbitrary::Unstructured::new(data);
    // (Said by the last byte, which nothing else reads before the others are
    // used up: the fights found before there were walls are the same ones yet.)
    let walled = data.last().is_some_and(|b| b % 8 == 5);
    // (And doors likewise: the fights found before there were any ended in
    // other bytes than these.)
    let doors = data.last().is_some_and(|b| b % 8 == 3);
    fight_from(&mut input, Wiles::All, walled, doors, None).unwrap_or_default()
}

/// One fight, drawn from `u`.
///
/// `doors`: the ground has doors on it and the mob opens them. `home`: where
/// the mob begins, given for a fight that was found: it keeps the home it was
/// found with, wherever a body asked for at the spot its bytes draw is put
/// today (`Obstacles::place`). `None` is that spot.
fn fight_from(
    u: &mut arbitrary::Unstructured,
    wiles: Wiles,
    walled: bool,
    doors: bool,
    home: Option<Vec3f>,
) -> arbitrary::Result<KeepAwayReport> {
    let nothing = Ok(KeepAwayReport::default());
    let terrain = draw_ground(u)?;
    if terrain.grid_size() as f32 * terrain.cell_size() > MAX_EXTENT {
        return nothing;
    }
    let terrain = with_perches(u, terrain)?;
    let terrain = with_deck(u, terrain)?;
    let terrain = if walled {
        with_wall(u, terrain)?
    } else {
        terrain
    };
    let (x, z) = draw_on_plate(u, &terrain)?;
    let home = home.unwrap_or_else(|| {
        terrain.obstacles().place(
            &terrain,
            Vec3f {
                x,
                y: terrain.ground(x, z),
                z,
            },
        )
    });
    let terrain = if doors {
        with_doors_about(u, &terrain, home)?
    } else {
        terrain
    };
    // Where the mob can ever get to: with every door open, if it opens them.
    let open = if doors {
        with_doors_of_its_own(&terrain, true)
    } else {
        terrain.clone()
    };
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
    let gait: Gait = (speed, doors);
    let mut mob = Entity::from_spawn(0, home, creature(speed, doors), start);
    let Some(mut places) = Places::flood(&open, home, start, Places::COARSE) else {
        return nothing;
    };
    let reach = mob.melee_range();
    let safe = |places: &Places, p: Vec3f| {
        terrain.on_plate(p.x, p.z) && !places.within(p, reach + FLOOD_MARGIN)
    };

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
        with_doors: u64::from(doors),
        ..KeepAwayReport::default()
    };
    // The doors standing open, and the tick each was opened in.
    let mut open_since: HashMap<u16, u32> = HashMap::new();
    mob.target = Some(first.id);
    for a in &away {
        mob.threat.insert(a.id, 10.0);
    }
    mob.transition(EnemyState::Chase, start);

    let pieces: Vec<Prism> = {
        let all = terrain.obstacles();
        (0..all.len()).filter_map(|i| all.prism(i)).collect()
    };
    // Where the mob could get to if nothing stood on the ground: whoever is
    // within reach of that is shut in by solids, and the ground itself keeps
    // it from anybody else who stands on it. Worked out when it is first held.
    let bare_ground = terrain.clone().with_obstacles(Arc::new(Obstacles::empty()));
    let mut bare: Option<Option<Places>> = None;
    let mut hold: Option<Hold> = None;
    // Its clock when they were last seen where they are kept, and for how many
    // ticks on end it has had somebody down in the open.
    let mut clock: Option<StuckClock> = None;
    let (mut down_for, mut off_them) = (0u32, 0u32);
    // And for how many it has run at somebody with nothing to stop it; and
    // whether its last step at one of them where they are kept was a clear one.
    let mut ran_for = 0u32;
    let mut was_clear = false;
    // What one of them is up to, and the ticks to the next taunt, trick and
    // hold spell.
    let mut trick: Option<(u64, Trick)> = None;
    let (mut taunt_in, mut trick_in, mut cc_in) = (12u32, 16u32, 10u32);
    // Which of them this fight has: a mob that has somebody in the open every
    // other second does not give up, and what the rest do could not be seen.
    let (touches, dips, spells) = match wiles {
        Wiles::Taunts => (false, false, false),
        Wiles::All => (u.arbitrary()?, u.ratio(1u8, 4u8)?, u.arbitrary()?),
    };
    for tick in 1..=MAX_TICKS {
        let now = start + TICK_DT * tick;
        // The door step's part (tick/doors.rs): a door shuts by itself, and
        // waits for whoever is in the doorway.
        if !open_since.is_empty() {
            let bodies: Vec<Passer> = std::iter::once(mob.pos)
                .chain(away.iter().map(|a| a.at))
                .map(Passer::standing)
                .collect();
            let obstacles = terrain.obstacles();
            open_since.retain(|&id, since| {
                let open_for = (tick - *since) as f32 * TICK_DT.as_secs_f32();
                if open_for < DOOR_CLOSE_SECS || doorway_held(obstacles, id, &bodies) {
                    return true;
                }
                obstacles.set_open(id, false);
                false
            });
        }
        let mut targets = Vec::with_capacity(2);
        for a in &mut away {
            if a.left == 0 && a.next_leg(u, wiles).is_err() {
                (a.pace, a.hopping, a.left) = (0.0, false, u32::MAX);
            }
            targets.push((a.id, a.step(&terrain, |p| safe(&places, p))));
        }
        // One of them is somewhere else in this tick.
        if let Some((id, what)) = trick {
            if let Some(there) = targets.iter_mut().find(|t| t.0 == id) {
                there.1 = match what {
                    Trick::Down { at, .. } => at,
                    Trick::Dance { .. } if !what.elsewhere() => there.1,
                    Trick::Touch { .. } | Trick::Dance { .. } => {
                        // A hair inside its reach, on the way to where they are.
                        let far = mob.pos.xz_distance_to(there.1).max(1e-3);
                        let k = (reach - 0.05) / far;
                        Vec3f {
                            x: mob.pos.x + (there.1.x - mob.pos.x) * k,
                            y: mob.pos.y,
                            z: mob.pos.z + (there.1.z - mob.pos.z) * k,
                        }
                    }
                };
            }
        }
        let (was_at, was_in, was_after) = (mob.pos, mob.state, mob.target);
        // No door is wall to a mob that stands in its doorway, whichever of
        // them it turns to in this tick: its next step would put it out of
        // the leaf as out of any solid, further than it steps.
        assert!(
            !matches!(was_in, EnemyState::Chase | EnemyState::Attack)
                || !targets
                    .iter()
                    .any(|(_, at)| mob.walled_in_a_doorway(&terrain, *at)),
            "tick {tick}: a door is wall to a mob standing in its doorway at {was_at:?} \
             (shunning {:?}), after {targets:?}\non {terrain:?}",
            mob.shuns
        );
        let events = mob.tick_ai(&targets, &[], &[], TICK_DT.as_secs_f32(), now, &terrain);
        report.ticks += 1;
        // (A tick beside somebody who is gone again in the next is no end to a
        // run: it took no step, having no need of one.)
        ran_for = if ran_at_them(&mob, was_at, &targets) {
            ran_for + 1
        } else if mob.state == EnemyState::Attack {
            ran_for
        } else {
            0
        };
        if let Some(door) = mob.held_at_door.take() {
            assert!(doors, "a mob that opens no doors asked for door {door}");
            if terrain.obstacles().set_open(door, true) {
                open_since.insert(door, tick);
                report.doors_opened += 1;
            }
        }
        report.to_a_door += u64::from(mob.through.is_some());
        if !terrain.on_plate(mob.pos.x, mob.pos.z) {
            report.off_plate = 1;
            return Ok(report);
        }
        // Somewhere the flood had not been: it goes on from there, and the
        // fight with it if they are out of reach of that too.
        let mapped = places.within(mob.pos, FLOOD_MARGIN)
            || places.grow(&open, mob.pos) && places.through_doors(&open);
        if !mapped {
            report.unmapped = 1;
            return Ok(report);
        }
        // (It stands ready to swing for the tick after somebody touched its
        // reach, and for as long as it is stunned then.)
        let touching = matches!(trick, Some((_, Trick::Touch { .. } | Trick::Dance { .. })));
        let got_there = mob.state == EnemyState::Attack
            && !touching
            && targets
                .iter()
                .any(|t| mob.pos.distance_to(t.1) <= reach * 1.2);
        if got_there || away.iter().any(|a| !safe(&places, a.at)) {
            report.reached = 1;
            return Ok(report);
        }
        // (A tick in its reach on the way from one place in the open to
        // another is one more of being there.)
        let in_the_open = matches!(
            trick,
            Some((
                _,
                Trick::Down { .. }
                    | Trick::Touch {
                        until_swung: false,
                        ..
                    }
            ))
        );
        (down_for, off_them) = match (in_the_open, tricked(trick, &mob)) {
            (true, true) => (down_for + 1, 0),
            // (Given up on there and struck at once is one tick after the
            // other of them: it goes on as it was in the next.)
            (true, false) if off_them == 0 => (down_for, 1),
            _ => (0, 0),
        };
        let ran_free = down_for >= CLEAN_TICKS;
        if events.hit.is_some() || ran_free {
            // It has struck at somebody, or run at them in the open for a
            // second: whatever holds it next has a second of its own, and is
            // another hold.
            report.swings += u64::from(!ran_free);
            hold = None;
            trick = None;
            clock = None;
            (down_for, ran_for) = (0, 0);
            continue;
        }
        let under = away
            .iter()
            .any(|a| mob.target == Some(a.id) && under_the_deck_of(&pieces, mob.pos, a.at));
        // (Where they are kept, not where a trick has them for a tick.)
        let own_place = trick.is_none_or(|(_, what)| !what.elsewhere());
        let frozen = mob.is_mezzed() || mob.is_stunned();
        let still = frozen || mob.is_rooted();
        let chased = was_in == EnemyState::Chase && mob.state == EnemyState::Chase;
        let touched = wiles == Wiles::All
            && own_place
            && chased
            && !still
            && turned_aside(&mob, was_at, &targets)
            && away.iter().any(|a| {
                // (On a top level with theirs, with something on it between
                // them, it may go round that; and with a hill between that it
                // would come down onto their top from, it has not met the hill.
                // From where it is as well as from where it was: it may have
                // stepped over a crack that a straight line falls into.)
                let straight = |from: Vec3f| {
                    straight_down_to(&terrain, from, a.at, reach)
                        || targets
                            .iter()
                            .any(|t| t.0 == a.id && straight_over_to(&terrain, from, t.1, reach))
                };
                mob.target == Some(a.id)
                    && held_up(&terrain, a.at, reach)
                    && !straight(was_at)
                    && !straight(mob.pos)
            });
        let turned = wiles == Wiles::All
            && own_place
            && mob.state == EnemyState::Chase
            && was_after != mob.target
            && was_after.is_some();
        if hold.is_none() && (mob.stuck.is_some() || under || touched || turned) {
            report.held += 1;
            report.by_touch += u64::from(touched && mob.stuck.is_none());
            report.by_turn += u64::from(turned);
            hold = Some(Hold {
                since: tick,
                drawn: u32::from(turned),
                ..Hold::default()
            });
        }
        if !matches!(mob.state, EnemyState::Chase | EnemyState::Attack) {
            report.gave_up = u64::from(hold.is_some());
            break;
        }
        // Whether the ground lets it straight at the one it is after, so that
        // solids alone are between them.
        let solids_alone = || {
            away.iter().any(|a| {
                mob.target == Some(a.id) && straight_down_to(&terrain, mob.pos, a.at, reach)
            })
        };
        let kited = ran_for > CLEAN_TICKS && mob.stuck.is_none();
        if kited && hold.as_ref().is_some_and(Hold::ground_unmet) && !solids_alone() {
            // Round whatever it bumped and after somebody faster in the open:
            // kited, as anywhere, till the next thing holds it. (Not while its
            // clock runs: that one goes on, and the metres made since it began
            // are still to come off it.)
            hold = None;
            clock = None;
        }
        if let Some(h) = hold.as_mut().filter(|_| turned) {
            // (Turned with no clock begun, it says it could have got to whoever
            // that was from where it stood; and so it may, by a way the coarse
            // map lacks.)
            let off = targets.iter().find(|t| was_after == Some(t.0));
            if mob.stuck.is_none()
                && off.is_some_and(|(_, at)| gets_to(&open, was_at, *at, gait, start))
            {
                report.looked = 1;
                return Ok(report);
            }
            h.since_turned.get_or_insert(0);
        }
        let Some(h) = hold.as_mut() else {
            if wiles == Wiles::All {
                // On its way to one of them, and nothing has held it yet:
                // anybody may strike it, and they do, and draw it off each
                // other.
                strike(&mut mob, &away);
                taunt_in = taunt_in.saturating_sub(1);
                if away.len() > 1 && taunt_in == 0 && !u.is_empty() {
                    taunt_in = u.int_in_range(2..=80u32)?;
                    report.drawn += u64::from(taunt(&mut mob, &away));
                }
            }
            continue;
        };
        for (id, at) in targets.iter().filter(|t| mob.target == Some(t.0)) {
            // (Where they are kept, not where a trick has them for a tick.)
            if trick.is_none_or(|(who, what)| who != *id || !what.elsewhere()) {
                let off = [mob.pos.xz_distance_to(*at), mob.pos.distance_to(*at)];
                let came = h.came.entry(*id).or_insert(off.map(|d| (d, d)));
                for ((_, least), d) in came.iter_mut().zip(off) {
                    *least = least.min(d);
                }
            }
        }
        report.on_the_move += u64::from(away.iter().any(|a| a.pace > 0.0));
        report.under_deck += u64::from(under);
        for a in &away {
            if in_swimming_depth(&terrain, a.at) {
                report.afloat += 1;
                h.beyond |= !nowhere_beside(&terrain, a.at, reach);
                continue;
            }
            let on_top = held_up(&terrain, a.at, reach);
            let bare = bare
                .get_or_insert_with(|| Places::flood(&bare_ground, home, start, Places::COARSE));
            // Shut in goes for a top as well, where the ground under it is so
            // near that it is only the thing itself that keeps the mob off:
            // a ledge of a rock in a bank, which may be got up on from behind.
            // (Too much to map: shut in, which asks less.)
            if bare
                .as_ref()
                .is_none_or(|b| b.within(a.at, reach + FLOOD_MARGIN))
            {
                report.shut_in += 1;
                h.shut_in = true;
            } else if on_top {
                report.on_top += 1;
            } else {
                report.beyond += 1;
                h.beyond = true;
            }
        }
        if mob.held_by_ground && h.by_ground.is_none() {
            h.by_ground = Some((tick, 0));
            report.by_ground += 1;
        }
        h.still += u32::from(still);
        // Whether it can get to one of them after all, by a closer look: to
        // the place they are kept, wherever a trick has them.
        let another_would = |mob: &Entity| {
            away.iter().any(|a| {
                gets_to(&open, mob.pos, a.at, gait, start)
                    || mob.detour.is_some()
                        && sent_on(&open, mob.pos, mob.detour, a.at, gait, start) == Sent::There
            })
        };
        let looked_again = |mob: &Entity| {
            another_would(mob)
                || Places::flood(&open, mob.pos, start, Places::FINE)
                    .is_some_and(|fine| away.iter().any(|a| fine.within(a.at, reach + FINE_MARGIN)))
        };
        // Whether nothing but solids is between it and whoever it is after,
        // from where it is now: a narrow way the map of the bare ground lacks,
        // with a rock on it, or the way along the top they both stand on, with
        // another on that. That is shut in by solids too.
        let only_solids_between = |mob: &Entity| {
            away.iter().filter(|a| mob.target == Some(a.id)).any(|a| {
                straight_down_to(&terrain, mob.pos, a.at, reach)
                    || gets_to(&bare_ground, mob.pos, a.at, gait, start)
            })
        };
        // A mob that comes free of its clock with nobody shut in to run at,
        // or has it begin again on the same one of them, may have found a way
        // the coarse map lacks (down a steep bank to somebody swimming or
        // walking past the foot of it).
        let came_free = own_place
            && clock.is_some_and(|was| {
                mob.stuck
                    .is_none_or(|is| is.goal == was.goal && is.since > was.since)
            });
        if own_place || mob.stuck.is_some() {
            clock = mob.stuck;
        }
        // So may one whose step at them counts toward its free second: it says
        // the whole way is open.
        let clear = own_place && mob.clean_since.is_some();
        if clear && !was_clear && another_would(&mob) {
            report.looked = 1;
            return Ok(report);
        }
        was_clear = clear;
        h.again += u32::from(came_free);
        // (One held again at once has found nothing. Where a clock that begins
        // again counts for something it is looked into all the same. With
        // somebody shut in by solids it comes free at every corner of them,
        // and the finer map is not drawn for each.)
        let look = came_free && (mob.stuck.is_none() || h.beyond || h.shut_in);
        if look && (another_would(&mob) || !h.shut_in && looked_again(&mob)) {
            report.looked = 1;
            return Ok(report);
        }
        h.shut_in |= look && only_solids_between(&mob);
        // (Let go since there is a way round what is in its way, where the
        // ground stops whoever takes it: that is what is between them, and it
        // has not met it.)
        if came_free && mob.stuck.is_none() {
            let round = |a: &Away| {
                mob.target == Some(a.id)
                    && sent_at(&open, mob.pos, a.at, gait, start) == Sent::ByGround
            };
            if away.iter().any(round) {
                h.walled = 0;
            }
        }
        let what = |h: &Hold, mob: &Entity, trick: Option<(u64, Trick)>| {
            format!(
                "tick {tick}, {h:?}, {trick:?}: the mob ({speed} m/s) at {:?} ({:?}) after {:?}, \
                 stuck {:?}, under {:?}, home {home:?}, the players at {targets:?}\non {terrain:?}",
                mob.pos, mob.state, mob.target, mob.stuck, mob.active_cc
            )
        };
        // Down in the open, standing in its reach until it swings, or beside
        // it while it is stunned, they may strike it as anybody may. (Not one
        // that evaded when they came down, until they have been there a while,
        // in one place in the open or another.)
        let fair = tricked(trick, &mob)
            && match trick {
                Some((_, Trick::Down { evading, .. })) => !evading || down_for > RECENT_TICKS,
                Some((_, Trick::Touch { until_swung, .. })) => until_swung || frozen,
                Some((_, what @ Trick::Dance { .. })) => frozen && what.elsewhere(),
                None => false,
            };
        if !mob.is_evading(now) {
            if !fair {
                h.open += 1;
                report.open += 1;
                report.most_open = report.most_open.max(h.open);
                if let Some((_, open)) = h.by_ground.as_mut() {
                    *open += 1;
                }
                if let Some(open) = h.since_turned.as_mut() {
                    *open += 1;
                }
                let walled = own_place && solids_alone();
                h.walled += u32::from(walled);
                let after = targets.iter().find(|t| mob.target == Some(t.0));
                h.blows.push(Blow {
                    from: mob.pos,
                    at: after.map_or(mob.pos, |t| t.1),
                    by_ground: h.by_ground.is_some(),
                    turned: h.since_turned.is_some(),
                    walled,
                });
                let broken = |h: &Hold| {
                    let strict = h.by_ground.is_some_and(|(_, open)| open > GRACE_TICKS)
                        || h.since_turned.is_some_and(|open| open > GRACE_TICKS)
                        || h.walled > GRACE_TICKS;
                    h.open > h.worth(speed) || strict
                };
                h.shut_in |= broken(h) && only_solids_between(&mob);
                // (Or, by a closer look at each of those ticks, they were for
                // a while where it could have got to them.)
                let could_then = |from: Vec3f, at: Vec3f| gets_to(&open, from, at, gait, start);
                if broken(h) && (looked_again(&mob) || !broken(&h.less_the_fair(&could_then))) {
                    report.looked = 1;
                    return Ok(report);
                }
                assert!(
                    !broken(h),
                    "open to people it cannot reach for {} ticks, {}",
                    h.open,
                    what(h, &mob, trick)
                );
            }
            strike(&mut mob, &away);
            if spells {
                cc_in = cc_in.saturating_sub(1);
                if cc_in == 0 && !u.is_empty() {
                    cc_in = u.int_in_range(2..=30u32)?;
                    if mob.active_cc.is_empty() {
                        let cc = match u.int_in_range(0..=3u8)? {
                            0 => ActiveCc::new_stun(3.0),
                            1 => ActiveCc::new_mez(12.0),
                            2 => ActiveCc::new_root(15.0),
                            _ => ActiveCc::new_snare(1.0 - SNARED, 20.0),
                        };
                        mob.apply_cc(cc);
                        let (still, root) = (mob.is_mezzed() || mob.is_stunned(), mob.is_rooted());
                        report.frozen += u64::from(still);
                        report.rooted += u64::from(root);
                        report.snared += u64::from(!still && !root);
                        h.stills += u32::from(still || root);
                        h.snared |= !still && !root;
                    }
                }
            }
        }
        // Now and then the one it is not after draws it (a taunt, a heal).
        let taunted = match wiles {
            Wiles::Taunts => away.len() > 1 && !u.is_empty() && u.ratio(1u8, 24u8)?,
            Wiles::All => {
                taunt_in = taunt_in.saturating_sub(1);
                let now_then = away.len() > 1 && taunt_in == 0 && !u.is_empty();
                if now_then {
                    taunt_in = u.int_in_range(2..=80u32)?;
                }
                now_then
            }
        };
        if taunted && taunt(&mut mob, &away) {
            report.drawn += 1;
            h.drawn += 1;
        }
        // What the one it is after does next, besides.
        trick = match trick {
            Some((id, Trick::Down { at, left, evading })) if left > 1 => Some((
                id,
                Trick::Down {
                    at,
                    left: left - 1,
                    evading,
                },
            )),
            Some((id, Trick::Dance { left })) if left > 1 => {
                // (As a touch below.)
                h.dips += u32::from(frozen && Trick::Dance { left }.elsewhere());
                Some((id, Trick::Dance { left: left - 1 }))
            }
            Some((id, Trick::Touch { until_swung, ticks }))
                if until_swung && tricked(trick, &mob) =>
            {
                // It swings in its own time, unless something keeps it from it.
                let limit = (mob.attack_interval() / TICK_DT.as_secs_f32()) as u32 + 2;
                let ticks = ticks + u32::from(!frozen);
                assert!(
                    ticks <= limit,
                    "it never swings at somebody in its reach, {}",
                    what(h, &mob, trick)
                );
                Some((id, Trick::Touch { until_swung, ticks }))
            }
            _ => None,
        };
        if (touches || dips) && trick.is_none() {
            trick_in = trick_in.saturating_sub(1);
            if trick_in == 0 && !u.is_empty() {
                trick_in = u.int_in_range(1..=60u32)?;
                let Some(id) = mob.target else { continue };
                let what = u.int_in_range(0..=7u8)?;
                let ticks = u.int_in_range(1..=30u32)?;
                let at = places.all[u.choose_index(places.all.len())?];
                // (Not so near that it gets to them there.)
                let far = 2.0 * reach + speed * ticks as f32 * TICK_DT.as_secs_f32();
                trick = match what {
                    0 if touches => {
                        report.dances += 1;
                        // (Up to four seconds of it.)
                        Some((
                            id,
                            Trick::Dance {
                                left: ticks * 5 / 2 + 5,
                            },
                        ))
                    }
                    1..=3 if touches => {
                        report.touches += 1;
                        // To a frozen mob it is somebody it could get to.
                        h.dips += u32::from(frozen);
                        Some((
                            id,
                            Trick::Touch {
                                until_swung: false,
                                ticks: 0,
                            },
                        ))
                    }
                    4 if touches => Some((
                        id,
                        Trick::Touch {
                            until_swung: true,
                            ticks: 0,
                        },
                    )),
                    5.. if dips && at.distance_to(mob.pos) > far => {
                        report.dips += 1;
                        h.dips += 1;
                        Some((
                            id,
                            Trick::Down {
                                at,
                                left: ticks,
                                evading: mob.is_evading(now),
                            },
                        ))
                    }
                    _ => None,
                };
            }
        }
        // (Each turn from one to the other starts the giving up again.)
        let since = match h.by_ground {
            Some((at, _)) if h.beyond && !h.shut_in => Some(at),
            None if h.beyond && !h.shut_in => None,
            _ => Some(h.since),
        };
        let late = |h: &Hold| {
            since.is_some_and(|at| (tick - at) as f32 * TICK_DT.as_secs_f32() > h.limit(away.len()))
        };
        h.shut_in |= late(h) && only_solids_between(&mob);
        if late(h) && looked_again(&mob) {
            report.looked = 1;
            return Ok(report);
        }
        assert!(
            !late(h),
            "it has not given up in {} s, {}",
            h.limit(away.len()),
            what(h, &mob, trick)
        );
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::Wiles;
    use rand::{RngCore, SeedableRng};

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Fights that broke the rule, each played again in every `cargo test`
    /// since its fault was fixed.
    #[test]
    fn the_keep_aways_that_broke_the_rule_keep_it() {
        // (The third with the home it was found with, west of the block its
        // bytes draw a spot inside: a body put there today is put out on the
        // side no wall lies across, the south, and that is another fight.)
        const FOUND: [(&str, Option<[f32; 3]>); 3] = [
            // Two people shut in behind one wall, moving about: each time the
            // mob gave up on one it was open for a tick before the other was
            // its goal, and what landed then put the first back on its list.
            // It never went home (the soak's first find, 2026-12-22).
            (
                "b6c73280c224c4c8b9cd8c7d255beb2228321236aaebec50412f10a2ac0cb742924c844cc3e824be\
                 9044f479bba52ba946844b4052aaa1b897ec",
                None,
            ),
            // Somebody shut in behind a wall whose end sends the mob back
            // along it: open all the way back, two and a half seconds.
            (
                "730a2ea5d716e28ebf5c036c7046d4a96377e7f2ad9f9e57b114aceb9d793184ad7002564e92b996\
                 3453b2dd7e5959143491ad41ac2f559124d442791efa0cb088584b3bab67d323ec",
                None,
            ),
            (
                "26c2a997daaea7e2a09b89e569579020a4633b2ab79d810b905f105a85e6c226b5dc858758c5b1cc\
                 dcb3535f713c427d60f7b7d5c34c20b98f3f0b3e70",
                Some([16.225, 8.0225, 14.525]),
            ),
        ];
        for (asked, home) in FOUND {
            let bytes = unhex(asked);
            let mut input = arbitrary::Unstructured::new(&bytes);
            let home = home.map(|[x, y, z]| crate::world::connection::Vec3f { x, y, z });
            let r = super::fight_from(&mut input, Wiles::Taunts, false, false, home).unwrap();
            assert_eq!((r.fights, r.gave_up), (1, 1), "{r:?}");
            // (All told, however many holds it was.)
            assert!(r.open <= u64::from(super::GRACE_TICKS), "{r:?}");
        }
    }

    /// And fights in which a mob saw a way to somebody that its own feet did
    /// not take it: played with every wile, as the soak plays them.
    #[test]
    fn the_keep_aways_a_mob_misjudged_its_way_in_keep_the_rule() {
        let found = [
            // Two of them, and a rock between: one side of it leads round, and
            // the mob slides to the other, where a cliff stops it (the soak's
            // last find in 225,687 fights, 2026-12-23).
            "1953f6a795f7aaca4ea5197523eb8c0986c864aa3cc001ee1aebba30dd121bb0b5993db07ea74b15\
             fcee1a792d8e5c594e9a78e9968a0ea222f123203949f71df79b2edcb66ecf5012de2e60f8c2704e\
             e227691243f23397cd16b4f8b6172c015cd7f6ee6e8bd7ddec840a325d86af03f23ff17382f7fe87\
             d747be6521f985d514d7a578d9cc53469684c30e61643513e1f99952134bd277fcfeec34d3048c7c\
             1f3abf30952057f70a78c63200ebd9394e926e1d4dbf4ace7d3edb2fa419e743eef3277b008a1eea\
             c8b9699fc6380178dd1c92711609d5f2580f1cea7c3f6704d0e17f05cdff28860cc3ea44d9fab058\
             83573a855acedc552eda284880685c78103131c82ae438bcb268830a72b9a3155b08e30c17270bd3\
             7f6c5cda977eb763a8ec24e8e5d7c2cf7dc3b8d24d222e54640090da98cffb7029ea19534bf3f965\
             2564915dd5d99bb8f01a0e4e6a03bcd2f6c08d32df8e8fba4b6bb0dc6b55efc375bb8b08745881e2\
             e7ad80f5175c447cc0d2fd28d9f85a0b0dcd33cface5fc2ac5e17c7d695f7554151d751d10abbb6d\
             85082d8d43fddd7c25b44e19feb46c14d91be337edb7438cdd331c528f8b1b2cdae72ae5971f6154\
             e41340575797c86a9941c97df3af8a09ba18e6c3dce4cbde5b4ff7e6142e32eaa75da14670f79853\
             468b378a3cd213857067d8f9fd9212124da871a6225943654546d9d363f44897458f8bd487647078",
            // Stunned or rooted at a wall whose end is at the edge of the
            // ground: what stops it there is the ground, and what keeps it out
            // is the wall.
            "36d45269a38b14046ec1bdbe6699f542ede208b743a276c7a2e054132b04b3f4d774b6d19ef3dd6f\
             ae76e87069868bd2e00538cde9a937a9303d054764e622b9af0ab25e30d7c07d2d4e766fc4c4adaa\
             fde55b7692150713bbbe2f25294d412bdc930286ba53f6ab58da64ef9512a7c3e8407dd3cb316871\
             51c7a6ba0d4c1fbd6be64dbcb7a507abe50eddaf847d8c654d55602297a9e41a6e985f7dd6ca17f7\
             c930148dd55c486174cd2ed14177222dbbf2950c5afe935d30eeaddbf8107765d307b10176c7f43e\
             2d69c84710cfd90709689d7fc659dc234690392cc5995669da2448f2c160e52f06edc79d0f13ab1d\
             ad0f3ff412eb09928e7e87c0dfe58b8bc949645c6c47778021ab06f16d9283d2b261971a2e8f7f59\
             0f7b8b615dc2cd8eea36639f03c3a72582e21c1265df6b9554754ae7025158518e4a4f32ea6a9dd4\
             1366b4f61ea5fc83fa214d87582c7a5300a933109a2a54d55ca236555bd834aae64949a235d4c920\
             62232fda6ee41ee09e8a64cbec756630051a154d23cb1b5b8264dbf9098b33815ed834890ca1cd6f\
             7055a72adb8c842638e7d8038a81beba070d999529011e8b1f1baa5c9c5795b14d791491e9263beb\
             4c9320c7edf959daa441fe89d1b8b3a66cdbe87c7833c11c81aa95b514c4748b21b2ca63e365d948\
             323824f15e2f3478bb7dbcdf73869ccf611a60caef30d1ade08b04a5dd51e10ad94da6fcfc5a4a65\
             6fa57a625a9f20c86dd97076c9b440d2088c563ef19a24e53e5b8a0c51b1067d16d8554219950408\
             487a495157d5f85e5d8c5a2610f48e7beb1b34732bcae410ad8d0a53e42d1b015c0f34a0983abf0e\
             4fee7d",
            // Sliding along a wall with a cliff further on, whose top they
            // are on: open until it came to the cliff, three seconds.
            "6e593b474903f88581395bb6d3b6f06f7115839f34ef946014708451dd8915db41f22ca110b59063\
             7407d2a892cfe0db81a3bc035ed72a957f55ea7d32aa380f5c9374b0c24ff5164c00b23d26c58ff5\
             1d264d245a2708965a609791730e069fbc236c72df5d811d8fed2dd61cecac1211281bd15543fc4b\
             0d761da56f277bc9288e889dd898d6ad5b4b1f0732c0d4c062dbd6268d59ec709cbcdc0dd484cb08\
             b165445b155280f6677b02dee3715e8f983187231a58a75c4eea095dc3882588ebc06a644b920b01\
             1ea6aecbcaa42eaac7d384e5cefc7d0e95a028a59353d083281f2b51267dd140f43fbca5ad588dee\
             2212e78eda04640a186b53ed014e0418c2d1fdca4d00408eabecd5276fa7ab078a4e5050bd31f961\
             90356dd3c3b101297737a7544ac221c1b291473eb7a88643cc204d505e898a61f0f668c51a7e2c98\
             ee76263490aa0513a2d49eb972b691a5cd6a4eea3259b6c19f6da5369d3813c1fb04ff21c07687eb\
             b54bed2ff08397d82edab1c0f3ea087bcace17b963cf1daea2d356795498c5a3a62c28e5df867dfb\
             49591eb478d6dec44560e8895b1e2bda6a9727e5a5c0aa1bfb1d30cc26b23c71461a012d752bd7a9\
             3b342dd238b96d680a35ec6d9c5e3e7c918b64f0dc03aa41cc2856ceb24f69ea7188934220099876\
             f1635bd6f71398eb277be19592cc2f5e168c1600f5695707ba5d4a780a9e69b68737db7b27f5feb5\
             7eb9f10d3c3905f30b97cbc16b911ada940b014df0577d1371aa9a333806a2e115df2f1d9ea0a129\
             26a2d2c29f94ef791e9b6234929095b484564e78924dda0f74a434be2475198864a67b6424cafcba\
             7cd0d4179da4bcca6628cecdb98330575187cfbfcb361356bbb4f7a592c87a20c198c53001305f62\
             592e3d7e144fa3408e665d99f899af4c9fb6631334e6",
            // To and fro along a wall with a face behind it: open on every
            // way back.
            "4540330afd9a13c1438fb520a661ac2728c2ff3550b697031a1d9e8644d9d3c47e558b0e761d3838\
             ed9f7d65bbf5f03b63c9e3f8b488c8aead10c24b7e85ce7e579a9ea2f03fae8d44df5900a9cce403\
             22db6d3a56311cf64d5968717d3af26ea424eb12461d8a80923d28e34ecc5e3da5613579b4f6a5d0\
             f6626e8fe3fbf6b89e20f333c9fa3797c5ab15abcd76625487e6c34bef3edb97256182ea8ed8d985\
             8c667e0412a391df2f344e83956c98d9a600954ca0a9f8a17c478dac16ba50a9d8108ab3f60da747\
             0c0f67a3f9cff80747d9474bc560e68f5de09d7a801c5c5091b18536a3b4add68c87644ae32f3916\
             70e8648365d7b43eb752bcd45e8c2a96be46510ec432fbcefc5da9808bfd8ea5c0c36c6b4e1de35b\
             5fb5f0a31541a9ddb0b500c81e3d77b33bde7d",
            // Two of them, one out in the open for a tick and gone again:
            // what it saw in that tick it went by for seven more.
            "6822231ffbdb38e0e2a86407c4c3076146374730714c60f2e2bc4b38131a9e11433e553d5d7807c9\
             b910befefcaa6c883cd96b1d2e55003f3e4d565ab942fae68686db7e148a7095b49bd881c60200c9\
             0ce9b1b3e94f16c7bd9781396d6a7411389fc56744ddf0bdef370411c282573fc0baf9ad3e5bd61f\
             1175bfa88dac1412d631126c8ba16aa3510d6ded73c83a4fc87983a68b5ddb90552a1e338bab3b6f\
             6eaafa09c0b994cc17272a4daba67b6b8c1a43a03e3ba7548e6c6dd0e54bf000a5b4d0e1fbe3bf8b\
             23c9a67ce07065af95a3a8c5",
            // The same with bare ground past the wall's end, and a face
            // further on.
            "7c9fd45165fe86bad07d74328cc37fce76e7964dce8f6a110bf2265ccd6d5f486aa7837eb44d13b5\
             6022a8e96f1447d9e7f7c9a2556e51004c0a561418976831d08b27eeb810bb7b7e5cd750579693ee\
             fdcf0521fff1fb4e1d34f2f3ca6de4e4de7aa9e25d40eceb54ad1f48eb3d7593d71a5b9ccf2af69a\
             053ada39544045eeb470dcb75ad5b331be0c0c1dea85b8573afb69002c71739fc7949ee86c65a02f\
             a9e8650af48d4bb1d9056ea749e1e078e9adeead7c1cca2f0c879e5f46fd",
        ];
        for asked in found {
            let r = super::mob_keep_away(&unhex(asked));
            assert_eq!(r.fights, 1, "{r:?}");
            assert!(r.held > 0 && r.most_open <= super::GRACE_TICKS, "{r:?}");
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

    /// What a mob says of the way to somebody (`Entity::kept_from`) beside what
    /// mobs do that are sent down it: where it says nothing keeps it from them
    /// they get there, all of them. (Over 40,000 grounds, two of 164,816 did
    /// not: a face began on the very line they walked, along the diagonal of a
    /// cell, and their steps came down on the other side of it from the ones it
    /// had taken in its head, by the last digit. They stand there held by those
    /// steps, and evade as any held mob does. The lanes it looked down before
    /// were wrong 933 times in twice as many grounds.) `PD_SOAK_WAYS=<n>` looks
    /// at more grounds.
    #[test]
    fn a_way_found_is_a_way_taken() {
        use super::*;
        const EVERY_DAY: usize = 400;
        /// Grounds past those of every day that are looked at all the same:
        /// on each a mob's clock runs out a few steps after it has come round
        /// something, with bare ground before it. (A walk that asked only the
        /// ground from there on said it got there.)
        const ALSO: [usize; 5] = [4839, 6175, 10425, 14965, 16595];
        /// And grounds with doors on which a mob that opens them said it had
        /// a way and did not take it: the walk in its head went in at a door
        /// that its feet were turned aside by, along a wall or at a slant,
        /// and went on past. (The last three: held at a door it was not
        /// lined up with, so that open it would have held it as well, it
        /// asked for none when only a door that changes a step was asked
        /// for, and set off along the wall.)
        const ALSO_DOORS: [usize; 9] = [1931, 3451, 4563, 7851, 14131, 15419, 10419, 14627, 16691];
        let grounds = std::env::var("PD_SOAK_WAYS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map_or(EVERY_DAY, |asked| asked.max(EVERY_DAY));
        // (`PD_SOAK_DOORS=1`: every ground has doors, and a mob that opens
        // them.)
        let only_doors = std::env::var("PD_SOAK_DOORS").is_ok();
        let mut rng = rand::rngs::StdRng::seed_from_u64(0x5741_5953);
        let start = Instant::now();
        // How many got there, were stopped by the ground, and by solids: where
        // it says there is a way, and where it says there is none. And the
        // same of those that open doors, on grounds with doors on them.
        let mut fared = [[0u32; 3]; 2];
        let mut by_doors = [[0u32; 3]; 2];
        let also = ALSO
            .iter()
            .chain(&ALSO_DOORS)
            .max()
            .map_or(0, |last| last + 1);
        for i in 0..grounds.max(also) {
            let mut buf = vec![0u8; 900];
            rng.fill_bytes(&mut buf);
            if i >= grounds && !ALSO.contains(&i) && !ALSO_DOORS.contains(&i) {
                continue;
            }
            let mut u = arbitrary::Unstructured::new(&buf);
            let doors = only_doors || i % 8 == 3;
            let Ok(ways) = ways_on_a_ground(&mut u, !doors && i % 8 == 5, doors) else {
                continue;
            };
            let Some((terrain, ways)) = ways else {
                continue;
            };
            for (from, to) in ways {
                for speed in [1.5f32, 4.5] {
                    let mut mob = Entity::from_spawn(0, from, creature(speed, doors), start);
                    mob.target = Some(PLAYERS[0]);
                    mob.transition(EnemyState::Chase, start);
                    let kept = mob.kept_from(&terrain, to);
                    // (One that opens doors is sent on a ground whose doors
                    // are its own, shut as it finds them and opened for it.)
                    let how = if doors {
                        let own = with_doors_of_its_own(&terrain, false);
                        sent_at(&own, from, to, (speed, true), start)
                    } else {
                        sent_at(&terrain, from, to, (speed, false), start)
                    } as usize;
                    if doors {
                        if !kept && how != 0 {
                            println!(
                                "no way after all on ground {i}: {from:?} to {to:?} at {speed} m/s"
                            );
                        }
                        by_doors[usize::from(kept)][how] += 1;
                    } else {
                        fared[usize::from(kept)][how] += 1;
                    }
                }
            }
        }
        println!("a way: {:?}; none: {:?}", fared[0], fared[1]);
        println!(
            "with doors, a way: {:?}; none: {:?}",
            by_doors[0], by_doors[1]
        );
        let [there, by_ground, by_solids] = fared[0];
        let all = there + by_ground + by_solids;
        assert!(
            only_doors || all > 1_000 && fared[1].iter().sum::<u32>() > 1_000,
            "{fared:?}"
        );
        assert!(by_solids == 0, "{fared:?}");
        assert!(by_ground * 10_000 <= all, "{fared:?}");
        // The same of a mob that opens doors, where its walk leads through
        // one: it has the door opened and gets there. (It went by a door
        // that turned its step aside, where the walk in its head went in at
        // it: 55 of 9,245 such ways on 2,500 grounds ended at a wall or a
        // cliff's edge. A door that changes a step is asked for now, and
        // weighed: `Feet::step_to`. 2026-12-23.)
        let [there, by_ground, by_solids] = by_doors[0];
        assert!(
            there > 100 && by_doors[1].iter().sum::<u32>() > 100,
            "{by_doors:?}"
        );
        assert!(by_solids == 0 && by_ground == 0, "{by_doors:?}");
        // (And most of those it is said to be kept from it does not get to: the
        // rest it finds its way round to, along a wall.)
        assert!(
            only_doors || fared[1][0] * 4 < fared[1].iter().sum::<u32>(),
            "{fared:?}"
        );
    }

    /// A random ground as the fights have them, and a few ways on it: from
    /// where a mob may stand to where a player may.
    #[allow(clippy::type_complexity)]
    fn ways_on_a_ground(
        u: &mut arbitrary::Unstructured,
        walled: bool,
        doors: bool,
    ) -> arbitrary::Result<Option<(super::Terrain, Vec<(super::Vec3f, super::Vec3f)>)>> {
        use super::*;
        let terrain = draw_ground(u)?;
        if terrain.grid_size() as f32 * terrain.cell_size() > MAX_EXTENT {
            return Ok(None);
        }
        let terrain = with_perches(u, terrain)?;
        let mut terrain = with_deck(u, terrain)?;
        if walled {
            terrain = with_wall(u, terrain)?;
        }
        if doors {
            let (x, z) = draw_on_plate(u, &terrain)?;
            let about = Vec3f {
                x,
                y: terrain.ground(x, z),
                z,
            };
            terrain = with_doors_about(u, &terrain, about)?;
        }
        let mut ways = Vec::new();
        for _ in 0..10 {
            let (x, z) = draw_on_plate(u, &terrain)?;
            let y = terrain.ground(x, z);
            let from = terrain.obstacles().place(&terrain, Vec3f { x, y, z });
            let to = draw_player(u, &terrain)?;
            let stands = terrain.on_plate(from.x, from.z)
                && !in_swimming_depth(&terrain, from)
                && terrain
                    .obstacles()
                    .is_free_at(P2::of(from), BODY_RADIUS, Span::on_foot(from.y));
            // (Not in its reach yet, and well inside its leash.)
            if stands && from.xz_distance_to(to) > 2.0 && from.distance_to(to) < 24.0 {
                ways.push((from, to));
            }
        }
        Ok(Some((terrain, ways)))
    }

    /// Random fights (above) with a mob that can never get to the people it
    /// is after: whatever they do up there, out there or over there, a blow
    /// of theirs lands in one second's ticks and no more, and the mob goes
    /// home. More on request, the first the same ones:
    /// `PD_SOAK_KEEP_AWAYS=20000 cargo test --release random_keep_aways`. A
    /// failure prints the fight's bytes, and a run the bytes of the fight with
    /// the longest open mob; `PD_SOAK_KEEP_AWAY_HEX=<bytes>` plays that one
    /// alone. `PD_SOAK_PART=3/16` plays every sixteenth fight from the fourth
    /// on, for a long run on many cores, `PD_SOAK_SEED=7` other fights than
    /// the ones of every day, and `PD_SOAK_DOORS=1` only fights with doors on
    /// the ground and a mob that opens them (one in eight has, else).
    #[test]
    fn random_keep_aways_are_worth_one_second() {
        const EVERY_DAY: usize = 300;
        if let Ok(asked) = std::env::var("PD_SOAK_KEEP_AWAY_HEX") {
            println!("{:?}", super::mob_keep_away(&unhex(&asked)));
            return;
        }
        let seed = std::env::var("PD_SOAK_SEED")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0x0050_445f_4b45_4550);
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        let mut buf: Vec<u8> = Vec::with_capacity(1024);
        let mut total = super::KeepAwayReport::default();
        let fights = std::env::var("PD_SOAK_KEEP_AWAYS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map_or(EVERY_DAY, |asked| asked.max(EVERY_DAY));
        let part = std::env::var("PD_SOAK_PART").ok().and_then(|asked| {
            let (k, of) = asked.split_once('/')?;
            Some((k.parse::<usize>().ok()?, of.parse::<usize>().ok()?))
        });
        // (`PD_SOAK_DOORS=1`: every fight has doors on the ground and a mob
        // that opens them. Not the fights of every day.)
        let only_doors = std::env::var("PD_SOAK_DOORS").is_ok();
        let mut longest: Vec<u8> = Vec::new();
        for i in 0..fights {
            buf.clear();
            buf.resize(160 + (rng.next_u32() as usize) % 700, 0);
            rng.fill_bytes(&mut buf);
            if part.is_some_and(|(k, of)| i % of.max(1) != k) {
                continue;
            }
            if only_doors {
                if let Some(last) = buf.last_mut() {
                    *last = *last & !7 | 3;
                }
            }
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
            total.by_touch += r.by_touch;
            total.by_turn += r.by_turn;
            total.open += r.open;
            if r.most_open > total.most_open {
                total.most_open = r.most_open;
                longest.clone_from(&buf);
            }
            total.gave_up += r.gave_up;
            total.drawn += r.drawn;
            total.touches += r.touches;
            total.dances += r.dances;
            total.swings += r.swings;
            total.dips += r.dips;
            total.frozen += r.frozen;
            total.rooted += r.rooted;
            total.snared += r.snared;
            total.on_the_move += r.on_the_move;
            total.afloat += r.afloat;
            total.on_top += r.on_top;
            total.beyond += r.beyond;
            total.shut_in += r.shut_in;
            total.under_deck += r.under_deck;
            total.by_ground += r.by_ground;
            total.with_doors += r.with_doors;
            total.doors_opened += r.doors_opened;
            total.to_a_door += r.to_a_door;
            total.off_plate += r.off_plate;
            total.reached += r.reached;
            total.unmapped += r.unmapped;
            total.looked += r.looked;
        }
        println!("{total:?}");
        println!("the longest open: PD_SOAK_KEEP_AWAY_HEX={}", hex(&longest));
        if part.is_some() || only_doors {
            return;
        }
        // The soak means nothing if nobody was ever out of reach, or stood
        // still there, or if the mobs were never held: people on tops, on the
        // mob's own roof, in the water and across it, on the move, and mobs
        // that gave them up.
        let enough = total.fights > 80
            && total.with_doors > 5
            && total.in_twos > 15
            && total.held > 100
            && total.gave_up > 45
            && total.on_the_move > 15_000
            && total.on_top > 20_000
            && total.under_deck > 8_000
            && total.beyond > 5_000
            && total.shut_in > 2_500
            && total.afloat > 3_000
            && total.by_ground > 30;
        // Nor if they only ever stood there and struck.
        let wily = total.drawn > 250
            && total.touches > 80
            && total.dances > 25
            && total.swings > 20
            && total.dips > 8
            && total.frozen > 20
            && total.rooted > 8
            && total.snared > 4;
        // Nor if many of the fights were passed over.
        let looked_at = (total.reached + total.unmapped + total.looked) * 10 < total.fights
            && total.off_plate * 3 < total.fights;
        assert!(
            enough && wily && looked_at,
            "the fights did not go where the rule bites ({enough}, {wily}, {looked_at}): {total:?}"
        );
    }
}
