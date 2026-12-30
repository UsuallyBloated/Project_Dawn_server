//! The way-round soak: random fights with creatures that get to the people
//! they are after only by a way round, on grounds that have a route map
//! (chasing by route: the client repo's docs/design/mob_navigation.md,
//! section 4), held to what a creature that cannot walk straight at somebody
//! is worth: one second.
//!
//! The keep-away soak (`keep_away.rs`) keeps its players where no creature
//! ever gets to, so on its grounds a map says there is no way and nothing
//! walks a route. Here everybody can be got to, by the long way: round the
//! end of a fence that a body hops and a creature does not, up a stair to a
//! deck, in at the door of a house, along the shore of a pond, up the ramp to
//! a ledge. Those are the places a route makes something of, and the cheats
//! that go with them are a player's own moves: over the fence as the creature
//! comes round, off the deck as it comes up the stair, out at one door as it
//! comes in at the other, a door shut in its face, a swim to the other shore,
//! a drop off the ledge.
//!
//! A fight is played on one of sixteen small grounds, each a walled plate
//! with some of those on it, and its route map (made once a process: flooding
//! a plate costs more than a fight). The bytes say which ground, which
//! creatures (one to three, or a crowd; how fast, whether they open doors,
//! where from),
//! and what one or two players do: stand, wait until a creature is so near,
//! and go from one station to another the way a body can (a straight walk
//! over open ground, a hop over the fence, the stair, a drop off the deck's
//! end or the ledge, a swim, a doorway, its door opened and perhaps shut
//! behind them). They strike in every tick a blow would land, draw the
//! creatures off each other, and stun, mez, root and snare them as the bytes
//! say. The creatures' tick is the world's (tick/enemy_ai.rs): each one's
//! own, then the answers to their questions, then the making of room.
//!
//! Every tick, of every creature:
//!
//! * where it may be (`mobs.rs`: out of every solid, on a floor, no more than
//!   a step up), its swings within its reach, the doors it asks for ones it
//!   stands at, and no door wall to it in its doorway;
//! * rule C5: in one hold, a blow lands in no more than one second's ticks at
//!   a creature whose own walk would not get it to whoever it is after. A
//!   hold runs from the first tick something holds it (its clock runs, it is
//!   on a route, it is on a floor over their head, or what stands before it
//!   leaves it less than half a step)
//!   until it swings, has had a clear run at them for a second, or goes
//!   home. A tick with a clear run before it is nobody's cheat; of the rest,
//!   those in which a fresh creature sent from where it stood, or one sent
//!   along the way it was going, would have got to them by its own walk are
//!   not counted (`keep_away::sent_at`, on the ground without its map, the
//!   doors as they stood);
//! * a creature on a route is in a chase, after whoever the route leads to,
//!   and the route lies within its leash of where they stood;
//! * when it has walked its routes for as long as it takes one that is kept
//!   out to give up, it is whole again (`route::HEALS_AFTER`): not sooner,
//!   and not later;
//! * with whoever it is after standing still, its chase ends in the time the
//!   way to them takes, half as much again, and two give-ups: it comes to
//!   them, or gives them up;
//! * a tick answers no more questions than a tick may, however many ask
//!   (`route::SEARCHES_A_TICK`, `route::WAYS_A_TICK`), and a creature asks no
//!   more than twice a second (`route::ASKS_EVERY`).
//!
//! `cargo +nightly fuzz run mob_way_round` is the coverage-guided run.

use super::keep_away::{sent_as, sent_at, straight_down_to, with_doors_of_its_own, Gait, Sent};
use super::mobs::{chase_bound, template, where_a_mob_may_be};
use super::*;
use crate::world::doors::DOOR_CLOSE_SECS;
use crate::world::entity::route::{self, ASKS_EVERY, HEALS_AFTER, SEARCHES_A_TICK, WAYS_A_TICK};
use crate::world::entity::{spread, ActiveCc, CcKind, EnemyState, Entity, OnItsWay};
use crate::world::routes::search::{self, Ask};
use crate::world::routes::{make, Routes};
use crate::world::zones::MobTemplate;
use crate::world::{EVADE_GRACE_SECS, MOB_STUCK_SECS, STUCK_CLEAN_SECS};
use std::sync::OnceLock;

/// How long a fight runs at most: two minutes.
const MAX_TICKS: u32 = 2_400;
/// The ids of the two players on a creature's lists, and the first creature's.
const PLAYERS: [u64; 2] = [1, 2];
const FIRST_MOB: u64 = 100;
/// The ticks of the second a creature that is kept from somebody is worth,
/// and two for its edges (`keep_away.rs`).
const GRACE_TICKS: u32 = (EVADE_GRACE_SECS * 20.0) as u32 + 2;
/// The ticks of a clear run after which a hold is over: the creature's own
/// second (`STUCK_CLEAN_SECS`), less two ticks for its edges.
const CLEAN_TICKS: u32 = (STUCK_CLEAN_SECS * 20.0) as u32 - 2;
/// The ticks of walking its routes after which a creature is whole again.
const HEAL_TICKS: u32 = (HEALS_AFTER * 20.0) as u32;
/// The ticks between two questions of one creature.
const ASK_TICKS: u32 = (ASKS_EVERY * 20.0) as u32;
/// Half the side of the plate; the wall round it stands on its edge.
const HALF: f32 = 16.0;
/// How far from a fence its stations lie: out of the reach of a creature
/// standing against its other side.
const BESIDE: f32 = 2.0;
/// The rows of the deck and its stair, and of the house.
const DECK_Z: (f32, f32) = (-12.0, -10.0);
const HOUSE_Z: (f32, f32) = (8.5, 13.5);
/// How high the deck is, and its stair's six treads.
const DECK_UP: f32 = 2.4;
const TREADS: usize = 6;
const TREAD: f32 = 0.6;
/// The pond: its rim (x0, z0, x1, z1), whose banks fall at forty-five degrees
/// to three metres, and how high it stands.
const POND: (f32, f32, f32, f32) = (-11.0, -4.0, 5.0, 4.0);
const POND_DEEP: f32 = 3.0;
const POND_LEVEL: f32 = -0.2;
/// The ledge: the row it begins at (the face falls to the row a metre before
/// it), how high it is, and the ramp up to it: from x to x, from its foot's
/// row.
const LEDGE_Z: f32 = 2.0;
const LEDGE_UP: f32 = 4.0;
const RAMP: (f32, f32, f32) = (9.0, 14.0, -12.0);
/// How fast somebody goes from station to station, metres a tick; and swims.
const STRIDE: f32 = 5.0 * 0.05;
const STROKE: f32 = 2.0 * 0.05;
/// What a snare leaves a creature of its speed.
const SNARED: f32 = 0.5;

/// How the ground lies.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Land {
    Flat,
    /// A pond in the middle, dry ground all round it.
    Pond,
    /// The south half up on a ledge, a face before it and a ramp at its east
    /// end.
    Ledge,
}

/// How a ground lies, and what stands on it.
#[derive(Debug, Clone, Copy)]
struct Plan {
    land: Land,
    /// A fence along x, a body's hop high: its row, its two ends (the west
    /// one in the wall round the plate when it is `-HALF`), and where its gap
    /// is, if it has one.
    fence: Option<(f32, f32, f32, Option<f32>)>,
    /// A deck up a stair: where the stair begins, and how long the deck is.
    deck: Option<(f32, f32)>,
    /// A house: its middle along x, and whether it has a second door, in its
    /// east wall.
    house: Option<(f32, bool)>,
}

const PLANS: [Plan; 16] = [
    Plan {
        land: Land::Flat,
        fence: Some((0.0, -HALF, 8.0, None)),
        deck: None,
        house: None,
    },
    Plan {
        land: Land::Flat,
        fence: Some((0.0, -10.0, 10.0, None)),
        deck: None,
        house: None,
    },
    Plan {
        land: Land::Flat,
        fence: Some((3.0, -HALF, 12.0, Some(-2.0))),
        deck: None,
        house: None,
    },
    Plan {
        land: Land::Flat,
        fence: Some((-3.0, -HALF, 4.0, None)),
        deck: Some((-8.0, 6.0)),
        house: None,
    },
    Plan {
        land: Land::Flat,
        fence: None,
        deck: Some((-4.0, 4.0)),
        house: None,
    },
    Plan {
        land: Land::Flat,
        fence: None,
        deck: Some((-8.0, 6.0)),
        house: Some((4.0, false)),
    },
    Plan {
        land: Land::Flat,
        fence: None,
        deck: None,
        house: Some((-6.0, true)),
    },
    Plan {
        land: Land::Flat,
        fence: None,
        deck: None,
        house: Some((4.0, false)),
    },
    Plan {
        land: Land::Flat,
        fence: Some((0.0, -HALF, 8.0, None)),
        deck: None,
        house: Some((-6.0, false)),
    },
    Plan {
        land: Land::Flat,
        fence: Some((3.0, -10.0, 12.0, None)),
        deck: Some((-8.0, 4.0)),
        house: Some((4.0, true)),
    },
    Plan {
        land: Land::Flat,
        fence: Some((-3.0, -HALF, 12.0, Some(4.0))),
        deck: None,
        house: Some((4.0, true)),
    },
    Plan {
        land: Land::Flat,
        fence: Some((0.0, -12.0, 2.0, None)),
        deck: Some((-4.0, 6.0)),
        house: Some((-6.0, true)),
    },
    Plan {
        land: Land::Pond,
        fence: None,
        deck: None,
        house: None,
    },
    Plan {
        land: Land::Pond,
        fence: None,
        deck: None,
        house: Some((4.0, false)),
    },
    Plan {
        land: Land::Ledge,
        fence: None,
        deck: None,
        house: None,
    },
    Plan {
        land: Land::Ledge,
        fence: None,
        deck: Some((-8.0, 6.0)),
        house: None,
    },
];

/// Open ground a body may stand on, wherever nothing of a plan stands.
const OPEN: [(f32, f32); 8] = [
    (-12.0, 6.0),
    (12.0, 6.0),
    (-12.0, -6.0),
    (12.5, -6.5),
    (0.5, 6.4),
    (11.0, -13.0),
    (-13.0, 14.6),
    (13.5, 13.0),
];

fn spot(x: f32, y: f32, z: f32) -> Vec3f {
    Vec3f { x, y, z }
}

fn block(x0: f32, z0: f32, x1: f32, z1: f32, base: f32, top: f32) -> Prism {
    let mut prism = Prism::rect(x0, z0, x1, z1, base, top);
    prism.flags = FLAG_WALK | FLAG_SIGHT | FLAG_STAND;
    prism
}

impl Plan {
    /// How high the ground lies at (x, z), before anything stands on it.
    fn height(&self, x: f32, z: f32) -> f32 {
        match self.land {
            Land::Flat => 0.0,
            Land::Pond => {
                let (x0, z0, x1, z1) = POND;
                let in_from_the_rim = (x - x0).min(x1 - x).min(z - z0).min(z1 - z);
                -in_from_the_rim.clamp(0.0, POND_DEEP)
            }
            Land::Ledge => {
                let (x0, x1, foot) = RAMP;
                if z >= LEDGE_Z {
                    LEDGE_UP
                } else if (x0..=x1).contains(&x) {
                    LEDGE_UP * ((z - foot) / (LEDGE_Z - foot)).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            }
        }
    }

    /// The bare ground: a plate thirty-two metres square.
    fn terrain(&self) -> Terrain {
        if self.land == Land::Flat {
            return Terrain::flat((HALF / 2.0) as usize, 4.0, 0.0);
        }
        // (Corners a metre apart, so that the ledge's face is one no body
        // climbs, and the pond's banks are what they say.)
        let side = (2.0 * HALF) as usize;
        let heights = (0..=side)
            .flat_map(|iz| (0..=side).map(move |ix| (ix as f32 - HALF, iz as f32 - HALF)))
            .map(|(x, z)| self.height(x, z))
            .collect();
        let bare = Terrain::from_heights(side, 1.0, [0.0; 3], -10.0, heights)
            .unwrap_or_else(|why| unreachable!("the soak's own ground is sound: {why}"));
        if self.land != Land::Pond {
            return bare;
        }
        let pond = Waters::new(vec![Water {
            name: "the soak's pond".into(),
            center: [0.0, 0.0],
            level: POND_LEVEL,
            radius: 4.0 * HALF,
        }])
        .unwrap_or_else(|why| unreachable!("the soak's own water is sound: {why}"));
        bare.with_waters(Arc::new(pond))
    }

    /// Everything that stands on this ground, the wall round it first.
    fn prisms(&self) -> Vec<Prism> {
        let (out, thick) = (HALF + 0.5, HALF - 0.5);
        let mut prisms = vec![
            block(-out, -out, out, -thick, -1.0, 7.0),
            block(-out, thick, out, out, -1.0, 7.0),
            block(-out, -out, -thick, out, -1.0, 7.0),
            block(thick, -out, out, out, -1.0, 7.0),
        ];
        if let Some((z, x0, x1, gap)) = self.fence {
            let mut piece = |from: f32, to: f32| {
                prisms.push(block(from, z - 0.2, to, z + 0.2, -1.0, 1.1));
            };
            match gap {
                Some(at) => {
                    piece(x0, at - 0.7);
                    piece(at + 0.7, x1);
                }
                None => piece(x0, x1),
            }
        }
        if let Some((sx, long)) = self.deck {
            for k in 0..TREADS {
                let x = sx + TREAD * k as f32;
                let top = DECK_UP * (k + 1) as f32 / TREADS as f32;
                prisms.push(block(x, DECK_Z.0, x + TREAD, DECK_Z.1, -1.0, top));
            }
            let from = sx + TREAD * TREADS as f32;
            prisms.push(block(
                from,
                DECK_Z.0,
                from + long,
                DECK_Z.1,
                DECK_UP - 0.2,
                DECK_UP,
            ));
        }
        if let Some((hx, east)) = self.house {
            const THICK: f32 = 0.15;
            const WAY: f32 = 0.55;
            let (x0, x1) = (hx - 3.0, hx + 3.0);
            let (z0, z1) = HOUSE_Z;
            // The south and west walls, whole.
            prisms.push(block(
                x0 - THICK,
                z1 - THICK,
                x1 + THICK,
                z1 + THICK,
                -1.0,
                3.0,
            ));
            prisms.push(block(
                x0 - THICK,
                z0 - THICK,
                x0 + THICK,
                z1 + THICK,
                -1.0,
                3.0,
            ));
            // The north wall, with its door a metre east of its middle.
            let door = hx + 1.0;
            prisms.push(block(
                x0 - THICK,
                z0 - THICK,
                door - WAY,
                z0 + THICK,
                -1.0,
                3.0,
            ));
            prisms.push(block(
                door + WAY,
                z0 - THICK,
                x1 + THICK,
                z0 + THICK,
                -1.0,
                3.0,
            ));
            prisms.push(block(
                door - WAY,
                z0 - THICK,
                door + WAY,
                z0 + THICK,
                2.3,
                3.0,
            ));
            prisms.push(Prism::door(
                door - WAY,
                z0 - THICK,
                door + WAY,
                z0 + THICK,
                -1.0,
                2.3,
            ));
            // The east wall, with a door in its middle or none.
            let mid = (z0 + z1) / 2.0;
            if east {
                prisms.push(block(
                    x1 - THICK,
                    z0 - THICK,
                    x1 + THICK,
                    mid - WAY,
                    -1.0,
                    3.0,
                ));
                prisms.push(block(
                    x1 - THICK,
                    mid + WAY,
                    x1 + THICK,
                    z1 + THICK,
                    -1.0,
                    3.0,
                ));
                prisms.push(block(
                    x1 - THICK,
                    mid - WAY,
                    x1 + THICK,
                    mid + WAY,
                    2.3,
                    3.0,
                ));
                prisms.push(Prism::door(
                    x1 - THICK,
                    mid - WAY,
                    x1 + THICK,
                    mid + WAY,
                    -1.0,
                    2.3,
                ));
            } else {
                prisms.push(block(
                    x1 - THICK,
                    z0 - THICK,
                    x1 + THICK,
                    z1 + THICK,
                    -1.0,
                    3.0,
                ));
            }
        }
        prisms
    }
}

/// A ground of the soak: its plate with what stands on it, and its map.
struct Ground {
    terrain: Terrain,
    routes: Arc<Routes>,
}

/// The grounds, each made when a fight first asks for it.
fn ground(plan: usize) -> &'static Ground {
    static GROUNDS: [OnceLock<Ground>; PLANS.len()] = [const { OnceLock::new() }; PLANS.len()];
    GROUNDS[plan].get_or_init(|| {
        let obstacles = Obstacles::from_prisms(&PLANS[plan].prisms())
            .unwrap_or_else(|why| unreachable!("the soak's own solids are sound: {why}"));
        let terrain = PLANS[plan].terrain().with_obstacles(Arc::new(obstacles));
        let inside = |x: f32, z: f32| x.abs() < HALF - 1.0 && z.abs() < HALF - 1.0;
        let (routes, _) = make::make(&terrain, &inside, None, 2, &|_| {});
        Ground {
            terrain,
            routes: Arc::new(routes),
        }
    })
}

/// What a station is, for the ways that lead from it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Open,
    /// Beside the fence: the station across it.
    Fence(usize),
    /// Before the stair, beside it, on the deck, and under the deck's end.
    Foot,
    Side,
    Deck,
    Drop,
    /// In the house, and before one of its doors.
    Inside,
    Outside(u16),
    /// On a shore of the pond: the station on the other.
    Shore(usize),
    /// On the ledge, by its edge: the station below.
    Edge(usize),
    /// Under the deck, near an end of it; and the station at the other.
    Under(usize),
}

#[derive(Debug, Clone, Copy)]
struct Station {
    at: Vec3f,
    kind: Kind,
}

/// The door whose leaf's middle is at (x, z).
fn door_at(terrain: &Terrain, x: f32, z: f32) -> Option<u16> {
    terrain
        .obstacles()
        .doors_near(P2::new(x, z), 0.3)
        .map(|(id, _)| id)
        .next()
}

/// The height somebody is at over (x, z) who walks or swims there: on the
/// ground, or afloat.
fn level_at(terrain: &Terrain, x: f32, z: f32) -> f32 {
    let ground = terrain.ground(x, z);
    terrain
        .float_height(x, z)
        .map_or(ground, |afloat| afloat.max(ground))
}

/// Where somebody may stand on the ground of `plan`.
fn stations(plan: &Plan, terrain: &Terrain) -> Vec<Station> {
    let mut all: Vec<Station> = Vec::new();
    match plan.land {
        Land::Flat => {}
        Land::Pond => {
            for x in [-7.0f32, -3.0, 1.0] {
                let first = all.len();
                all.push(Station {
                    at: spot(x, 0.0, POND.1 - 0.6),
                    kind: Kind::Shore(first + 1),
                });
                all.push(Station {
                    at: spot(x, 0.0, POND.3 + 0.6),
                    kind: Kind::Shore(first),
                });
            }
        }
        Land::Ledge => {
            for x in [-10.0f32, -2.0, 5.0] {
                let first = all.len();
                all.push(Station {
                    at: spot(x, LEDGE_UP, LEDGE_Z + 1.2),
                    kind: Kind::Edge(first + 1),
                });
                all.push(Station {
                    at: spot(x, 0.0, LEDGE_Z - 3.2),
                    kind: Kind::Open,
                });
            }
            // The ramp's foot, and its head.
            for z in [RAMP.2 - 1.0, LEDGE_Z + 1.6] {
                let x = (RAMP.0 + RAMP.1) / 2.0;
                all.push(Station {
                    at: spot(x, level_at(terrain, x, z), z),
                    kind: Kind::Open,
                });
            }
        }
    }
    if let Some((z, x0, x1, gap)) = plan.fence {
        let (lo, hi) = (x0.max(-HALF + 3.0), x1.min(HALF - 3.0));
        for share in [0.3f32, 0.7] {
            let mut x = lo + (hi - lo) * share;
            if gap.is_some_and(|at| (x - at).abs() < 1.6) {
                x += 2.4;
            }
            let first = all.len();
            all.push(Station {
                at: spot(x, 0.0, z - BESIDE),
                kind: Kind::Fence(first + 1),
            });
            all.push(Station {
                at: spot(x, 0.0, z + BESIDE),
                kind: Kind::Fence(first),
            });
        }
    }
    if let Some((sx, long)) = plan.deck {
        let mid = (DECK_Z.0 + DECK_Z.1) / 2.0;
        let top = sx + TREAD * TREADS as f32;
        for (at, kind) in [
            (spot(sx - 1.5, 0.0, mid), Kind::Foot),
            (spot(sx - 1.5, 0.0, DECK_Z.1 + 2.0), Kind::Side),
            (spot(top + long / 2.0, DECK_UP, mid), Kind::Deck),
            (spot(top + long + 1.2, 0.0, mid), Kind::Drop),
        ] {
            all.push(Station { at, kind });
        }
        // Under it, near the one end and near the other.
        let first = all.len();
        for (x, other) in [(top + long - 0.6, first + 1), (top + 0.8, first)] {
            all.push(Station {
                at: spot(x, 0.0, mid),
                kind: Kind::Under(other),
            });
        }
    }
    if let Some((hx, east)) = plan.house {
        let mid = (HOUSE_Z.0 + HOUSE_Z.1) / 2.0;
        all.push(Station {
            at: spot(hx, 0.0, mid),
            kind: Kind::Inside,
        });
        if let Some(door) = door_at(terrain, hx + 1.0, HOUSE_Z.0) {
            all.push(Station {
                at: spot(hx + 1.0, 0.0, HOUSE_Z.0 - 1.8),
                kind: Kind::Outside(door),
            });
        }
        if let Some(door) = door_at(terrain, hx + 3.0, mid).filter(|_| east) {
            all.push(Station {
                at: spot(hx + 3.0 + 1.8, 0.0, mid),
                kind: Kind::Outside(door),
            });
        }
    }
    for (x, z) in OPEN {
        let y = level_at(terrain, x, z);
        let free =
            terrain
                .obstacles()
                .is_free_at(P2::new(x, z), BODY_RADIUS + 0.3, Span::on_foot(y));
        if free {
            all.push(Station {
                at: spot(x, y, z),
                kind: Kind::Open,
            });
        }
    }
    all
}

/// The first station of a kind.
fn find(all: &[Station], is: impl Fn(Kind) -> bool) -> Option<usize> {
    all.iter().position(|s| is(s.kind))
}

/// Somebody on their way from one station to another.
#[derive(Debug, Clone)]
struct Going {
    to: usize,
    path: Vec<Vec3f>,
    ticks: u32,
    done: u32,
    /// Over the fence: the middle of the way is a jump.
    hop: bool,
    /// On the ground or the water all the way, however that lies.
    grounded: bool,
    /// The door they go through, and whether they shut it behind them.
    door: Option<(u16, bool)>,
}

impl Going {
    fn by(to: usize, path: Vec<Vec3f>) -> Going {
        let long: f32 = path.windows(2).map(|p| p[0].distance_to(p[1])).sum();
        Going {
            to,
            path,
            ticks: ((long / STRIDE).ceil() as u32).max(1),
            done: 0,
            hop: false,
            grounded: false,
            door: None,
        }
    }

    /// Where they are, so far along: on the line from point to point of the
    /// way, or on the ground or the water under it; and in a hop up off it as
    /// a jump's arc goes.
    fn at(&self, terrain: &Terrain) -> Vec3f {
        let long: f32 = self.path.windows(2).map(|p| p[0].distance_to(p[1])).sum();
        let mut left = long * self.done as f32 / self.ticks as f32;
        let mut at = self.path[0];
        for pair in self.path.windows(2) {
            let leg = pair[0].distance_to(pair[1]);
            if left <= leg || leg <= 0.0 {
                let share = if leg > 0.0 { left / leg } else { 0.0 };
                at = spot(
                    pair[0].x + (pair[1].x - pair[0].x) * share,
                    pair[0].y + (pair[1].y - pair[0].y) * share,
                    pair[0].z + (pair[1].z - pair[0].z) * share,
                );
                break;
            }
            left -= leg;
            at = pair[1];
        }
        if self.grounded {
            at.y = level_at(terrain, at.x, at.z);
        }
        if self.hop {
            // A jump's arc, as the server flies it: fourteen ticks, begun a
            // tick into the way.
            let s = self.done.saturating_sub(1) as f32 * TICK_DT.as_secs_f32();
            at.y += (JUMP * s - 10.0 * s * s).max(0.0);
        }
        at
    }
}

/// The way from station `from` to station `to` as a body goes it, if it goes
/// it at all.
fn way(
    terrain: &Terrain,
    plan: &Plan,
    all: &[Station],
    from: usize,
    to: usize,
    shuts: bool,
) -> Option<Going> {
    if from == to {
        return None;
    }
    let (a, b) = (all[from], all[to]);
    let mid = (DECK_Z.0 + DECK_Z.1) / 2.0;
    let stair = plan.deck.map(|(sx, _)| {
        [
            spot(sx, 0.0, mid),
            spot(sx + TREAD * TREADS as f32, DECK_UP, mid),
        ]
    });
    match (a.kind, b.kind) {
        (Kind::Fence(across), _) if across == to => Some(Going {
            hop: true,
            ticks: 16,
            ..Going::by(to, vec![a.at, b.at])
        }),
        (Kind::Foot, Kind::Deck) => {
            let [bottom, top] = stair?;
            Some(Going::by(to, vec![a.at, bottom, top, b.at]))
        }
        (Kind::Deck, Kind::Foot) => {
            let [bottom, top] = stair?;
            Some(Going::by(to, vec![a.at, top, bottom, b.at]))
        }
        (Kind::Deck, Kind::Drop) => {
            let (sx, long) = plan.deck?;
            let edge = spot(sx + TREAD * TREADS as f32 + long + 0.3, DECK_UP, mid);
            Some(Going {
                ticks: 14,
                ..Going::by(to, vec![a.at, edge, b.at])
            })
        }
        (Kind::Shore(across), _) if across == to => {
            let swim = Going::by(to, vec![a.at, b.at]);
            Some(Going {
                grounded: true,
                ticks: (a.at.xz_distance_to(b.at) / STROKE).ceil() as u32,
                ..swim
            })
        }
        (Kind::Edge(below), _) if below == to => {
            // Over the edge, down in front of the face, and on.
            let edge = spot(a.at.x, LEDGE_UP, LEDGE_Z - 0.1);
            let landed = spot(a.at.x, 0.0, LEDGE_Z - 1.5);
            Some(Going::by(to, vec![a.at, edge, landed, b.at]))
        }
        (Kind::Deck, _) | (_, Kind::Deck) => None,
        (Kind::Inside, Kind::Outside(door)) | (Kind::Outside(door), Kind::Inside) => {
            let leaf = terrain.obstacles().door(door)?;
            let through = spot(leaf.middle.x, 0.0, leaf.middle.z);
            Some(Going {
                door: Some((door, shuts)),
                ..Going::by(to, vec![a.at, through, b.at])
            })
        }
        (Kind::Inside, _) | (_, Kind::Inside) => None,
        // Over open ground, straight, where nothing stands in the way and
        // the ground lets a walker by: no face to go up or fall down, no
        // water to swim.
        _ => {
            let clear = terrain.obstacles().run_clear_at(
                P2::of(a.at),
                P2::of(b.at),
                BODY_RADIUS,
                Span::on_foot(a.at.y),
            );
            let walks = plan.land == Land::Flat
                || straight_down_to(terrain, a.at, b.at, 0.3)
                    && straight_down_to(terrain, b.at, a.at, 0.3);
            (clear && walks).then(|| Going {
                grounded: true,
                ..Going::by(to, vec![a.at, b.at])
            })
        }
    }
}

/// What somebody is waiting for before they next go somewhere.
#[derive(Debug, Clone, Copy)]
enum Wait {
    Ticks(u32),
    /// Until a creature that is after them is so near, or so many ticks.
    Near(f32, u32),
    /// Out of bytes: they stand where they are to the end.
    Still,
}

struct Body {
    id: u64,
    station: usize,
    /// Where a creature sees them, and the floor under them there.
    at: Vec3f,
    floor: f32,
    going: Option<Going>,
    wait: Wait,
}

/// What the fights did, so the test can require that they reached the rules.
#[derive(Debug, Default, Clone, Copy)]
pub struct RoundReport {
    pub ticks: u64,
    pub fights: u64,
    pub in_twos: u64,
    /// Creatures in them, and those that open doors.
    pub mobs: u64,
    pub openers: u64,
    /// Holds, the ticks of them a blow landed in with nothing plain to answer
    /// for it, and the most of those in one hold no walk of its own did.
    pub held: u64,
    pub open: u64,
    pub most_open: u32,
    /// Blows looked at again (`Hold::look_again`), and those found fair.
    pub looked: u64,
    pub fair: u64,
    /// Questions put, routes taken, ticks on one, questions answered with a
    /// no, and ticks in which a question had to wait for the next.
    pub asked: u64,
    pub routes: u64,
    pub on_route: u64,
    pub told_no: u64,
    pub waited: u64,
    /// Holds with a route in them that ended in a swing.
    pub arrived: u64,
    /// Creatures made whole on their routes.
    pub healed: u64,
    /// Ticks in which one stood on a floor over the head of whoever it was
    /// after.
    pub overhead: u64,
    /// Fights given up (a walk home begun), and swings.
    pub gave_up: u64,
    pub swings: u64,
    /// What the players did: hops over the fence, the stair up or down, drops
    /// off the deck and the ledge, swims, doorways gone through and doors
    /// shut by hand, walks.
    pub hops: u64,
    pub stairs: u64,
    pub drops: u64,
    pub swims: u64,
    pub doorways: u64,
    pub shut_by_hand: u64,
    pub walks: u64,
    /// Doors opened for a creature, and shut by themselves.
    pub doors_opened: u64,
    pub doors_shut: u64,
    /// Times one of two drew a creature off the other; stuns and mezzes,
    /// roots, and snares that landed.
    pub drawn: u64,
    pub frozen: u64,
    pub rooted: u64,
    pub snared: u64,
}

impl std::ops::AddAssign for RoundReport {
    fn add_assign(&mut self, r: Self) {
        self.ticks += r.ticks;
        self.fights += r.fights;
        self.in_twos += r.in_twos;
        self.mobs += r.mobs;
        self.openers += r.openers;
        self.held += r.held;
        self.open += r.open;
        self.looked += r.looked;
        self.fair += r.fair;
        self.asked += r.asked;
        self.routes += r.routes;
        self.on_route += r.on_route;
        self.told_no += r.told_no;
        self.waited += r.waited;
        self.arrived += r.arrived;
        self.healed += r.healed;
        self.overhead += r.overhead;
        self.gave_up += r.gave_up;
        self.swings += r.swings;
        self.hops += r.hops;
        self.stairs += r.stairs;
        self.drops += r.drops;
        self.swims += r.swims;
        self.doorways += r.doorways;
        self.shut_by_hand += r.shut_by_hand;
        self.walks += r.walks;
        self.doors_opened += r.doors_opened;
        self.doors_shut += r.doors_shut;
        self.drawn += r.drawn;
        self.frozen += r.frozen;
        self.rooted += r.rooted;
        self.snared += r.snared;
        self.most_open = self.most_open.max(r.most_open);
    }
}

/// A tick of a hold a blow landed in, or in which it ran free: where the
/// creature stood, whoever it was after, whether it evaded (no blow then, and
/// no unfair one), whether it is known for a fair one, whether it got on with
/// coming to them in it (half a step or more), the way it was going, and the
/// doors that stood open. And the last tick something had held it by then.
#[derive(Debug, Clone)]
struct Blow {
    tick: u32,
    held_at: u32,
    from: Vec3f,
    at: Vec3f,
    evading: bool,
    fair: bool,
    ran: bool,
    /// Whether the ground had stopped it in this chase (or it had been drawn
    /// to and fro), so that it heeds the ground between.
    heeds: bool,
    way: OnItsWay,
    doors: Vec<u16>,
}

/// One hold of one creature (the header).
#[derive(Debug, Default, Clone)]
struct Hold {
    since: u32,
    /// The ticks a blow landed in that were looked at again and found unfair.
    unfair: u32,
    /// Those not yet looked at again.
    blows: Vec<Blow>,
    /// Of those that were, the last ticks on end in which it ran free at
    /// somebody its own walk gets it to: the last of them, and how many.
    ran: (u32, u32),
    /// The last tick something held it, and the last of a second in which it
    /// ran free (`ran`): what came after that is another hold, from the next
    /// tick something holds it.
    held_at: u32,
    free_at: u32,
    /// Whether it was on a route in it.
    routed: bool,
}

impl Hold {
    /// The blows not yet looked at that may be unfair.
    fn in_doubt(&self) -> u32 {
        let doubted = |b: &&Blow| !b.fair && !b.evading;
        self.blows.iter().filter(doubted).count() as u32
    }

    /// Looks at each blow again: a fresh creature sent from where it stood, on
    /// `own` (the ground without its map, with doors of its own), gets to them
    /// by its own walk or does not.
    fn look_again(&mut self, own: &Terrain, gait: Gait, start: Instant, report: &mut RoundReport) {
        for blow in std::mem::take(&mut self.blows) {
            let fair = blow.fair || blow.gets_there(own, gait, start);
            report.looked += u64::from(!blow.fair && !blow.evading);
            report.fair += u64::from(!blow.fair && !blow.evading && fair);
            if !fair && !blow.evading {
                // (Not before something holds it again.)
                self.unfair += u32::from(blow.held_at > self.free_at);
            }
            // A second of getting on with coming to them, off a deck's edge or
            // down a stair as well as on the level, and the hold is over: what
            // comes after is another.
            let on_end = self.ran.0 + 1 == blow.tick;
            self.ran = match (fair && blow.ran, on_end) {
                (true, true) => (blow.tick, self.ran.1 + 1),
                (true, false) => (blow.tick, 1),
                (false, _) => (0, 0),
            };
            if self.ran.1 >= CLEAN_TICKS {
                (self.unfair, self.free_at) = (0, blow.tick);
            }
        }
    }
}

impl Blow {
    fn gets_there(&self, own: &Terrain, gait: Gait, start: Instant) -> bool {
        // (The doors as they stood then: each blow's own, whatever the last
        // one's walk opened.)
        let as_they_stood = || {
            for door in own.obstacles().open_doors() {
                own.obstacles().set_open(door, false);
            }
            for door in &self.doors {
                own.obstacles().set_open(*door, true);
            }
        };
        // (A creature that has not met the water or the cliff it will be held
        // at runs at them as at anybody, and rooted on the way it stands there
        // as anywhere: `Entity::cut_off_from`.)
        let there = |sent: Sent| sent == Sent::There || sent == Sent::ByGround && !self.heeds;
        as_they_stood();
        if there(sent_at(own, self.from, self.at, gait, start)) {
            return true;
        }
        // (Or on the way it was going round something: a fresh one may turn
        // the other way, and give up.)
        as_they_stood();
        there(sent_as(own, self.from, self.way, self.at, gait, start))
    }
}

/// By when a hold ends with whoever the creature is after standing still.
#[derive(Debug, Clone, Copy)]
struct Still {
    target: u64,
    at: Vec3f,
    by: u32,
}

/// What the soak keeps of one creature.
#[derive(Debug, Default)]
struct Hunter {
    speed: f32,
    hold: Option<Hold>,
    /// For how many ticks on end it has had a clear run at whoever it is
    /// after.
    clear_for: u32,
    /// The ticks it has walked its routes since something last let go of it
    /// or it was last made whole; and what of its second it had used by the
    /// end of the last tick.
    walked: u32,
    used: f32,
    was_on: bool,
    still: Option<Still>,
}

/// What a creature's tick did, kept for the judging after the tick's answers.
struct Ticked {
    id: u64,
    before: Vec3f,
    state_before: EnemyState,
    free_before: bool,
    /// Whether it was on a route as the tick began and as its own part of it
    /// ended, with nothing to keep it from walking.
    walked: bool,
    /// Whether its step was a snared one.
    snared: bool,
    stuck_for: Option<f32>,
    hit: Option<u64>,
    healed: bool,
}

/// Whether a creature at `mob` has a clear run at somebody at `at`, whose
/// floor is `floor`: nothing standing between them, and the ground letting it
/// straight at them.
fn clear_run(plan: &Plan, terrain: &Terrain, mob: Vec3f, at: Vec3f, floor: f32) -> bool {
    /// A creature's reach, with a little to spare.
    const REACH: f32 = 1.7;
    let nothing_between = terrain.obstacles().run_clear_at(
        P2::of(mob),
        P2::of(at),
        BODY_RADIUS,
        Span::on_foot(mob.y),
    );
    nothing_between
        && match plan.land {
            Land::Flat => (floor - mob.y).abs() <= STEP,
            _ => straight_down_to(terrain, mob, spot(at.x, floor, at.z), REACH),
        }
}

/// A creature of the soak: it sees far enough, and keeps after somebody far
/// enough, that nobody on the plate is out of its mind.
fn hunter(speed: f32, opens: bool) -> MobTemplate {
    MobTemplate {
        opens_doors: Some(opens),
        assist: None,
        ..template(speed, 25.0)
    }
}

/// One fight from the fuzzer's bytes (the header). Panics on a broken rule.
pub fn mob_way_round(data: &[u8]) -> RoundReport {
    let mut input = arbitrary::Unstructured::new(data);
    fight(&mut input).unwrap_or_default()
}

fn fight(u: &mut arbitrary::Unstructured) -> arbitrary::Result<RoundReport> {
    let which = u.choose_index(PLANS.len())?;
    let (plan, made) = (&PLANS[which], ground(which));
    // (A copy of a ground shares its doors with it: each fight has its own,
    // shut as a world's are when it starts, and the one map of them all.)
    let terrain = with_doors_of_its_own(&made.terrain, false).with_routes(made.routes.clone());
    let all = stations(plan, &terrain);
    let start = Instant::now();
    let dt = TICK_DT.as_secs_f32();
    let opens = u.arbitrary()?;

    // One or two players, each at a station of their own.
    let mut bodies: Vec<Body> = Vec::new();
    for id in PLAYERS
        .into_iter()
        .take(if u.ratio(1u8, 3u8)? { 2 } else { 1 })
    {
        let station = u.choose_index(all.len())?;
        if bodies.iter().any(|b| b.station == station) {
            continue;
        }
        bodies.push(Body {
            id,
            station,
            at: all[station].at,
            floor: all[station].at.y,
            going: None,
            wait: Wait::Ticks(u.int_in_range(1..=60u32)?),
        });
    }
    if bodies.is_empty() {
        return Ok(RoundReport::default());
    }

    // One to three creatures, or a crowd of them (more than a tick answers
    // the questions of), each from open ground well off everybody.
    let mut mobs: HashMap<u64, Entity> = HashMap::new();
    let mut hunters: HashMap<u64, Hunter> = HashMap::new();
    let many = if u.ratio(1u8, 8u8)? {
        u.int_in_range(6..=9u64)?
    } else {
        u.int_in_range(1..=3u64)?
    };
    for k in 0..many {
        let (x, z) = *u.choose(&OPEN)?;
        let (aside, along) = (u.int_in_range(-1..=1i8)?, u.int_in_range(-1..=1i8)?);
        let (x, z) = (x + 1.2 * f32::from(aside), z + 1.2 * f32::from(along));
        let asked = spot(x, level_at(&terrain, x, z), z);
        let home = terrain.obstacles().place(&terrain, asked);
        let clear =
            terrain
                .obstacles()
                .is_free_at(P2::of(home), BODY_RADIUS, Span::on_foot(home.y))
                && bodies.iter().all(|b| b.at.distance_to(home) > 6.0)
                && mobs.values().all(|m| m.spawn_pos.distance_to(home) > 1.0);
        if !clear {
            continue;
        }
        let speed = *u.choose(&[1.5f32, 2.5, 3.0, 4.5, 6.0])?;
        let id = FIRST_MOB + k;
        let mut mob = Entity::from_spawn(0, home, hunter(speed, opens), start);
        // (A number of the fight's own: two questions put in one tick are
        // answered in the order of these.)
        mob.id = id;
        // Wounded, and pulled: they hit it.
        mob.hp = mob.max_hp * 0.5;
        for b in &bodies {
            mob.threat.insert(b.id, 10.0);
        }
        mob.target = Some(bodies[0].id);
        mob.transition(EnemyState::Chase, start);
        mobs.insert(id, mob);
        hunters.insert(
            id,
            Hunter {
                speed,
                ..Hunter::default()
            },
        );
    }
    if mobs.is_empty() {
        return Ok(RoundReport::default());
    }
    let mut ids: Vec<u64> = mobs.keys().copied().collect();
    ids.sort_unstable();
    let mut report = RoundReport {
        fights: 1,
        in_twos: u64::from(bodies.len() > 1),
        mobs: ids.len() as u64,
        openers: if opens { ids.len() as u64 } else { 0 },
        ..RoundReport::default()
    };
    let spells: bool = u.arbitrary()?;
    let (mut taunt_in, mut cc_in) = (12u32, 10u32);
    // (`PD_SOAK_ROUND_TOLD=840-863`: what every creature did in those ticks.)
    let told = std::env::var("PD_SOAK_ROUND_TOLD").ok().and_then(|asked| {
        let (from, to) = asked.split_once('-')?;
        Some(from.parse::<u32>().ok()?..=to.parse::<u32>().ok()?)
    });
    // The doors standing open, and the tick each was opened in.
    let mut open_since: HashMap<u16, u32> = HashMap::new();
    // The ground a fresh creature is sent on to see whether its own walk
    // gets it somewhere: no map, and doors of its own.
    let own = with_doors_of_its_own(&terrain, false);

    for tick in 1..=MAX_TICKS {
        let now = start + TICK_DT * tick;
        let obstacles = terrain.obstacles();
        // The door step's part (tick/doors.rs): a door shuts by itself, and
        // waits for whoever is in the doorway; none shuts on a body.
        if !open_since.is_empty() {
            let everybody: Vec<Vec3f> = mobs
                .values()
                .map(|m| m.pos)
                .chain(bodies.iter().map(|b| spot(b.at.x, b.floor, b.at.z)))
                .collect();
            let free =
                |at: &Vec3f| obstacles.is_free_at(P2::of(*at), BODY_RADIUS, Span::on_foot(at.y));
            let was_free: Vec<bool> = everybody.iter().map(free).collect();
            let passers: Vec<Passer> = everybody.iter().copied().map(Passer::standing).collect();
            let mut shut = 0;
            open_since.retain(|&id, since| {
                let open_for = (tick - *since) as f32 * dt;
                if open_for < DOOR_CLOSE_SECS || doorway_held(obstacles, id, &passers) {
                    return true;
                }
                obstacles.set_open(id, false);
                shut += 1;
                false
            });
            report.doors_shut += shut;
            for (at, was) in everybody.iter().zip(was_free) {
                assert!(
                    !was || free(at),
                    "tick {tick}: a door shut on a body at {at:?}, on ground {which}"
                );
            }
        }

        // The players: on their way, or waiting to go.
        for i in 0..bodies.len() {
            let nearest = mobs
                .values()
                .filter(|m| m.target == Some(bodies[i].id))
                .map(|m| m.pos.distance_to(bodies[i].at))
                .fold(f32::INFINITY, f32::min);
            let b = &mut bodies[i];
            if let Some(going) = b.going.as_mut() {
                going.done += 1;
                b.at = going.at(&terrain);
                b.floor = if going.hop { 0.0 } else { b.at.y };
                if going.done >= going.ticks {
                    b.station = going.to;
                    b.at = all[b.station].at;
                    b.floor = b.at.y;
                    let door = going.door;
                    b.going = None;
                    // Shut behind them, where nobody is in the doorway.
                    if let Some((door, true)) = door {
                        let passers: Vec<Passer> = mobs
                            .values()
                            .map(|m| m.pos)
                            .chain(bodies.iter().map(|b| spot(b.at.x, b.floor, b.at.z)))
                            .map(Passer::standing)
                            .collect();
                        if !doorway_held(obstacles, door, &passers)
                            && obstacles.set_open(door, false)
                        {
                            open_since.remove(&door);
                            report.shut_by_hand += 1;
                        }
                    }
                }
                continue;
            }
            let goes = match b.wait {
                Wait::Still => false,
                Wait::Ticks(left) if left > 1 => {
                    b.wait = Wait::Ticks(left - 1);
                    false
                }
                Wait::Near(within, left) if left > 1 && nearest > within => {
                    b.wait = Wait::Near(within, left - 1);
                    false
                }
                Wait::Ticks(_) | Wait::Near(..) => true,
            };
            if !goes {
                continue;
            }
            // (The byte source never says it is empty: it answers with the
            // least of what was asked.)
            if u.is_empty() {
                b.wait = Wait::Still;
                continue;
            }
            b.wait = match u.int_in_range(0..=3u8)? {
                0 => Wait::Ticks(u.int_in_range(5..=200u32)?),
                _ => Wait::Near(
                    *u.choose(&[2.2f32, 3.0, 5.0, 8.0, 12.0])?,
                    u.int_in_range(20..=400u32)?,
                ),
            };
            // Where to: by the way a station is there for (over the fence, to
            // the other shore, off the edge, up the stair, off the deck, in
            // or out at the door) as often as anywhere.
            let on = match all[b.station].kind {
                Kind::Fence(on) | Kind::Shore(on) | Kind::Edge(on) | Kind::Under(on) => Some(on),
                Kind::Foot => find(&all, |kind| kind == Kind::Deck),
                Kind::Deck => find(&all, |kind| kind == Kind::Drop),
                Kind::Inside => find(&all, |kind| matches!(kind, Kind::Outside(_))),
                Kind::Outside(_) => find(&all, |kind| kind == Kind::Inside),
                Kind::Drop => find(&all, |kind| matches!(kind, Kind::Under(_))),
                Kind::Side => find(&all, |kind| kind == Kind::Foot),
                Kind::Open => None,
            };
            let to = match on {
                Some(on) if u.arbitrary()? => on,
                _ => u.choose_index(all.len())?,
            };
            let shuts = u.arbitrary()?;
            let Some(going) = way(&terrain, plan, &all, b.station, to, shuts) else {
                continue;
            };
            match (going.hop, going.door, all[b.station].kind, all[to].kind) {
                (true, ..) => report.hops += 1,
                (_, _, Kind::Shore(across), _) if across == to => report.swims += 1,
                (_, _, Kind::Edge(below), _) if below == to => report.drops += 1,
                (_, Some((door, _)), ..) => {
                    report.doorways += 1;
                    // Opened by their hand, as a door is.
                    if obstacles.set_open(door, true) {
                        open_since.insert(door, tick);
                    }
                }
                (_, _, Kind::Deck, Kind::Drop) => report.drops += 1,
                (_, _, Kind::Deck, _) | (_, _, _, Kind::Deck) => report.stairs += 1,
                _ => report.walks += 1,
            }
            b.going = Some(going);
        }
        let targets: Vec<(u64, Vec3f)> = bodies.iter().map(|b| (b.id, b.at)).collect();
        let floor_of = |id: u64| bodies.iter().find(|b| b.id == id).map(|b| b.floor);

        // The creatures' tick, and the tick's answers to their questions.
        let mut ticked: Vec<Ticked> = Vec::with_capacity(ids.len());
        for &id in &ids {
            let Some(mob) = mobs.get_mut(&id) else {
                continue;
            };
            let (before, state_before) = (mob.pos, mob.state);
            assert!(
                !matches!(state_before, EnemyState::Chase | EnemyState::Attack)
                    || !targets
                        .iter()
                        .any(|(_, at)| mob.walled_in_a_doorway(&terrain, *at)),
                "tick {tick}: a door is wall to a creature standing in its doorway at {before:?} \
                 (shunning {:?}), after {targets:?}, on ground {which}",
                mob.shuns
            );
            let free_before =
                obstacles.is_free_at(P2::of(before), BODY_RADIUS, Span::on_foot(before.y));
            let was_on = mob.route.is_on();
            let stuck_for = mob.stuck.map(|c| now.duration_since(c.since).as_secs_f32());
            let events = mob.tick_ai(&targets, &[], &[], dt, now, &terrain);
            if let Some(door) = mob.held_at_door.take() {
                assert!(
                    opens,
                    "tick {tick}: a creature that opens no doors asked for door {door}, on ground {which}"
                );
                assert!(
                    obstacles
                        .door(door)
                        .is_some_and(|d| mob.pos.xz_distance_to(d.middle) < 3.0),
                    "tick {tick}: the creature at {:?} asked for door {door}, which it is not at, on ground {which}",
                    mob.pos
                );
                if obstacles.set_open(door, true) {
                    open_since.insert(door, tick);
                    report.doors_opened += 1;
                }
            }
            // (Read after its tick, which counts a spell down before it steps.)
            let snare = |cc: &ActiveCc| matches!(cc.kind, CcKind::Snare { .. });
            ticked.push(Ticked {
                id,
                before,
                state_before,
                free_before,
                walked: was_on
                    && mob.route.is_on()
                    && !(mob.is_mezzed() || mob.is_stunned() || mob.is_rooted()),
                snared: mob.active_cc.iter().any(snare),
                stuck_for,
                hit: events.hit.map(|hit| hit.target),
                healed: events.healed_home,
            });
        }
        let answered = route::answer_all(&mut mobs, &targets, &terrain, now);
        assert!(
            answered.searches <= SEARCHES_A_TICK && answered.ways <= WAYS_A_TICK,
            "tick {tick}: a tick's answers cost more than a tick may: {answered:?}, on ground {which}"
        );
        report.waited += u64::from(answered.waiting > 0);
        report.told_no += u64::from(answered.searches - answered.found);
        report.asked += u64::from(answered.searches);
        assert!(
            report.asked <= u64::from(tick / ASK_TICKS + 1) * ids.len() as u64,
            "tick {tick}: {} questions of {} creatures, on ground {which}",
            report.asked,
            ids.len()
        );
        let mut crossed = Vec::new();
        let _ = spread::make_room_all(&mut mobs, &targets, &terrain, dt, now, &mut crossed);

        // What each creature's tick came to.
        for t in &ticked {
            let (Some(mob), Some(h)) = (mobs.get_mut(&t.id), hunters.get_mut(&t.id)) else {
                continue;
            };
            report.ticks += 1;
            let hunting = matches!(mob.state, EnemyState::Chase | EnemyState::Attack);
            let after = targets.iter().find(|(id, _)| mob.target == Some(*id));
            let what = |mob: &Entity, h: &Hunter| {
                format!(
                    "tick {tick} on ground {which}: creature {} ({} m/s, opens doors: {opens}) from {:?} \
                     ({:?}) to {:?} ({:?}) after {:?}, stuck {:?}, on a route: {}, cc {:?}; {:?}; \
                     home {:?}; the players at {targets:?}",
                    t.id,
                    h.speed,
                    t.before,
                    t.state_before,
                    mob.pos,
                    mob.state,
                    mob.target,
                    mob.stuck,
                    mob.route.is_on(),
                    mob.active_cc,
                    h.hold.as_ref().map(|hold| (
                        format!("held since tick {}", hold.since),
                        hold.unfair,
                        hold.blows.len(),
                        hold.routed
                    )),
                    mob.spawn_pos
                )
            };

            if told.as_ref().is_some_and(|ticks| ticks.contains(&tick)) {
                let ago = |at: Instant| (now.duration_since(at).as_secs_f32() / dt).round();
                println!(
                    "tick {tick} creature {} at ({:.2}, {:.2}, {:.2}) {:?} after {:?} at {:?}: \
                     clock {:?}, aside {:?}, route left {:?}, asks {}, evading {}, used {:.2}, \
                     cut off {}, clean {:?}, hp {}, cc {}, hold {:?}, kept from them {:?}, doors open {:?}",
                    t.id,
                    mob.pos.x,
                    mob.pos.y,
                    mob.pos.z,
                    mob.state,
                    mob.target,
                    after.map(|(_, at)| (at.x, at.y, at.z)),
                    mob.stuck.map(|c| (ago(c.since), ago(c.last_refused))),
                    mob.held_carry.map(|c| ago(c.aside)),
                    mob.route.laid(&terrain).map(|laid| laid.left),
                    mob.route.waits(),
                    mob.is_evading(now),
                    mob.grace_used(now),
                    mob.cut_off,
                    mob.clean_since.map(ago),
                    mob.hp,
                    mob.active_cc.len(),
                    h.hold
                        .as_ref()
                        .map(|hold| (hold.since, hold.unfair, hold.blows.len())),
                    after.map(|(_, at)| mob.kept_from(&terrain, *at)),
                    terrain.obstacles().open_doors(),
                );
            }

            // Where it may be, and its swing.
            let home_floor = terrain.support_vec(mob.spawn_pos, 0.0);
            let warped = t.state_before == EnemyState::Leash
                && mob.pos.distance_to(home_floor) < 1e-4
                && t.stuck_for.is_some_and(|s| s >= MOB_STUCK_SECS - 1e-3);
            where_a_mob_may_be(
                &terrain,
                t.before,
                mob.pos,
                t.free_before,
                warped,
                h.speed,
                &|| what(mob, h),
            );
            if let Some(struck) = t.hit {
                let at = targets.iter().find(|(id, _)| *id == struck);
                let reach = at.map_or(f32::INFINITY, |(_, at)| mob.pos.distance_to(*at));
                assert!(
                    reach <= mob.melee_range() * 1.2 + 0.01,
                    "a swing from {reach:.2} m, past its reach, {}",
                    what(mob, h)
                );
                report.swings += 1;
            }

            // Its route: it is in a chase, after whoever the route leads to,
            // and the route lies within its leash of where they stood.
            let laid = mob.route.laid(&terrain);
            let on = laid.is_some();
            if let Some(laid) = &laid {
                assert!(
                    mob.state == EnemyState::Chase && mob.target == Some(laid.target),
                    "on a route to {} out of its chase of them, {}",
                    laid.target,
                    what(mob, h)
                );
                let leash = mob.leash_range();
                for corner in &laid.corners {
                    let within =
                        corner.is_some_and(|c| c.distance_to(laid.to) <= leash * 0.98 + 0.01);
                    assert!(
                        within,
                        "a route that leaves the map or its leash at {corner:?} (it leads to {:?}), {}",
                        laid.to,
                        what(mob, h)
                    );
                }
            }
            report.on_route += u64::from(on);
            report.routes += u64::from(on && !h.was_on);
            h.was_on = on;

            // When it has walked its routes for so long it is whole again: not
            // sooner, and not later. What let go of it in between has it
            // count from nothing.
            let used = mob.grace_used(now);
            let held = mob.stuck.is_some() || mob.held_carry.is_some();
            let let_go = !hunting || !held || t.hit.is_some() || used < h.used - 1e-3;
            h.used = used;
            h.walked += u32::from(t.walked);
            let made_whole = t.healed && matches!(t.state_before, EnemyState::Chase);
            assert!(
                !made_whole || (h.walked + 1..=h.walked + 2).contains(&(HEAL_TICKS + 1)),
                "made whole on its route after {} ticks of walking one, {}",
                h.walked,
                what(mob, h)
            );
            if made_whole || let_go {
                report.healed += u64::from(made_whole);
                h.walked = 0;
                if hunting {
                    // Wounded again: the next time has something to heal.
                    mob.hp = mob.max_hp * 0.5;
                }
            }
            assert!(
                h.walked <= HEAL_TICKS,
                "it has walked its routes for {} ticks with its wounds on it, {}",
                h.walked,
                what(mob, h)
            );

            // (On a floor over their head: nothing stops it up there. On high
            // ground a way off it is not on that floor yet.)
            let overhead = hunting
                && terrain.deck_at(mob.pos.x, mob.pos.z, mob.pos.y).is_some()
                && after.is_some_and(|(_, at)| {
                    mob.pos.y - at.y > mob.melee_range()
                        && terrain
                            .obstacles()
                            .ceiling(P2::of(*at), BODY_RADIUS, at.y + BODY_HEIGHT)
                            .is_some_and(|underside| underside < mob.pos.y)
                });
            report.overhead += u64::from(overhead);

            // Rule C5.
            let clear = hunting
                && after.is_some_and(|(id, at)| {
                    floor_of(*id)
                        .is_some_and(|floor| clear_run(plan, &terrain, mob.pos, *at, floor))
                });
            h.clear_for = if clear { h.clear_for + 1 } else { 0 };
            if t.hit.is_some() || h.clear_for >= CLEAN_TICKS || !hunting {
                if let Some(hold) = h.hold.take() {
                    report.arrived += u64::from(hold.routed && t.hit.is_some());
                }
            }
            if t.hit.is_some() || !hunting {
                report.gave_up += u64::from(
                    !hunting && matches!(t.state_before, EnemyState::Chase | EnemyState::Attack),
                );
                h.still = None;
                continue;
            }
            let still = mob.is_mezzed() || mob.is_stunned() || mob.is_rooted();
            // Stopped: what stands before it leaves it less than half of its
            // step. (Sliding along a fence at a slant it comes nearer all the
            // while, as over open ground, and is as open as it is there.)
            // (One that came within its reach took no step, having no need of
            // one.)
            let aimed = after
                .filter(|_| {
                    !still && t.state_before == EnemyState::Chase && mob.state == EnemyState::Chase
                })
                .map(|(_, at)| {
                    let step = mob.mob.speed * dt * if t.snared { SNARED } else { 1.0 };
                    t.before.step_toward(*at, step)
                });
            let stopped = aimed.is_some_and(|aimed| {
                mob.pos.xz_distance_to(t.before) < aimed.xz_distance_to(t.before) * 0.5 - 1e-4
            });
            let ran = aimed.is_some() && !stopped && mob.pos.xz_distance_to(t.before) > 1e-3;
            let evading = mob.is_evading(now);
            // (With a clear run before it, or within its reach and swinging
            // when its next swing is due, it is open as anything is.)
            let blow = after.map(|(_, at)| Blow {
                tick,
                from: mob.pos,
                at: *at,
                evading,
                fair: clear || mob.state == EnemyState::Attack,
                ran: ran || clear,
                held_at: h.hold.as_ref().map_or(0, |hold| hold.held_at),
                heeds: mob.held_by_ground || mob.drawn_off || on,
                way: mob.on_its_way(),
                doors: obstacles.open_doors(),
            });
            // (Over their head it is held where its own walk ends up there;
            // one that walks off the edge and in after them is not.)
            let gait = (h.speed, opens);
            let held_now = mob.stuck.is_some()
                || on
                || (stopped && !clear)
                || overhead
                    && blow
                        .as_ref()
                        .is_some_and(|blow| !blow.gets_there(&own, gait, start));
            if h.hold.is_none() && held_now && h.clear_for < CLEAN_TICKS {
                report.held += 1;
                h.hold = Some(Hold {
                    since: tick,
                    ..Hold::default()
                });
            }
            if let (Some(hold), Some(mut blow)) = (h.hold.as_mut(), blow) {
                hold.routed |= on;
                if held_now {
                    hold.held_at = tick;
                }
                // (One that evades is hurt by nobody; but where it runs free
                // while it does, its second of that has begun.)
                if !evading || ran && !on {
                    blow.held_at = hold.held_at;
                    report.open += u64::from(!evading && !blow.fair);
                    hold.blows.push(blow);
                    if hold.unfair + hold.in_doubt() > GRACE_TICKS {
                        // More than its second, as they were counted.
                        hold.look_again(&own, gait, start, &mut report);
                    }
                    let unfair = hold.unfair;
                    report.most_open = report.most_open.max(unfair + hold.in_doubt());
                    assert!(
                        unfair <= GRACE_TICKS,
                        "open to people its own walk does not get it to for {unfair} ticks, {}",
                        what(mob, h)
                    );
                }
            }

            // With whoever it is after standing still, its chase ends in the
            // time the way to them takes: it comes to them, or gives them up.
            match after {
                Some((id, at)) if mob.active_cc.is_empty() => {
                    let same = h
                        .still
                        .is_some_and(|s| s.target == *id && s.at.distance_to(*at) <= 1e-3);
                    if !same {
                        let dist = mob.pos.xz_distance_to(*at);
                        let ask = Ask {
                            from: mob.pos,
                            to: *at,
                            reach: mob.melee_range(),
                            leash: mob.leash_range(),
                            opens_doors: opens,
                        };
                        let by_route = terrain
                            .routes()
                            .and_then(|routes| search::find(routes, &terrain, &ask).0.ok())
                            .map_or(0.0, |found| found.length);
                        let secs = chase_bound(dist, h.speed)
                            .max(by_route / h.speed * 1.5 + 2.0 * MOB_STUCK_SECS + 9.0);
                        h.still = Some(Still {
                            target: *id,
                            at: *at,
                            by: tick + (secs / dt).ceil() as u32,
                        });
                    }
                    assert!(
                        h.still.is_none_or(|s| tick <= s.by),
                        "it has neither come to somebody who stands still nor given them up, {}",
                        what(mob, h)
                    );
                }
                _ => h.still = None,
            }

            // Whoever can, strikes it; and they do to it what else they can.
            if !evading {
                for b in &bodies {
                    *mob.threat.entry(b.id).or_insert(0.0) += 10.0;
                    *mob.aggro.entry(b.id).or_insert(0.0) += 10.0;
                }
                mob.clear_mez();
                if spells {
                    cc_in = cc_in.saturating_sub(1);
                    if cc_in == 0 && !u.is_empty() {
                        cc_in = u.int_in_range(2..=40u32)?;
                        if mob.active_cc.is_empty() {
                            let cc = match u.int_in_range(0..=3u8)? {
                                0 => ActiveCc::new_stun(3.0),
                                1 => ActiveCc::new_mez(12.0),
                                2 => ActiveCc::new_root(15.0),
                                _ => ActiveCc::new_snare(1.0 - SNARED, 20.0),
                            };
                            mob.apply_cc(cc);
                            let frozen = mob.is_mezzed() || mob.is_stunned();
                            report.frozen += u64::from(frozen);
                            report.rooted += u64::from(mob.is_rooted());
                            report.snared += u64::from(!frozen && !mob.is_rooted());
                        }
                    }
                }
            }
        }

        // Now and then the one a creature is not after draws it off the
        // other (a taunt, a heal).
        if bodies.len() > 1 {
            taunt_in = taunt_in.saturating_sub(1);
            if taunt_in == 0 && !u.is_empty() {
                taunt_in = u.int_in_range(2..=120u32)?;
                let who = *u.choose(&ids)?;
                if let Some(mob) = mobs.get_mut(&who) {
                    let most = mob.threat.values().copied().fold(0.0f32, f32::max);
                    let other = bodies.iter().find(|b| mob.target != Some(b.id));
                    if let Some(hate) = other.and_then(|b| mob.threat.get_mut(&b.id)) {
                        *hate = most * 1.5 + 1.0;
                        report.drawn += 1;
                    }
                }
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{RngCore, SeedableRng};

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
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

    /// Every ground of the soak is what its fights take it for: its map has
    /// places, every station is a place somebody stands on with room, the
    /// stations beside the fence are out of the reach of a creature against
    /// its other side, and from station to station there are the ways a body
    /// goes (a hop, the stair, a drop, a doorway, open ground).
    #[test]
    fn the_grounds_are_what_the_fights_take_them_for() {
        let mut ways = [0u32; 6];
        for (which, plan) in PLANS.iter().enumerate() {
            let made = ground(which);
            assert!(made.routes.block_count() > 4, "ground {which} has a map");
            assert_eq!(made.routes.check(), Ok(()));
            let all = stations(plan, &made.terrain);
            assert!(all.len() >= 6, "ground {which}: {all:?}");
            for s in &all {
                assert!(
                    made.terrain.obstacles().is_free_at(
                        P2::of(s.at),
                        BODY_RADIUS,
                        Span::on_foot(s.at.y)
                    ),
                    "ground {which}: no room at {s:?}"
                );
                // A place of the map, or within a step of one: a creature can
                // be sent there.
                assert!(
                    made.routes.near(&made.terrain, s.at, 0.5).is_some(),
                    "ground {which}: {s:?} is nowhere near a place of the map"
                );
            }
            for (from, a) in all.iter().enumerate() {
                for to in 0..all.len() {
                    let Some(going) = way(&made.terrain, plan, &all, from, to, false) else {
                        continue;
                    };
                    let kind = match (going.hop, going.door, a.kind, all[to].kind) {
                        (true, ..) => 0,
                        (_, _, Kind::Shore(across), _) if across == to => 5,
                        (_, _, Kind::Edge(below), _) if below == to => 2,
                        (_, Some(_), ..) => 1,
                        (_, _, Kind::Deck, Kind::Drop) => 2,
                        (_, _, Kind::Deck, _) | (_, _, _, Kind::Deck) => 3,
                        _ => 4,
                    };
                    ways[kind] += 1;
                    let began = going.at(&made.terrain);
                    assert!(going.ticks >= 1 && began.distance_to(a.at) < 0.05);
                    let mut end = going.clone();
                    end.done = end.ticks;
                    let ended = end.at(&made.terrain);
                    assert!(ended.distance_to(all[to].at) < 0.05, "{end:?}");
                }
            }
        }
        // Hops, doorways, drops, stairs, walks and swims, all of them
        // somewhere.
        assert!(ways.iter().all(|n| *n > 3), "{ways:?}");
    }

    /// Random fights (the header) with creatures that get to people only by
    /// a way round: whatever they do about it, a blow lands in one second's
    /// ticks and no more, a creature held on its routes is made whole in its
    /// time, and one that is after somebody who stands still comes to them or
    /// gives them up. More on request, the first the same ones:
    /// `PD_SOAK_ROUNDS=20000 cargo test --release random_ways_round`. A
    /// failure prints the fight's bytes; `PD_SOAK_ROUND_HEX=<bytes>` plays
    /// that one alone, and `PD_SOAK_SEED=7` other fights than the ones of
    /// every day.
    #[test]
    fn random_ways_round_are_worth_one_second() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Mutex;
        const EVERY_DAY: usize = 400;
        /// Fights drawn from one seed, and played by one thread: they are the
        /// same fights however many threads there are.
        const SHARE: usize = 20;
        if let Ok(asked) = std::env::var("PD_SOAK_ROUND_HEX") {
            println!("{:?}", mob_way_round(&unhex(&asked)));
            return;
        }
        let seed = std::env::var("PD_SOAK_SEED")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0x445f_524f_554e);
        let fights = std::env::var("PD_SOAK_ROUNDS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map_or(EVERY_DAY, |asked| asked.max(EVERY_DAY));
        let _one_at_a_time = crate::world::every_core();
        let next = AtomicUsize::new(0);
        let total = Mutex::new(RoundReport::default());
        let cores = std::thread::available_parallelism().map_or(4, |c| c.get());
        std::thread::scope(|scope| {
            for _ in 0..cores {
                scope.spawn(|| loop {
                    let share = next.fetch_add(1, Ordering::Relaxed);
                    if share * SHARE >= fights {
                        break;
                    }
                    let mut rng = rand::rngs::StdRng::seed_from_u64(seed ^ ((share as u64) << 48));
                    let mut buf: Vec<u8> = Vec::with_capacity(1024);
                    for _ in 0..SHARE {
                        buf.clear();
                        buf.resize(160 + (rng.next_u32() as usize) % 700, 0);
                        rng.fill_bytes(&mut buf);
                        let played = std::panic::catch_unwind(|| mob_way_round(&buf));
                        let report = played.unwrap_or_else(|why| {
                            eprintln!("a fight failed; PD_SOAK_ROUND_HEX={}", hex(&buf));
                            std::panic::resume_unwind(why)
                        });
                        *total.lock().expect("no fight panics") += report;
                    }
                });
            }
        });
        let total = total.into_inner().expect("no fight panics");
        println!("{total:?}");
        // The fights were what they are taken for: creatures by the hundred
        // held and off on their routes, made whole on them, over the heads of
        // those they were after, and every way out used by those they were
        // after. (Something under half of what a day's fights come to.)
        let enough = total.ticks > 1_000_000
            && total.held > 1_400
            && total.routes > 1_200
            && total.on_route > 45_000
            && total.told_no > 600
            && total.arrived > 340
            && total.healed > 50
            && total.gave_up > 30
            && total.swings > 9_000
            && total.fair > 10_000
            && total.fair < total.looked
            && total.overhead > 350
            && [
                total.hops,
                total.stairs,
                total.drops,
                total.swims,
                total.doorways,
            ]
            .into_iter()
            .zip([700, 70, 80, 180, 400])
            .all(|(times, least)| times > least)
            && total.shut_by_hand > 110
            && total.doors_opened > 40
            && total.doors_shut > 110
            && total.drawn > 1_800
            && total.frozen.min(total.rooted).min(total.snared) > 450;
        assert!(enough, "the fights hardly came to anything: {total:?}");
    }
}
