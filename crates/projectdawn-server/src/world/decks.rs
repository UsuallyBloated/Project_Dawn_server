//! Decks (the client repo's docs/design/vehicles.md, slice 1c): a floor on a
//! vehicle that the people aboard walk about on while it carries them. This
//! module is a deck's data, its load checks and the pure rule of a body's step
//! on one; `vehicles.rs` holds the kinds a deck belongs to, and
//! `tick/vehicles.rs` moves the people.
//!
//! Everything here is in the vehicle's own frame: +x to its right, -z ahead, y
//! up from the base of its hull. A body on a deck takes its step in that frame
//! and is put in the world from the vehicle's pose afterwards, so however the
//! vehicle flies or turns nobody slides, lags behind or is left in the air.
//!
//! The step is the walk on the ground (`tick/movement.rs`) over a flat floor:
//! the same solids rule (`obstacles.rs`), the same step up, the same jump and
//! fall (`fall.rs`). Three things are a deck's own:
//!
//! - It ends at its outline, and a body's whole circle stays inside it at any
//!   height: a wall stands round the outline that no step, jump or slide
//!   crosses. Nobody leaves a deck by walking off it (`Disembark` is the way).
//! - A fall on it costs nothing. Whatever can be stood on aboard is no higher
//!   over the floor than a drop that hurts nobody (`fall::SAFE_DROP`); anything
//!   taller is a wall, not a floor.
//! - A body stays up on a thing's top until no part of it is over that thing,
//!   and then falls beside it. (On the ground the client's own physics rolls
//!   a body off an edge; here there is no physics under it, on either side,
//!   and a body set clear of a crate's side the moment its middle passed the
//!   edge would jump sideways by its own radius.) So it walks over a gap
//!   narrower than itself, and is never let down into one.
//!
//! On its feet a body stands on something: the deck's floor, or the top of a
//! thing part of it is over. Its side may be over a top within a step above
//! its feet (that is how a bench is walked onto); when it comes down past
//! where that is still a step, with nothing under it to hold it up, the thing
//! is a wall to it and it is put out of its side, by as far as it was into it
//! and no further (`Deck::step`).
//!
//! The client takes the same step for its own body (its
//! `scripts/deck_walk.gd`), held to this one by
//! `data/deck_step_fixtures.txt` (`tools/check_deck_step.gd`).

use super::connection::Vec3f;
use super::fall::{self, Vertical};
use super::obstacles::{
    Obstacles, Prism, Span, BODY_HEIGHT, BODY_RADIUS, FLAG_STAND, FLAG_WALK, FREE_SLACK, P2,
    STEP_UP,
};
use super::terrain::DECK_EPS;
use super::vehicles::{HullCircle, Seat, MAX_HULL_OFFSET, MAX_VEHICLE_CAPACITY, MAX_VEHICLE_TOP};
use serde::Deserialize;

/// The most a deck may be made of.
pub const MAX_DECK_CORNERS: usize = 16;
pub const MAX_DECK_SOLIDS: usize = 64;
pub const MAX_GANGWAYS: usize = 8;
/// How near a seat somebody aboard must stand to take it, m across the deck.
/// Lockstep with the client's `VehicleDefinitions.SEAT_REACH`.
pub const SEAT_REACH: f32 = 2.0;
/// How far from the hull's edge the ground end of a gangway may be, m.
pub const MAX_GANGWAY_OUT: f32 = 3.0;
/// The wall round a deck: how thick, how far under the floor it begins and how
/// far over it ends, m. (A solid that is no floor is a column from its
/// underside up whatever its top, so the top is only a number.)
const WALL_THICK: f32 = 1.0;
const WALL_UNDER: f32 = 1.0;
const WALL_OVER: f32 = 100.0;
/// Two heights this near are one, m: a body a hair under a top's height is
/// standing on it (the client's sums are not the server's).
const LEVEL_EPS: f32 = 0.001;
/// How finely the load check reads whether the deck lies inside the hull, m.
const EDGE_SAMPLE: f32 = 0.05;
const FLOOR_SAMPLE: f32 = 0.25;
/// How near a reach (a step, a jump) the rise from one floor to a top beside
/// it may not be, m. At the reach itself the answer turns on the last bit of
/// a sum, and the client's sum is not the server's.
const REACH_MARGIN: f32 = 0.01;
/// Two things on a deck this near each other are stepped or jumped between.
const BESIDE: f32 = 1.0;

/// How high a jump rises over where it began, m.
fn jump_rise() -> f32 {
    fall::JUMP_SPEED * fall::JUMP_SPEED / (2.0 * fall::GRAVITY)
}

/// A way on and off: a place on the deck's floor, where someone coming aboard
/// by it is stood, and a place beside the hull, where someone leaving by it is
/// put (when a body may be put there: `vehicles::way_off`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gangway {
    pub deck: P2,
    pub ground: P2,
}

/// The `[vehicle.deck]` table of a row of `data/vehicles.toml`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawDeck {
    /// The floor's height over the hull's base.
    floor: f32,
    /// How many may be aboard at once, in seats and on the deck together.
    capacity: usize,
    /// Corners `[x, z]`: convex, counter-clockwise with x to the right and z
    /// up the page (stern at the top).
    outline: Vec<[f32; 2]>,
    /// `[deck x, deck z, ground x, ground z]`.
    gangways: Vec<[f32; 4]>,
    /// What stands on the deck: boxes `[x0, z0, x1, z1, base, top]` and round
    /// posts `[x, z, radius, base, top]`, heights over the hull's base.
    #[serde(default)]
    boxes: Vec<[f32; 6]>,
    #[serde(default)]
    posts: Vec<[f32; 5]>,
}

/// A deck, built from its table (`Deck::build`) and checked against the kind
/// it belongs to (`Deck::check`).
#[derive(Debug, Clone)]
pub struct Deck {
    pub floor: f32,
    pub capacity: usize,
    pub outline: Vec<P2>,
    pub gangways: Vec<Gangway>,
    /// What stops a body on the deck: what stands on it, then the wall round
    /// its outline (one prism an edge).
    solids: Obstacles,
    /// How many of `solids` stand on the deck (the rest are the wall).
    standing: usize,
}

/// A body on a deck: where its feet are and which way it faces, in the
/// vehicle's frame, and its jump or fall.
#[derive(Debug, Clone, Copy)]
pub struct OnDeck {
    pub pos: Vec3f,
    pub yaw: f32,
    pub vertical: Vertical,
}

/// The corners of a post's eight-sided outline round a point, as shares of its
/// radius, written out so this and the client's copy build the same prism.
const OCTAGON: [(f32, f32); 8] = [
    (1.0, 0.0),
    (0.70710677, 0.70710677),
    (0.0, 1.0),
    (-0.70710677, 0.70710677),
    (-1.0, 0.0),
    (-0.70710677, -0.70710677),
    (0.0, -1.0),
    (0.70710677, -0.70710677),
];

/// How far inside an outline a point is: its distance to the nearest edge,
/// negative outside. (For a convex outline the nearest edge's line says it.)
fn depth_in(outline: &[P2], p: P2) -> f32 {
    let mut depth = f32::INFINITY;
    for (k, &a) in outline.iter().enumerate() {
        let b = outline[(k + 1) % outline.len()];
        let (ex, ez) = (b.x - a.x, b.z - a.z);
        let length = (ex * ex + ez * ez).sqrt();
        // Counter-clockwise: the inside is to the left of each edge.
        depth = depth.min((ex * (p.z - a.z) - ez * (p.x - a.x)) / length);
    }
    depth
}

fn in_hull(hull: &[HullCircle], p: P2, spare: f32) -> bool {
    hull.iter()
        .any(|c| p.dist_to(P2::new(c.x, c.z)) + spare <= c.r + 1e-4)
}

impl Deck {
    pub fn build(raw: &RawDeck) -> Result<Self, String> {
        let numbers = raw
            .outline
            .iter()
            .flatten()
            .chain(raw.gangways.iter().flatten())
            .chain(raw.boxes.iter().flatten())
            .chain(raw.posts.iter().flatten())
            .chain(std::iter::once(&raw.floor));
        if let Some(v) = numbers.into_iter().find(|v| !v.is_finite()) {
            return Err(format!("the deck has a number that is none, {v}"));
        }
        if !(3..=MAX_DECK_CORNERS).contains(&raw.outline.len()) {
            return Err(format!(
                "a deck's outline has 3 to {MAX_DECK_CORNERS} corners, not {}",
                raw.outline.len()
            ));
        }
        let standing = raw.boxes.len() + raw.posts.len();
        if standing > MAX_DECK_SOLIDS {
            return Err(format!(
                "{standing} things stand on the deck, more than {MAX_DECK_SOLIDS}"
            ));
        }
        let outline: Vec<P2> = raw.outline.iter().map(|&[x, z]| P2::new(x, z)).collect();
        // The outline is a prism's: convex, counter-clockwise, with an area.
        Obstacles::from_prisms(&[Prism {
            flags: FLAG_WALK,
            base: 0.0,
            top: 1.0,
            sight_scale: 1.0,
            corners: outline.clone(),
        }])
        .map_err(|e| format!("the deck's outline: {e}"))?;

        // What can be stood on is what a body falls off unhurt.
        let flags = |top: f32| {
            if top - raw.floor <= fall::SAFE_DROP {
                FLAG_WALK | FLAG_STAND
            } else {
                FLAG_WALK
            }
        };
        let mut prisms: Vec<Prism> = Vec::with_capacity(standing + outline.len());
        for &[x0, z0, x1, z1, base, top] in &raw.boxes {
            prisms.push(Prism {
                flags: flags(top),
                ..Prism::rect(x0, z0, x1, z1, base, top)
            });
        }
        for &[x, z, r, base, top] in &raw.posts {
            if !(r > 0.0) {
                return Err(format!("a post of radius {r}"));
            }
            prisms.push(Prism {
                flags: flags(top),
                base,
                top,
                sight_scale: 1.0,
                corners: OCTAGON
                    .iter()
                    .map(|(cx, cz)| P2::new(x + cx * r, z + cz * r))
                    .collect(),
            });
        }
        if let Some(p) = prisms.iter().find(|p| !(p.top > p.base)) {
            return Err(format!(
                "something on the deck reaches from {} to {}",
                p.base, p.top
            ));
        }
        // The wall: outside each edge, along the whole of it. Two of them meet
        // at each corner, so no circle passes between them.
        for (k, &a) in outline.iter().enumerate() {
            let b = outline[(k + 1) % outline.len()];
            let (ex, ez) = (b.x - a.x, b.z - a.z);
            let length = (ex * ex + ez * ez).sqrt();
            if !(length > 0.01) {
                return Err("two corners of the deck's outline are one".into());
            }
            let (nx, nz) = (ez / length * WALL_THICK, -ex / length * WALL_THICK);
            prisms.push(Prism {
                flags: FLAG_WALK,
                base: raw.floor - WALL_UNDER,
                top: raw.floor + WALL_OVER,
                sight_scale: 1.0,
                corners: vec![
                    b,
                    a,
                    P2::new(a.x + nx, a.z + nz),
                    P2::new(b.x + nx, b.z + nz),
                ],
            });
        }
        let solids = Obstacles::from_prisms(&prisms).map_err(|e| format!("the deck's {e}"))?;
        Ok(Deck {
            floor: raw.floor,
            capacity: raw.capacity,
            outline,
            gangways: raw
                .gangways
                .iter()
                .map(|&[dx, dz, gx, gz]| Gangway {
                    deck: P2::new(dx, dz),
                    ground: P2::new(gx, gz),
                })
                .collect(),
            solids,
            standing,
        })
    }

    /// Every load rule of a deck against the kind it belongs to: a deck lies
    /// inside the hull that meets the world for it, nobody's head on it is
    /// over the kind's top, and every place somebody is put is one a body can
    /// stand at.
    pub fn check(
        &self,
        hull: &[HullCircle],
        seats: &[Seat],
        top: f32,
        waterline: f32,
    ) -> Result<(), String> {
        if !(self.floor >= waterline && self.floor <= MAX_VEHICLE_TOP) {
            return Err(format!(
                "the deck's floor, {}, is under the waterline or over any vehicle",
                self.floor
            ));
        }
        if !(seats.len()..=MAX_VEHICLE_CAPACITY).contains(&self.capacity) {
            return Err(format!(
                "a vehicle with {} seats carries {} at most; {MAX_VEHICLE_CAPACITY} is the most any may",
                seats.len(),
                self.capacity
            ));
        }
        if self
            .outline
            .iter()
            .any(|p| p.x.abs() > MAX_HULL_OFFSET || p.z.abs() > MAX_HULL_OFFSET)
        {
            return Err("the deck reaches further than any hull may".into());
        }
        // The hull answers for everything on the deck: no part of the deck, and
        // nothing that stands on it, is outside the hull's circles or over its
        // top. A body's whole circle stays on the deck, so its height is all
        // that is left to ask: on the highest thing it can stand on, jumping.
        for (k, &a) in self.outline.iter().enumerate() {
            let b = self.outline[(k + 1) % self.outline.len()];
            let steps = (a.dist_to(b) / EDGE_SAMPLE).ceil() as usize;
            for i in 0..=steps {
                let f = i as f32 / steps as f32;
                let p = P2::new(a.x + (b.x - a.x) * f, a.z + (b.z - a.z) * f);
                if !in_hull(hull, p, 0.0) {
                    return Err(format!(
                        "the deck's edge at ({:.2}, {:.2}) is outside the hull",
                        p.x, p.z
                    ));
                }
            }
        }
        for p in self.floor_points() {
            if !in_hull(hull, p, 0.0) {
                return Err(format!(
                    "the deck at ({:.2}, {:.2}) is outside the hull",
                    p.x, p.z
                ));
            }
        }
        let mut highest = self.floor;
        for p in (0..self.standing).filter_map(|i| self.solids.prism(i)) {
            if p.top > top {
                return Err(format!(
                    "something on the deck reaches {} m, over the kind's top",
                    p.top
                ));
            }
            if let Some(c) = p.corners.iter().find(|c| !in_hull(hull, **c, 0.0)) {
                return Err(format!(
                    "something on the deck at ({:.2}, {:.2}) is outside the hull",
                    c.x, c.z
                ));
            }
            if p.flags & FLAG_STAND != 0 {
                highest = highest.max(p.top);
            }
        }
        // No top stands exactly a step or a jump over the floor, or over a
        // top beside it.
        let tops: Vec<Prism> = self
            .standing()
            .filter(|p| p.flags & FLAG_STAND != 0)
            .collect();
        let beside = |a: &Prism, b: &Prism| {
            a.corners.iter().any(|c| depth_in(&b.corners, *c) > -BESIDE)
                || b.corners.iter().any(|c| depth_in(&a.corners, *c) > -BESIDE)
        };
        for (i, a) in tops.iter().enumerate() {
            let under = std::iter::once(self.floor)
                .chain(tops[..i].iter().filter(|b| beside(a, b)).map(|b| b.top));
            for other in under {
                let rise = (a.top - other).abs();
                for reach in [STEP_UP, jump_rise()] {
                    if (rise - reach).abs() < REACH_MARGIN {
                        return Err(format!(
                            "a top at {} stands {rise:.3} m from a floor at {other}, too near \
                             the reach of {reach} m to call",
                            a.top
                        ));
                    }
                }
            }
        }
        let head = highest + jump_rise() + BODY_HEIGHT;
        if !(head <= top) {
            return Err(format!(
                "a head on the deck reaches {head:.2} m and the kind's top is {top}"
            ));
        }
        if self.gangways.is_empty() || self.gangways.len() > MAX_GANGWAYS {
            return Err(format!(
                "a deck has 1 to {MAX_GANGWAYS} gangways, not {}",
                self.gangways.len()
            ));
        }
        for (n, g) in self.gangways.iter().enumerate() {
            if self.floor_at(g.deck, f32::MAX) != self.floor || !self.room_at(g.deck, self.floor) {
                return Err(format!(
                    "gangway {n} stands nobody on the deck's floor at ({}, {})",
                    g.deck.x, g.deck.z
                ));
            }
            let out = hull
                .iter()
                .map(|c| g.ground.dist_to(P2::new(c.x, c.z)) - c.r)
                .fold(f32::INFINITY, f32::min);
            if !(BODY_RADIUS..=MAX_GANGWAY_OUT).contains(&out) {
                return Err(format!(
                    "gangway {n} ends {out:.2} m from the hull, not {BODY_RADIUS} to {MAX_GANGWAY_OUT}"
                ));
            }
        }
        for (n, seat) in seats.iter().enumerate() {
            let up = self.out_of_seat(seat, 0.0);
            if up.pos.y > seat.y + DECK_EPS || !self.room_at(P2::of(up.pos), up.pos.y) {
                return Err(format!("nobody can get up out of seat {n}"));
            }
        }
        Ok(())
    }

    /// Points all over the deck's floor, `FLOOR_SAMPLE` apart.
    fn floor_points(&self) -> impl Iterator<Item = P2> + '_ {
        let far = self
            .outline
            .iter()
            .fold(0.0f32, |far, p| far.max(p.x.abs()).max(p.z.abs()));
        let n = (far / FLOOR_SAMPLE).ceil() as i32;
        (-n..=n)
            .flat_map(move |iz| {
                (-n..=n).map(move |ix| P2::new(ix as f32 * FLOOR_SAMPLE, iz as f32 * FLOOR_SAMPLE))
            })
            .filter(|p| depth_in(&self.outline, *p) >= 0.0)
    }

    /// What stands on the deck (not the wall round it).
    pub fn standing(&self) -> impl Iterator<Item = Prism> + '_ {
        (0..self.standing).filter_map(|i| self.solids.prism(i))
    }

    /// Whether a body with its middle at `p` is wholly on the deck (give or
    /// take the overlap the solids rule allows).
    pub fn holds(&self, p: P2) -> bool {
        depth_in(&self.outline, p) >= BODY_RADIUS - 2.0 * FREE_SLACK
    }

    /// Whether a body on its feet at `y` has room at `p`: on the deck, and in
    /// nothing that stands on it.
    pub fn room_at(&self, p: P2, y: f32) -> bool {
        self.holds(p) && self.solids.is_free_at(p, BODY_RADIUS, Span::on_foot(y))
    }

    /// The floor under a body's middle: the top of the highest thing there it
    /// could stand on, no higher than `max_y`, or the deck's own floor.
    pub fn floor_at(&self, p: P2, max_y: f32) -> f32 {
        self.solids
            .stand_top(p, max_y)
            .map_or(self.floor, |top| top.max(self.floor))
    }

    /// A body stood on the floor at a gangway's deck end, facing `yaw`.
    pub fn at_gangway(&self, gangway: &Gangway, yaw: f32) -> OnDeck {
        OnDeck {
            pos: Vec3f {
                x: gangway.deck.x,
                y: self.floor,
                z: gangway.deck.z,
            },
            yaw,
            vertical: Vertical::default(),
        }
    }

    /// A body that got up out of a seat: on its feet where the seat is, on
    /// what the seat stands on (a bench, the deck), facing `yaw`.
    pub fn out_of_seat(&self, seat: &Seat, yaw: f32) -> OnDeck {
        let p = P2::new(seat.x, seat.z);
        OnDeck {
            pos: Vec3f {
                x: p.x,
                y: self.floor_at(p, seat.y + DECK_EPS),
                z: p.z,
            },
            yaw,
            vertical: Vertical::default(),
        }
    }

    /// The gangways, the one whose end `near` reads as nearest to `p` first.
    pub fn gangways_by(&self, p: P2, near: impl Fn(&Gangway) -> P2) -> Vec<Gangway> {
        let mut out = self.gangways.clone();
        out.sort_by(|a, b| near(a).dist_to(p).total_cmp(&near(b).dist_to(p)));
        out
    }

    /// Whether someone aboard at `from` is near enough to a seat to take it:
    /// within `SEAT_REACH` across the deck, along a run a body could make (not
    /// through the cabin's wall, nor up onto a deck it would have to climb).
    pub fn seat_in_reach(&self, from: Vec3f, seat: &Seat) -> bool {
        let (here, there) = (P2::of(from), P2::new(seat.x, seat.z));
        here.dist_to(there) <= SEAT_REACH
            && self
                .solids
                .run_clear_at(here, there, BODY_RADIUS, Span::on_foot(from.y))
    }

    /// The heights a body in this vertical state fills with its feet at `y`,
    /// for the solids rule. On its feet it steps up `STEP_UP`. In the air it
    /// steps up nothing, except that what it could have stepped onto where it
    /// jumped is no wall to it until it comes down past there: it may have been
    /// part-way over that when it jumped, and would be shoved out of its side.
    /// (On a deck `from_y` is where the body left its footing, for as long as
    /// it is in the air: `come_to` keeps it so.)
    fn span(vertical: &Vertical, y: f32) -> Span {
        if !vertical.airborne {
            Span::on_foot(y)
        } else if y >= vertical.from_y {
            Span {
                feet: y,
                up: (vertical.from_y + STEP_UP - y).max(0.0),
                ..Span::in_air(y)
            }
        } else {
            Span::in_air(y)
        }
    }

    /// The height a body whose middle is at `p` stays up at when it would come
    /// down from `from` to `to` and part of it is over something in between:
    /// the top of the highest such thing, where it has room standing there.
    /// `None` when nothing under it holds it up (what it is against is
    /// higher than it was).
    ///
    /// It stands on the top itself. (Asked as "the lowest height it fits at",
    /// a body on its feet may be half a metre under a top it could step onto:
    /// one run off a top half a metre to a run's reach high stood that far
    /// under it, in the air beside it, until it took another step.)
    fn edge_under(&self, p: P2, from: f32, to: f32) -> Option<f32> {
        self.solids
            .top_under(p, BODY_RADIUS, from + LEVEL_EPS)
            .filter(|top| *top > to)
            .filter(|top| self.solids.is_free_at(p, BODY_RADIUS, Span::on_foot(*top)))
    }

    /// Across the deck from `here` towards `want`, a body filling `span`:
    /// where it ends, sliding along what it meets, never off the deck. A body
    /// found inside something (this rule never leaves one there; the client's
    /// is put where the server's word blends it) spends the step getting out,
    /// by as far as it overlaps and no further: the ground's rule looks round
    /// for the nearest room (`Obstacles::clear_of_at`), and on a deck that can
    /// be the other side of a cabin's wall.
    fn walk(&self, here: P2, want: P2, span: Span) -> P2 {
        if !self.solids.is_free_at(here, BODY_RADIUS, span) {
            let out = self.solids.pushed_clear_at(here, BODY_RADIUS, span);
            let good = self.solids.is_free_at(out, BODY_RADIUS, span) && self.holds(out);
            return if good { out } else { here };
        }
        let got = self.solids.resolve_at(here, want, BODY_RADIUS, span);
        let to = P2::new(got.x, got.z);
        // (The wall holds the outline by itself; this is the guard that a
        // body is never off the deck whatever stands on it.)
        if self.holds(to) {
            to
        } else {
            here
        }
    }

    /// One tick (or, for the client, one frame) of a body on the deck: across
    /// it by `(dx, dz)`, into the air when it asks to `jump` and is not in it
    /// already, up onto a top within a step, down after one, or on with its
    /// fall. Whether it jumped comes back. The facing is the caller's.
    ///
    /// Held here, whatever is asked: the body's circle stays inside the
    /// outline and out of everything on the deck its height meets; its feet
    /// are never under the floor; its head never goes up into an underside; it
    /// comes down only where there is room for the whole of it; and on its
    /// feet it stands on something.
    pub fn step(&self, body: &mut OnDeck, (dx, dz): (f32, f32), jump: bool, dt: f32) -> bool {
        let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        let (dx, dz) = if dx.is_finite() && dz.is_finite() {
            (dx, dz)
        } else {
            (0.0, 0.0)
        };
        let from = body.pos;
        let here = P2::of(from);
        let jumped = jump && !body.vertical.airborne;
        if jumped {
            body.vertical = fall::jump(from.y);
        }
        let start = body.vertical;
        let span = Self::span(&start, from.y);
        let to = self.walk(here, P2::new(from.x + dx, from.z + dz), span);
        let (to, y, vertical) = self
            .come_to(&start, from, to, dt)
            .or_else(|(at, low)| {
                // It would come down against the side of something it was
                // part-way onto (a top within a step of where it stood, or of
                // where it jumped from) with nothing under it to hold it up:
                // that is a wall to it now, and it is put out of it, by as
                // far as it was into it and no further than its own radius.
                // (Left there, on its feet at the height it last had room
                // at, it stood in the air beside the thing.)
                let out = self.solids.pushed_clear_at(at, BODY_RADIUS, low);
                let room = at.dist_to(out) <= BODY_RADIUS + FREE_SLACK
                    && self.holds(out)
                    && self.solids.is_free_at(out, BODY_RADIUS, low)
                    && self.solids.is_free_at(out, BODY_RADIUS, span);
                if room {
                    self.come_to(&start, from, out, dt)
                } else {
                    Err((at, low))
                }
            })
            // No room beside it either: it does not go across, and comes down
            // where it is if it can.
            .or_else(|_| self.come_to(&start, from, here, dt))
            // Wedged (a gap under it narrower than itself, between something
            // it was part-way onto and a wall): it stays as it is.
            .unwrap_or((here, from.y, Vertical::default()));
        body.pos = Vec3f {
            x: to.x,
            y,
            z: to.z,
        };
        body.vertical = vertical;
        jumped
    }

    /// The rest of a step, for a body that began it at `from` in the state
    /// `start` and is now across the deck at `to`: up onto a top within a
    /// step, down after one, or on with its jump or fall. Where it ends, how
    /// high, and in what state; or, when it would come down where it has no
    /// room and nothing under it holds it up, where that is and what it would
    /// fill there.
    fn come_to(
        &self,
        start: &Vertical,
        from: Vec3f,
        to: P2,
        dt: f32,
    ) -> Result<(P2, f32, Vertical), (P2, Span)> {
        let here = P2::of(from);
        let mut to = to;
        let mut vertical = *start;
        let span = Self::span(&vertical, from.y);
        let mut floor = self.floor_at(to, from.y + span.up);
        // A step up under something that hangs too low for the head is not
        // taken (`Terrain::head_meets_underside`).
        let too_low = |p: P2, feet: f32| {
            self.solids
                .ceiling(p, BODY_RADIUS, from.y + BODY_HEIGHT)
                .is_some_and(|under| feet + BODY_HEIGHT > under)
        };
        if floor > from.y && too_low(to, floor) {
            to = here;
            floor = self.floor_at(here, from.y);
        }
        // Where it left its footing, for a body in the air already.
        let left_at = vertical.airborne.then_some(vertical.from_y);
        // (What a landing would cost is not read: nothing, on a deck.)
        let (mut y, _) =
            fall::vertical_step(&mut vertical, from.y, floor, true, here.dist_to(to), dt);
        // `fall.rs` raises `from_y` as a body rises, to measure its fall from
        // the top of it. A fall here costs nothing, and `span` reads `from_y`
        // as where the body left its footing: raised, the step it had there
        // went up with it, half a metre over its feet at every height of a
        // jump, so a jump mounted what stood a jump and a step up (1.7 m),
        // and a body whose side alone had got over such a thing came to
        // stand in the air beside it (the review of 2026-12-22).
        if vertical.airborne {
            vertical.from_y = left_at.unwrap_or(from.y);
        }
        if y > from.y && vertical.airborne {
            // Going up, the head stops under what hangs over it.
            if let Some(under) = self
                .solids
                .ceiling(to, BODY_RADIUS, from.y + BODY_HEIGHT)
                .filter(|under| y + BODY_HEIGHT > *under)
            {
                y = (under - BODY_HEIGHT).max(from.y);
                vertical.vy = vertical.vy.min(0.0);
            }
        }
        if y < from.y {
            let after = Self::span(&vertical, y);
            if !self.solids.is_free_at(to, BODY_RADIUS, after) {
                // Part of it is still over what it stood on, or over what it
                // is coming down beside: it stands on the edge of that.
                y = self.edge_under(to, from.y, y).ok_or((to, after))?;
                vertical = Vertical::default();
            }
        }
        Ok((to, y, vertical))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rand::{Rng, SeedableRng};

    const DT: f32 = 0.05;
    /// A full-speed tick: 5 m/s for 50 ms.
    const STEP: f32 = 0.25;

    const HULL: [HullCircle; 5] = [
        HullCircle {
            x: 0.0,
            z: -4.0,
            r: 3.0,
        },
        HullCircle {
            x: 0.0,
            z: -2.0,
            r: 3.0,
        },
        HullCircle {
            x: 0.0,
            z: 0.0,
            r: 3.0,
        },
        HullCircle {
            x: 0.0,
            z: 2.0,
            r: 3.0,
        },
        HullCircle {
            x: 0.0,
            z: 4.0,
            r: 3.0,
        },
    ];
    const SEATS: [Seat; 2] = [
        Seat {
            x: 0.0,
            y: 1.0,
            z: 4.5,
        },
        Seat {
            x: -1.6,
            y: 1.45,
            z: 0.0,
        },
    ];

    /// A deck ten metres long and four and a half wide with a pointed bow, its
    /// floor a metre over the hull's base: a bench down one side (a step up),
    /// a crate a jump gets onto, a cupboard nobody stands on, a beam a body
    /// walks under and cannot jump under, a post.
    const DECK: &str = r#"
floor = 1.0
capacity = 8
outline = [[2.2, 5.5], [-2.2, 5.5], [-2.2, -3.0], [-0.8, -5.5], [0.8, -5.5], [2.2, -3.0]]
gangways = [[1.6, 1.0, 3.9, 1.0], [-1.6, 2.0, -3.9, 2.0]]
boxes = [
  [-2.2, -0.8, -1.2, 0.8, 1.0, 1.45],
  [0.9, -2.4, 2.0, -1.3, 1.0, 2.1],
  [-0.5, 2.0, 0.5, 2.6, 1.0, 3.6],
  [-2.2, -2.6, 0.2, -2.2, 3.1, 3.3],
]
posts = [[0.0, -4.4, 0.2, 1.0, 6.0]]
"#;

    fn raw() -> RawDeck {
        toml::from_str(DECK).expect("the test deck's table reads")
    }

    pub(crate) fn deck() -> Deck {
        let deck = Deck::build(&raw()).expect("the test deck builds");
        deck.check(&HULL, &SEATS, 7.0, 0.0)
            .expect("the test deck passes its checks");
        deck
    }

    fn stood(deck: &Deck, x: f32, z: f32) -> OnDeck {
        let p = P2::new(x, z);
        let y = deck.floor_at(p, f32::MAX);
        assert!(deck.room_at(p, y), "no room at ({x}, {z})");
        OnDeck {
            pos: Vec3f { x, y, z },
            yaw: 0.0,
            vertical: Vertical::default(),
        }
    }

    /// What every step must leave true.
    fn sound(deck: &Deck, body: &OnDeck, what: &str) {
        let p = P2::of(body.pos);
        assert!(deck.holds(p), "{what}: off the deck at {:?}", body.pos);
        assert!(
            body.pos.y >= deck.floor - 1e-4,
            "{what}: under the floor at {:?}",
            body.pos
        );
        let span = Deck::span(&body.vertical, body.pos.y);
        assert!(
            deck.solids.is_free_at(p, BODY_RADIUS, span),
            "{what}: inside something at {:?} ({:?})",
            body.pos,
            body.vertical
        );
        assert!(
            stands(deck, body),
            "{what}: on its feet with nothing under them at {:?}",
            body.pos
        );
    }

    /// On its feet a body stands on something: the floor under its middle, or
    /// the top of a thing part of it is over.
    fn stands(deck: &Deck, body: &OnDeck) -> bool {
        let (p, y) = (P2::of(body.pos), body.pos.y);
        body.vertical.airborne
            || (y - deck.floor_at(p, y + 1e-3)).abs() < 2e-3
            || deck
                .solids
                .top_under(p, BODY_RADIUS, y + 1e-3)
                .is_some_and(|top| (y - top).abs() < 2e-3)
    }

    /// Flat out every way for ten seconds, a body ends against the rail and
    /// never over it, on its feet and in the air.
    #[test]
    fn nobody_walks_or_jumps_off_a_deck() {
        let deck = deck();
        for k in 0..32 {
            let a = k as f32 * std::f32::consts::TAU / 32.0;
            for jumping in [false, true] {
                let mut body = stood(&deck, 1.0, 0.5);
                for _ in 0..200 {
                    // (Eight times a run: no speed carries a body over it.)
                    let pace = STEP * if k % 2 == 0 { 1.0 } else { 8.0 };
                    deck.step(&mut body, (a.cos() * pace, a.sin() * pace), jumping, DT);
                    sound(&deck, &body, "at the rail");
                }
            }
        }
    }

    /// Any steps at all, for a long time: the four things every step holds.
    #[test]
    fn a_random_walk_never_breaks_a_deck() {
        let deck = deck();
        let mut rng = rand::rngs::StdRng::seed_from_u64(0x5dec);
        let (mut jumps, mut tops, mut high) = (0u32, 0u32, 0.0f32);
        for round in 0..300 {
            let mut body = stood(&deck, 1.0, 0.5);
            let (mut a, mut pace) = (0.0f32, 0.0f32);
            for tick in 0..400 {
                if tick % 7 == 0 {
                    a = rng.gen_range(0.0..std::f32::consts::TAU);
                    pace = [0.0, 0.05, STEP, STEP * 1.65][rng.gen_range(0..4)];
                }
                let jumped = deck.step(
                    &mut body,
                    (a.cos() * pace, a.sin() * pace),
                    rng.gen_bool(0.1),
                    [DT, 0.0069, 0.0167][round % 3],
                );
                sound(&deck, &body, "in a random walk");
                jumps += u32::from(jumped);
                tops += u32::from(!body.vertical.airborne && body.pos.y > deck.floor + 1.0);
                high = high.max(body.pos.y);
            }
        }
        assert!(jumps > 1000 && tops > 300, "{jumps} jumps, {tops} on top");
        // From the crate's top, a jump and no more.
        assert!(high <= 2.1 + jump_rise() + 1e-3, "{high}");
    }

    /// A bench is stepped onto, a crate is not, and a jump takes a body onto
    /// it; off it again it lands at no cost and is on its feet.
    #[test]
    fn a_bench_is_a_step_and_a_crate_is_a_jump() {
        let deck = deck();
        let mut body = stood(&deck, -0.6, 0.0);
        for _ in 0..4 {
            deck.step(&mut body, (-STEP, 0.0), false, DT);
        }
        assert!((body.pos.y - 1.45).abs() < 1e-4, "{:?}", body.pos);

        let mut body = stood(&deck, 1.4, 0.2);
        for _ in 0..10 {
            deck.step(&mut body, (0.0, -STEP), false, DT);
        }
        assert!(
            (body.pos.y - 1.0).abs() < 1e-4 && body.pos.z >= -1.3 + BODY_RADIUS - 2e-3,
            "a crate is walked into, not onto: {:?}",
            body.pos
        );
        let mut jumped = 0;
        for tick in 0..20 {
            let on = if body.pos.z > -1.85 { -STEP } else { 0.0 };
            jumped += u32::from(deck.step(&mut body, (0.0, on), tick == 0, DT));
        }
        assert_eq!(jumped, 1);
        assert!(
            (body.pos.y - 2.1).abs() < 1e-4 && !body.vertical.airborne,
            "a jump at the crate ends on it: {:?} {:?}",
            body.pos,
            body.vertical
        );
        // Off the far side (its edge is at z = -2.4), a little at a time: up on
        // the edge while any of it is over the crate, then down beside it, and
        // never a step sideways it did not take.
        let mut left_at = None;
        for _ in 0..40 {
            let before = body.pos;
            deck.step(&mut body, (0.0, -0.05), false, DT);
            sound(&deck, &body, "stepping off the crate");
            assert!(
                P2::of(before).dist_to(P2::of(body.pos)) <= 0.05 + 1e-4,
                "shoved from {before:?} to {:?}",
                body.pos
            );
            if body.pos.y < 2.09 && left_at.is_none() {
                left_at = Some(body.pos.z);
            }
        }
        let left_at = left_at.expect("it came down");
        assert!(
            (left_at - (-2.4 - BODY_RADIUS)).abs() <= 0.051,
            "it left the edge at z = {left_at}"
        );
        assert!(
            (body.pos.y - 1.0).abs() < 1e-4 && !body.vertical.airborne,
            "{:?}",
            body.pos
        );
        // And it stands on the edge as long as it likes, a jump away from it.
        let mut body = stood(&deck, 1.4, -2.0);
        for _ in 0..12 {
            deck.step(&mut body, (0.0, -0.05), false, DT);
        }
        let at = body.pos;
        assert!(at.z < -2.5, "past the edge: {at:?}");
        for _ in 0..200 {
            deck.step(&mut body, (0.0, 0.0), false, DT);
            sound(&deck, &body, "on the edge");
        }
        assert!(
            (body.pos.y - 2.1).abs() < 1e-3 && body.pos.z == at.z,
            "{:?} from {at:?}",
            body.pos
        );
        assert!(deck.step(&mut body, (0.0, 0.0), true, DT));
    }

    /// A jump from beside a bench, a toe already over it, goes straight up and
    /// comes down where it was; and one that drifts over it lands on it.
    /// Coming off a top, a deck follows the ground's rule (`fall::max_drop`):
    /// a body on its feet is set down a drop within the snap and what a
    /// floor's steepest slope falls over its step, and falls a longer one. So
    /// a body run off a top 0.8 m high is on the deck the tick it is clear of
    /// it, and one walked off the same top falls beside it; either way it
    /// stands on the top while any of it is over it, and one that stops there
    /// stays there.
    #[test]
    fn a_body_run_off_a_low_top_is_set_down_and_one_walked_off_it_falls() {
        const LOW_CRATE: &str = r#"
floor = 1.0
capacity = 8
outline = [[2.2, 5.5], [-2.2, 5.5], [-2.2, -3.0], [-0.8, -5.5], [0.8, -5.5], [2.2, -3.0]]
gangways = [[1.6, 1.0, 3.9, 1.0], [-1.6, 2.0, -3.9, 2.0]]
boxes = [[0.9, -2.4, 2.0, -1.3, 1.0, 1.8]]
"#;
        let raw: RawDeck = toml::from_str(LOW_CRATE).expect("the table reads");
        let deck = Deck::build(&raw).expect("the deck builds");
        let (top, floor, edge) = (1.8, 1.0, -1.3);
        assert!(top - floor > STEP_UP && top - floor < fall::max_drop(STEP));
        // What both ways off must keep: nothing sideways it did not take, and
        // over the crate, on it.
        let over = |body: &OnDeck| body.pos.z - BODY_RADIUS < edge - 2.0 * FREE_SLACK;
        let held = |body: &OnDeck, what: &str| {
            sound(&deck, body, what);
            assert!(
                !over(body) || (body.pos.y - top).abs() < 2e-3,
                "{what}: not on the crate while over it, at {:?}",
                body.pos
            );
        };

        // At a run: on its feet all the way, and on the deck the tick it is
        // clear.
        let mut body = stood(&deck, 1.4, -1.85);
        assert!((body.pos.y - top).abs() < 1e-4);
        let mut set_down = None;
        for tick in 0..8 {
            let before = body.pos;
            deck.step(&mut body, (0.0, STEP), false, DT);
            held(&body, "run off");
            assert!(
                !body.vertical.airborne,
                "run off: in the air at {:?}",
                body.pos
            );
            assert!((body.pos.z - before.z - STEP).abs() < 1e-4 && body.pos.x == before.x);
            if !over(&body) && set_down.is_none() {
                assert!(
                    (body.pos.y - floor).abs() < 1e-4,
                    "clear of the crate and not on the deck: {:?}",
                    body.pos
                );
                set_down = Some(tick);
            }
        }
        assert!(
            set_down.is_some(),
            "never came off the crate: {:?}",
            body.pos
        );

        // One step off it and no more: its middle past the edge and its side
        // still over the crate, it stands on the edge, at the top, for as
        // long as it stands. (It stood half a metre under the top, in the
        // air beside the crate.)
        let mut body = stood(&deck, 1.4, -1.45);
        deck.step(&mut body, (0.0, STEP), false, DT);
        assert!(body.pos.z > edge && over(&body), "{:?}", body.pos);
        for _ in 0..40 {
            deck.step(&mut body, (0.0, 0.0), false, DT);
            held(&body, "stopped on the edge");
            assert!(!body.vertical.airborne);
        }

        // At a walk (a fifth of a run's step): up on the top while any of it
        // is over the crate, then a fall of more than a tick.
        let slow = STEP / 5.0;
        assert!(top - floor > fall::max_drop(slow));
        let mut body = stood(&deck, 1.4, -1.85);
        let (mut fell, mut landed) = (0, false);
        for _ in 0..60 {
            let before = body.pos;
            deck.step(&mut body, (0.0, slow), false, DT);
            held(&body, "walk off");
            assert!(
                body.pos.y <= before.y + 1e-4,
                "walk off: went up at {:?}",
                body.pos
            );
            if over(&body) {
                assert!(
                    (body.pos.y - top).abs() < 2e-3 && !body.vertical.airborne,
                    "walk off: not up on the top while over it, {:?} {:?}",
                    body.pos,
                    body.vertical
                );
            } else if body.vertical.airborne {
                fell += 1;
            } else if (body.pos.y - floor).abs() < 1e-4 {
                landed = true;
            }
        }
        assert!(
            fell >= 3 && landed,
            "fell for {fell} ticks, landed {landed}"
        );
    }

    /// A jump is a jump, 1.2 m, whatever stands beside it: nothing higher
    /// than that over where the body left its footing is mounted, and a body
    /// comes down from every jump onto something. (The step a body has on
    /// its feet went up with it: at each height of its jump it had half a
    /// metre over its feet, so a jump mounted a top 1.7 m up, or left the
    /// body standing in the air beside one.)
    #[test]
    fn a_jump_reaches_a_jump_and_no_step_more() {
        // Tops a jump reaches (1.1 m), does not quite (1.3 m), and reached
        // only with the step it never had (1.6 m), each with a run-up.
        for (rise, reached) in [(1.1f32, true), (1.3, false), (1.6, false)] {
            let table = format!(
                r#"
floor = 1.0
capacity = 8
outline = [[2.2, 5.5], [-2.2, 5.5], [-2.2, -3.0], [-0.8, -5.5], [0.8, -5.5], [2.2, -3.0]]
gangways = [[1.6, 1.0, 3.9, 1.0], [-1.6, 2.0, -3.9, 2.0]]
boxes = [[0.9, -2.4, 2.0, -1.3, 1.0, {}]]
"#,
                1.0 + rise
            );
            let raw: RawDeck = toml::from_str(&table).expect("the table reads");
            let deck = Deck::build(&raw).expect("the deck builds");
            let mut mounted = false;
            // From every distance short of the box, at a run and at a walk,
            // jumping on the first tick and walking on at it.
            for start in 0..12 {
                for pace in [STEP, STEP / 2.0] {
                    let z = -0.85 + start as f32 * 0.06;
                    let mut body = stood(&deck, 1.4, z);
                    for tick in 0..30 {
                        deck.step(&mut body, (0.0, -pace), tick == 0, DT);
                        let what = format!("{rise} m, from {z}, {pace} a tick, tick {tick}");
                        sound(&deck, &body, &what);
                        assert!(
                            body.pos.y <= 1.0 + jump_rise() + 1e-3,
                            "{what}: {} is more than a jump over the floor",
                            body.pos.y
                        );
                        mounted |=
                            !body.vertical.airborne && (body.pos.y - (1.0 + rise)).abs() < 2e-3;
                    }
                    assert!(!body.vertical.airborne, "{rise} m: never came down");
                }
            }
            assert_eq!(mounted, reached, "a top {rise} m up");
        }
    }

    /// A body's side may be over a top within a step above its feet. When it
    /// comes down past where that is still a step, with nothing under it, it
    /// is put out of the thing's side and stands on the floor: never left on
    /// its feet in the air beside it. (A bench with a crate beside it: off
    /// the end of the bench along the crate's side, on foot and by a jump.)
    #[test]
    fn a_body_come_down_beside_a_step_it_was_part_way_onto_is_put_out_of_it() {
        const BENCH_AND_CRATE: &str = r#"
floor = 1.0
capacity = 8
outline = [[2.2, 5.5], [-2.2, 5.5], [-2.2, -3.0], [-0.8, -5.5], [0.8, -5.5], [2.2, -3.0]]
gangways = [[-1.6, 1.0, -3.9, 1.0]]
boxes = [[0.0, 0.5, 1.0, 2.0, 1.0, 1.45], [1.0, -2.6, 2.0, 2.0, 1.0, 1.9]]
"#;
        let raw: RawDeck = toml::from_str(BENCH_AND_CRATE).expect("the table reads");
        let deck = Deck::build(&raw).expect("the deck builds");
        let (bench, crate_side) = (1.45, 1.0);
        for (pace, jump) in [(STEP, false), (0.05, false), (STEP / 2.0, true)] {
            // On the bench, a quarter of a metre from the crate's side: part
            // of it is over the crate, a step up from here.
            let mut body = stood(&deck, 0.75, 1.2);
            assert!((body.pos.y - bench).abs() < 1e-4);
            let mut came_down = false;
            // (Three metres of it: past the bench's end, still beside the
            // crate.)
            for tick in 0..(3.0 / pace) as usize {
                let before = body.pos;
                deck.step(&mut body, (0.0, -pace), jump && tick == 0, DT);
                let what = format!("{pace} a tick, jump {jump}, tick {tick}");
                sound(&deck, &body, &what);
                // Sideways, no further than it was into the crate.
                assert!(
                    (body.pos.x - before.x).abs() <= BODY_RADIUS + 1e-4
                        && body.pos.x <= before.x + 1e-4,
                    "{what}: from {before:?} to {:?}",
                    body.pos
                );
                if !jump {
                    assert!(!body.vertical.airborne, "{what}: in the air");
                }
                came_down |= !body.vertical.airborne && (body.pos.y - 1.0).abs() < 1e-4;
            }
            assert!(came_down, "{pace} a tick, jump {jump}: never came down");
            assert!(
                (body.pos.y - 1.0).abs() < 1e-4
                    && body.pos.x <= crate_side - BODY_RADIUS + 2e-3
                    && body.pos.x >= crate_side - BODY_RADIUS - 0.01,
                "{pace} a tick, jump {jump}: ended at {:?}",
                body.pos
            );
        }
    }

    #[test]
    fn a_jump_beside_a_step_is_not_shoved_aside() {
        let deck = deck();
        for drift in [0.0, -0.03] {
            // (The bench's edge is at x = -1.2: the body's side is over it.)
            let mut body = stood(&deck, -0.95, 0.0);
            assert_eq!(body.pos.y, 1.0);
            assert!(deck.step(&mut body, (0.0, 0.0), true, DT));
            for _ in 0..16 {
                let before = body.pos;
                deck.step(&mut body, (drift, 0.0), false, DT);
                sound(&deck, &body, "jumping beside the bench");
                assert!(
                    (body.pos.x - (before.x + drift)).abs() < 1e-4 && body.pos.z == 0.0,
                    "shoved from {before:?} to {:?}",
                    body.pos
                );
            }
            let floor = if drift == 0.0 { 1.0 } else { 1.45 };
            assert!(
                !body.vertical.airborne && (body.pos.y - floor).abs() < 1e-4,
                "{body:?}"
            );
        }
    }

    /// What is taller than a drop that hurts nobody is a wall at any height, and
    /// nothing on a deck that can be stood on is taller.
    #[test]
    fn nothing_stood_on_is_higher_than_a_fall_that_costs_nothing() {
        let deck = deck();
        assert_eq!(
            deck.floor_at(P2::new(0.0, 2.3), f32::MAX),
            1.0,
            "a cupboard's top is no floor"
        );
        for p in deck.standing().filter(|p| p.flags & FLAG_STAND != 0) {
            assert!(p.top - deck.floor <= fall::SAFE_DROP);
            assert_eq!(fall::damage(p.top - deck.floor), 0.0);
        }
    }

    /// Under the beam a body walks upright; a jump there stops at it, and the
    /// bench beside it is not stepped onto where the beam hangs over it.
    #[test]
    fn a_head_never_goes_into_a_beam() {
        let deck = deck();
        let mut body = stood(&deck, -1.0, -2.4);
        assert!(deck.step(&mut body, (0.0, 0.0), true, DT));
        let mut high = body.pos.y;
        for _ in 0..20 {
            deck.step(&mut body, (0.0, 0.0), false, DT);
            high = high.max(body.pos.y);
        }
        assert!(
            high + BODY_HEIGHT <= 3.1 + 1e-4 && high > 1.05,
            "the head reached {}",
            high + BODY_HEIGHT
        );
        assert!((body.pos.y - 1.0).abs() < 1e-4, "{:?}", body.pos);
    }

    /// A gap narrower than a body between two crates is no trap: it is walked
    /// over, and jumped down onto, and never fallen into.
    #[test]
    fn a_body_never_falls_into_a_gap_it_does_not_fit() {
        let mut raw = raw();
        raw.boxes = vec![
            [-1.5, -1.0, -0.25, 1.0, 1.0, 2.0],
            [0.25, -1.0, 1.5, 1.0, 1.0, 2.0],
        ];
        raw.posts.clear();
        let deck = Deck::build(&raw).expect("two crates and a gap");
        for jumping in [false, true] {
            let mut body = stood(&deck, -0.6, 0.0);
            for tick in 0..60 {
                // (The jumper comes down over the gap and stops there.)
                let on = if jumping && body.pos.x > -0.02 {
                    0.0
                } else {
                    0.03
                };
                deck.step(&mut body, (on, 0.0), jumping && tick % 20 == 0, DT);
                sound(&deck, &body, "over the gap");
                assert!(body.pos.y > 1.99, "it fell into the gap: {:?}", body.pos);
            }
            assert!(!body.vertical.airborne, "{body:?}");
            assert!(
                (jumping && body.pos.x.abs() < 0.05) || body.pos.x > 0.4,
                "{body:?}"
            );
        }
    }

    /// A step asked for in numbers that are not numbers is no step, and a
    /// jump is taken from a floor alone.
    #[test]
    fn a_step_of_no_numbers_is_no_step() {
        let deck = deck();
        let mut body = stood(&deck, 1.0, 0.5);
        for (dx, dz) in [
            (f32::NAN, 0.0),
            (0.0, f32::INFINITY),
            (f32::NEG_INFINITY, f32::NAN),
        ] {
            deck.step(&mut body, (dx, dz), false, DT);
            deck.step(&mut body, (STEP, 0.0), false, f32::NAN);
            sound(&deck, &body, "with no numbers");
            assert!((body.pos.y - 1.0).abs() < 1e-4);
        }
        assert!(deck.step(&mut body, (0.0, 0.0), true, DT));
        for _ in 0..5 {
            assert!(
                !deck.step(&mut body, (0.0, 0.0), true, DT),
                "a second jump from the air"
            );
        }
    }

    /// A seat is taken from beside it, not from across the deck, through the
    /// cupboard or from the wrong side of a wall; and whoever gets up stands on
    /// what the seat stands on.
    #[test]
    fn a_seat_is_taken_from_beside_it() {
        let deck = deck();
        let at = |x: f32, z: f32| Vec3f { x, y: 1.0, z };
        assert!(deck.seat_in_reach(at(0.0, 3.4), &SEATS[0]));
        assert!(!deck.seat_in_reach(at(1.5, 0.0), &SEATS[0]), "too far");
        // Straight through the cupboard (two metres off, but for it).
        let behind = Seat {
            x: 0.0,
            y: 1.0,
            z: 3.1,
        };
        assert!(!deck.seat_in_reach(at(0.0, 1.5), &behind), "through a wall");
        assert_eq!(deck.out_of_seat(&SEATS[0], 0.0).pos.y, 1.0);
        assert_eq!(deck.out_of_seat(&SEATS[1], 0.0).pos.y, 1.45);
    }

    /// Everywhere the real step takes a body that starts at `start` and walks,
    /// without a jump: places it stands, 0.2 m apart.
    fn walked_from(deck: &Deck, start: OnDeck) -> Vec<Vec3f> {
        let cell = |p: Vec3f| {
            (
                (p.x / 0.2).round() as i32,
                (p.y / 0.1).round() as i32,
                (p.z / 0.2).round() as i32,
            )
        };
        let mut seen = std::collections::HashSet::from([cell(start.pos)]);
        let mut out = vec![start.pos];
        let mut next = 0;
        while next < out.len() {
            let at = out[next];
            next += 1;
            for k in 0..12 {
                let a = k as f32 * std::f32::consts::TAU / 12.0;
                let mut body = OnDeck {
                    pos: at,
                    yaw: 0.0,
                    vertical: Vertical::default(),
                };
                deck.step(&mut body, (a.cos() * 0.21, a.sin() * 0.21), false, DT);
                for _ in 0..40 {
                    if !body.vertical.airborne {
                        break;
                    }
                    deck.step(&mut body, (0.0, 0.0), false, DT);
                }
                assert!(!body.vertical.airborne, "never landed from {at:?}");
                if seen.insert(cell(body.pos)) {
                    out.push(body.pos);
                }
            }
        }
        out
    }

    /// The decks people walk on: from every gangway the real step reaches every
    /// other one and comes beside every seat, from every seat it gets back to a
    /// gangway, and a jump from somewhere it walked to takes it onto every top
    /// (a crate nobody can get onto would be a wall drawn as a crate).
    #[test]
    fn a_shipped_deck_is_walked_from_end_to_end() {
        let decked: Vec<_> = crate::world::vehicles::kinds()
            .iter()
            .filter_map(|k| k.deck.as_ref().map(|d| (k, d)))
            .collect();
        assert!(!decked.is_empty(), "no kind has a deck");
        for (kind, deck) in decked {
            let id = &kind.id;
            let near = |walked: &[Vec3f], p: P2| {
                walked
                    .iter()
                    .any(|w| P2::of(*w).dist_to(p) <= 0.3 && (w.y - deck.floor).abs() < 1e-3)
            };
            for (n, from) in deck.gangways.iter().enumerate() {
                let walked = walked_from(deck, deck.at_gangway(from, 0.0));
                for (m, to) in deck.gangways.iter().enumerate() {
                    assert!(
                        near(&walked, to.deck),
                        "{id}: no way from gangway {n} to {m}"
                    );
                }
                for (s, seat) in kind.seats.iter().enumerate() {
                    assert!(
                        walked.iter().any(|w| deck.seat_in_reach(*w, seat)),
                        "{id}: seat {s} is in reach of nowhere gangway {n} leads"
                    );
                }
                // Onto everything that can be stood on, a jump at most from
                // somewhere the last one led.
                let mut stood = walked;
                let mut left: Vec<Prism> = deck
                    .standing()
                    .filter(|p| p.flags & FLAG_STAND != 0)
                    .collect();
                let middle = |p: &Prism| {
                    let n = p.corners.len() as f32;
                    P2::new(
                        p.corners.iter().map(|c| c.x).sum::<f32>() / n,
                        p.corners.iter().map(|c| c.z).sum::<f32>() / n,
                    )
                };
                loop {
                    let before = left.len();
                    left.retain(|p| {
                        // (Over it: the raised deck at the stern is as high
                        // as a crate at the bow.)
                        let on_it = |w: &Vec3f| {
                            (w.y - p.top).abs() < 1e-3 && depth_in(&p.corners, P2::of(*w)) >= 0.0
                        };
                        if stood.iter().any(on_it) {
                            return false;
                        }
                        let to = middle(p);
                        let mut got = None;
                        for w in stood.iter().filter(|w| P2::of(**w).dist_to(to) <= 1.8) {
                            let mut body = OnDeck {
                                pos: *w,
                                yaw: 0.0,
                                vertical: Vertical::default(),
                            };
                            for tick in 0..24 {
                                let here = P2::of(body.pos);
                                let far = here.dist_to(to).max(1e-4);
                                let pace = STEP.min(far) / far;
                                let way = ((to.x - here.x) * pace, (to.z - here.z) * pace);
                                deck.step(&mut body, way, tick == 0, DT);
                                sound(deck, &body, "climbing");
                            }
                            if (body.pos.y - p.top).abs() < 1e-3 {
                                got = Some(body.pos);
                                break;
                            }
                        }
                        stood.extend(got);
                        got.is_none()
                    });
                    if left.len() == before {
                        break;
                    }
                }
                // (What stands under a low roof is no place to stand.)
                left.retain(|p| deck.room_at(middle(p), p.top));
                assert!(left.is_empty(), "{id}: nobody gets onto {left:?}");
            }
            for (s, seat) in kind.seats.iter().enumerate() {
                let walked = walked_from(deck, deck.out_of_seat(seat, 0.0));
                assert!(
                    deck.gangways.iter().any(|g| near(&walked, g.deck)),
                    "{id}: no way ashore from seat {s}"
                );
            }
        }
    }

    /// How far a held answer may be from the one asked for again, m (and m/s).
    const FIXTURE_NEAR: f32 = 5e-4;
    /// How many cases of each sort the answers file holds, by name: a body
    /// that went where it asked, was held or turned aside, stepped up, came
    /// down or stayed up at an edge, jumped, was going up, was coming down,
    /// landed, was stopped by an underside, was turned aside in the air,
    /// began inside something, and was put out of the side of something it
    /// came down beside.
    const FIXTURE_SORTS: [(&str, usize); 12] = [
        ("free", 30),
        ("held", 120),
        ("up", 60),
        ("edge", 60),
        ("jump", 50),
        ("rising", 50),
        ("falling", 60),
        ("landing", 60),
        ("under", 40),
        ("turned", 60),
        ("inside", 40),
        ("aside", 40),
    ];
    const FIXTURE_HEADER: &str = "\
# Written by `cargo test` (world/decks.rs, step_fixtures); do not edit.
# Regenerate with PD_WRITE_FIXTURES=1 after a deliberate change to the step.
# What a body's step on a deck answers, for the client's
# tools/check_deck_step.gd to replay through its copy (scripts/deck_walk.gd).
# deck name floor  (what follows, to the next deck, is of it)
# outline x z ...  (its corners)
# box x0 z0 x1 z1 base top
# post x z radius base top
# step deck sort x y z airborne vy from_y dx dz jump dt -> x y z airborne vy from_y jumped
";

    /// The decks the answers are made on, with their tables as written: the
    /// test's own, and every shipped one.
    fn fixture_decks() -> Vec<(String, RawDeck, Deck)> {
        #[derive(Deserialize)]
        struct Row {
            id: String,
            deck: Option<RawDeck>,
        }
        #[derive(Deserialize)]
        struct Rows {
            vehicle: Vec<Row>,
        }
        let shipped: Rows =
            toml::from_str(include_str!("../../data/vehicles.toml")).expect("the table reads");
        std::iter::once(("test".to_string(), raw()))
            .chain(
                shipped
                    .vehicle
                    .into_iter()
                    .filter_map(|r| r.deck.map(|d| (r.id, d))),
            )
            .map(|(id, raw)| {
                let deck = Deck::build(&raw).expect("a deck that loads builds");
                (id, raw, deck)
            })
            .collect()
    }

    fn describe(decks: &[(String, RawDeck, Deck)]) -> String {
        use std::fmt::Write;
        let mut out = String::from(FIXTURE_HEADER);
        for (id, raw, _) in decks {
            writeln!(out, "deck {id} {:?}", raw.floor).unwrap();
            out.push_str("outline");
            for [x, z] in &raw.outline {
                write!(out, " {x:?} {z:?}").unwrap();
            }
            out.push('\n');
            for b in &raw.boxes {
                out.push_str("box");
                b.iter().for_each(|v| write!(out, " {v:?}").unwrap());
                out.push('\n');
            }
            for p in &raw.posts {
                out.push_str("post");
                p.iter().for_each(|v| write!(out, " {v:?}").unwrap());
                out.push('\n');
            }
        }
        out
    }

    /// How many cases of a sort one deck gives the file. (Nothing on the test
    /// deck is a step over something that is itself stood on, so nobody there
    /// is put out of the side of anything.)
    fn fixture_quota(sort: &str, deck: &str, n: usize) -> usize {
        if sort == "aside" && deck == "test" {
            0
        } else {
            n / 2
        }
    }

    fn same_body(a: &OnDeck, b: &OnDeck) -> bool {
        let (v, w) = (a.vertical, b.vertical);
        a.pos.distance_to(b.pos) <= FIXTURE_NEAR
            && v.airborne == w.airborne
            && (!v.airborne
                || ((v.vy - w.vy).abs() <= FIXTURE_NEAR
                    && (v.from_y - w.from_y).abs() <= FIXTURE_NEAR))
    }

    /// The step's answers on random walks over the fixture decks, as the text
    /// the client's `tools/check_deck_step.gd` replays through
    /// `scripts/deck_walk.gd`: so many of each sort of case, and only those
    /// whose answer does not hang on the last bit (each is asked again from a
    /// start and a step nudged a little each way, and dropped unless every
    /// answer agrees).
    fn step_fixtures(decks: &[(String, RawDeck, Deck)]) -> String {
        use std::fmt::Write;
        const NUDGE: f32 = 3e-5;
        let mut out = describe(decks);
        let mut rng = rand::rngs::StdRng::seed_from_u64(0xDECC);
        let mut left: std::collections::BTreeMap<(&str, usize), usize> = FIXTURE_SORTS
            .iter()
            .flat_map(|&(sort, n)| {
                (0..decks.len()).map(move |d| ((sort, d), fixture_quota(sort, &decks[d].0, n)))
            })
            .collect();
        let mut walks = 0;
        while left.values().any(|n| *n > 0) {
            walks += 1;
            assert!(walks < 60_000, "the deck fixtures do not fill: {left:?}");
            let n = walks % decks.len();
            let (id, _, deck) = &decks[n];
            let far = deck.outline.iter().fold(0.0f32, |f, p| f.max(p.z.abs()));
            // Anywhere on the deck, now and then inside something by less than
            // a body's radius (where a client's body is put when the server's
            // word moves it).
            let p = P2::new(rng.gen_range(-3.0..3.0), rng.gen_range(-far..far));
            let y = deck.floor_at(p, f32::MAX);
            let inside = !deck.room_at(p, y);
            if inside && !(deck.holds(p) && rng.gen_bool(0.2)) {
                continue;
            }
            let mut body = OnDeck {
                pos: Vec3f { x: p.x, y, z: p.z },
                yaw: 0.0,
                vertical: Vertical::default(),
            };
            let (mut a, mut pace) = (0.0f32, 0.0f32);
            for tick in 0..60 {
                if tick % 9 == 0 {
                    a = rng.gen_range(0.0..std::f32::consts::TAU);
                    pace = [0.0, 2.5, 5.0, 5.0, 8.25][rng.gen_range(0..5)];
                }
                let dt = [DT, DT, 1.0 / 60.0, 1.0 / 144.0][rng.gen_range(0..4)];
                let (dx, dz) = (a.cos() * pace * dt, a.sin() * pace * dt);
                let jump = rng.gen_bool(0.12);
                let from = body;
                let aside = {
                    let start = if jump && !from.vertical.airborne {
                        fall::jump(from.pos.y)
                    } else {
                        from.vertical
                    };
                    let here = P2::of(from.pos);
                    let want = P2::new(from.pos.x + dx, from.pos.z + dz);
                    let to = deck.walk(here, want, Deck::span(&start, from.pos.y));
                    deck.come_to(&start, from.pos, to, dt).is_err()
                };
                let jumped = deck.step(&mut body, (dx, dz), jump, dt);
                let turned =
                    P2::of(body.pos).dist_to(P2::new(from.pos.x + dx, from.pos.z + dz)) > 2e-3;
                let rise = body.pos.y - from.pos.y;
                // (How high the jump's own arc goes in this step.)
                let arc = from.vertical.vy * dt - 0.5 * fall::GRAVITY * dt * dt;
                let sort = if tick == 0 && inside {
                    "inside"
                } else if aside {
                    "aside"
                } else if jumped {
                    "jump"
                } else if !from.vertical.airborne {
                    if rise > 1e-3 {
                        "up"
                    } else if rise < -1e-3 || body.vertical.airborne || {
                        // (Held up over an edge: no floor of its own under it.)
                        deck.floor_at(P2::of(body.pos), body.pos.y + 1e-3) < body.pos.y - 1e-3
                    } {
                        "edge"
                    } else if turned {
                        "held"
                    } else {
                        "free"
                    }
                } else if !body.vertical.airborne {
                    "landing"
                } else if arc > 1e-3 && rise < arc - 1e-3 {
                    "under"
                } else if turned {
                    "turned"
                } else if rise > 0.0 {
                    "rising"
                } else {
                    "falling"
                };
                let wanted = left.get_mut(&(sort, n)).expect("every sort is counted");
                if *wanted == 0 {
                    continue;
                }
                let steady = (0..10).all(|k| {
                    // (One of the start's three numbers or the step's two, up
                    // or down.)
                    let by = |n: usize| match k {
                        _ if k / 2 != n => 0.0,
                        _ if k % 2 == 0 => NUDGE,
                        _ => -NUDGE,
                    };
                    let mut other = from;
                    other.pos.x += by(0);
                    other.pos.y += by(1);
                    other.pos.z += by(2);
                    let j = deck.step(&mut other, (dx + by(3), dz + by(4)), jump, dt);
                    j == jumped && same_body(&other, &body)
                });
                if !steady {
                    continue;
                }
                *wanted -= 1;
                let said = |b: &OnDeck| {
                    let v = b.vertical;
                    format!(
                        "{:?} {:?} {:?} {} {:?} {:?}",
                        b.pos.x,
                        b.pos.y,
                        b.pos.z,
                        u8::from(v.airborne),
                        v.vy,
                        v.from_y
                    )
                };
                writeln!(
                    out,
                    "step {id} {sort} {} {dx:?} {dz:?} {} {dt:?} -> {} {}",
                    said(&from),
                    u8::from(jump),
                    said(&body),
                    u8::from(jumped)
                )
                .unwrap();
            }
        }
        out
    }

    /// `data/deck_step_fixtures.txt` holds what the step answers. The client's
    /// check replays the file through its own copy (`scripts/deck_walk.gd`), so
    /// a change to the rule on one side alone fails here or there. After a
    /// deliberate change, run once with PD_WRITE_FIXTURES=1 and commit the file.
    #[test]
    fn the_deck_fixtures_are_current() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/data/deck_step_fixtures.txt");
        let decks = fixture_decks();
        if std::env::var("PD_WRITE_FIXTURES").as_deref() == Ok("1") {
            std::fs::write(path, step_fixtures(&decks)).unwrap();
        }
        let held = std::fs::read_to_string(path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        const STALE: &str = "data/deck_step_fixtures.txt is not what the step answers now; if \
             a deck or the step was changed on purpose, rerun with PD_WRITE_FIXTURES=1, commit \
             the file, and make the same change in the client's scripts/deck_walk.gd";
        let tables: String = held
            .lines()
            .filter(|l| !l.starts_with("step "))
            .map(|l| format!("{l}\n"))
            .collect();
        assert!(
            tables == describe(&decks),
            "the decks in the file are not the decks. {STALE}"
        );
        let mut counts: std::collections::BTreeMap<&str, usize> = Default::default();
        for line in held.lines().filter(|l| l.starts_with("step ")) {
            let f: Vec<&str> = line.split_whitespace().collect();
            assert!(f.len() == 21 && f[13] == "->", "a line reads wrong: {line}");
            let num = |i: usize| -> f32 {
                f[i].parse()
                    .unwrap_or_else(|_| panic!("the fixtures hold {:?} for a number", f[i]))
            };
            let body = |i: usize| OnDeck {
                pos: Vec3f {
                    x: num(i),
                    y: num(i + 1),
                    z: num(i + 2),
                },
                yaw: 0.0,
                vertical: Vertical {
                    airborne: f[i + 3] == "1",
                    vy: num(i + 4),
                    from_y: num(i + 5),
                    harmless: false,
                },
            };
            let (_, _, deck) = decks
                .iter()
                .find(|(id, ..)| id == f[1])
                .unwrap_or_else(|| panic!("no deck {}", f[1]));
            let (mut got, want) = (body(3), body(14));
            let jumped = deck.step(&mut got, (num(9), num(10)), f[11] == "1", num(12));
            assert!(
                same_body(&got, &want) && jumped == (f[20] == "1"),
                "{line}\n  the step answers {got:?}. {STALE}"
            );
            *counts.entry(f[2]).or_default() += 1;
        }
        for (sort, n) in FIXTURE_SORTS {
            let held = counts.get(sort).copied().unwrap_or(0);
            let wanted: usize = decks
                .iter()
                .map(|(id, ..)| fixture_quota(sort, id, n))
                .sum();
            assert!(held >= wanted, "{held} cases of {sort}. {STALE}");
        }
    }

    /// Every load rule refuses a deck planted to break it.
    #[test]
    fn a_bad_deck_does_not_load() {
        let check = |change: &dyn Fn(&mut RawDeck), top: f32, seats: &[Seat]| {
            let mut raw = raw();
            change(&mut raw);
            Deck::build(&raw).and_then(|d| d.check(&HULL, seats, top, 0.0))
        };
        assert_eq!(check(&|_| {}, 7.0, &SEATS), Ok(()));
        let bad = |change: &dyn Fn(&mut RawDeck), why: &str| {
            assert!(check(change, 7.0, &SEATS).is_err(), "loaded: {why}");
        };
        bad(&|r| r.floor = f32::NAN, "a floor that is no number");
        bad(&|r| r.floor = -1.0, "a floor under the hull's base");
        bad(&|r| r.capacity = 1, "fewer aboard than there are seats");
        bad(&|r| r.capacity = 13, "more aboard than any vehicle carries");
        bad(&|r| r.outline.reverse(), "an outline run clockwise");
        bad(&|r| r.outline.truncate(2), "an outline with no area");
        bad(&|r| r.outline[1] = [0.0, 3.0], "an outline with a notch");
        bad(&|r| r.outline[1] = r.outline[0], "two corners in one place");
        bad(&|r| r.outline[0] = [2.9, 6.9], "a corner outside the hull");
        bad(&|r| r.gangways.clear(), "no way aboard");
        bad(
            &|r| r.gangways[0] = [1.4, -1.8, 3.9, 1.0],
            "a gangway onto a crate",
        );
        bad(
            &|r| r.gangways[0] = [2.1, 1.0, 3.9, 1.0],
            "a gangway into the rail",
        );
        bad(
            &|r| r.gangways[0] = [1.6, 1.0, 2.0, 1.0],
            "a gangway that ends inside the hull",
        );
        bad(
            &|r| r.gangways[0] = [1.6, 1.0, 9.0, 1.0],
            "a gangway that ends across the field",
        );
        bad(
            &|r| r.boxes.push([0.0, 4.2, 0.4, 4.8, 1.0, 2.0]),
            "a crate where the helm stands",
        );
        bad(
            &|r| r.boxes.push([2.5, 0.0, 4.0, 1.0, 1.0, 2.0]),
            "a crate that sticks out of the hull",
        );
        bad(&|r| r.boxes[2][5] = 9.0, "a cupboard over the kind's top");
        bad(&|r| r.boxes[2][5] = 0.5, "a cupboard upside down");
        bad(&|r| r.posts[0][2] = 0.0, "a post with no width");
        bad(&|r| r.boxes[0][5] = 1.5, "a bench exactly a step up");
        bad(&|r| r.boxes[1][5] = 2.225, "a crate exactly a jump up");
        bad(
            &|r| r.boxes.push([-2.2, 0.8, -1.2, 1.4, 1.0, 1.95]),
            "a box a step over the bench beside it",
        );
        // (The same box across the deck from the bench is a jump off the
        // floor and nothing to the bench.)
        assert_eq!(
            check(
                &|r| r.boxes.push([0.9, 3.0, 2.0, 3.6, 1.0, 1.95]),
                7.0,
                &SEATS
            ),
            Ok(())
        );
        bad(
            &|r| r.boxes = vec![[0.0, 0.0, 0.1, 0.1, 1.0, 1.2]; 80],
            "more on the deck than fits a table",
        );
        // A head over the kind's top: 2.1 m (the crate) and a jump and a body.
        assert!(check(&|_| {}, 5.2, &SEATS).is_err());
        assert_eq!(check(&|_| {}, 6.0, &SEATS), Ok(()));
        // A deck under the water a boat's seats are kept out of.
        assert!(Deck::build(&raw())
            .and_then(|d| d.check(&HULL, &SEATS, 7.0, 1.5))
            .is_err());
    }
}
