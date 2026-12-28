//! Still water (the client repo's `docs/design/water_and_swimming.md`,
//! slice 1): where it is, and how deep a body rides in it.
//!
//! Water is data both sides hold: `data/waters.toml` here, compiled in like
//! the ground, and `ZoneLayout.WATERS` on the client. A point is in the water
//! where the ground is below a water's level within its reach; the depth is
//! the level less the ground. Shallower than `FLOAT_DRAFT` a body wades: it
//! walks the bed and nothing changes. Deeper, a body floats with its feet
//! `FLOAT_DRAFT` under the surface and the server carries it in three
//! dimensions between the bed and that height (`tick/movement.rs`), as it
//! carries a flier; land creatures do not enter (`entity.rs`), and nothing
//! roams there (`roam_map.rs`).
//!
//! A river (`docs/design/rivers_and_currents.md`) is water along a line whose
//! surface falls from its source to the still water it ends in, and whose
//! current carries a swimmer along it.
//!
//! A sea (`docs/design/coast_and_ocean.md`) is still water over an outline
//! (a polygon) instead of a circle, open past the plate's edge; within its
//! open-sea outline a swimmer is fatigued (`tick/breath.rs`).

use serde::Deserialize;
use std::sync::{Arc, OnceLock};

const WATERS_TOML: &str = include_str!("../../data/waters.toml");

/// How far under the surface a floating body's feet ride, metres: its head
/// is out. Water shallower than this is waded. One body size for everyone, as
/// the obstacle rule has one radius. Lockstep with `player.gd`'s
/// `FLOAT_DRAFT`.
pub const FLOAT_DRAFT: f32 = 1.3;
/// Water at least this deep catches a fall: the body ends afloat and pays
/// nothing. Shallower water does not, and the fall goes on to the bed.
pub const CUSHION_DEPTH: f32 = 2.0;
/// A swimmer's speed as a share of its run speed (so a snare or a heavy pack
/// slows it too), with no Swimming skill: Monsters and Memories' minimum
/// ("Raise minimum swimming speed to 40% of run speed", patch notes 4; the
/// user, 2026-12-17; it was 0.35). The skill raises it to
/// `SWIM_SPEED_SHARE_MASTER`. Lockstep with `utility_skill_definitions.gd`.
pub const SWIM_SPEED_SHARE: f32 = 0.40;
/// A water is looked for this many radii from its centre (its outline
/// wobbles, and the terrain author blends the shore back into the ground
/// past the radius). Lockstep with `ZoneLayout.WATER_REACH`.
pub const WATER_REACH: f32 = 1.9;

// --- Air and the Swimming skill (slice 2 of the design) ---------------------

/// A swimmer's share of its run speed at full Swimming skill;
/// `SWIM_SPEED_SHARE` is the share with none, and it rises in a straight
/// line between. The client's `SWIM_SPEED_SHARE_MASTER`.
pub const SWIM_SPEED_SHARE_MASTER: f32 = 0.70;
/// The Swimming skill's ceiling (Project 1999's cap is `5 x level + 5`, at
/// most this; `skills::utility_cap`).
pub const SWIM_SKILL_MAX: i32 = 200;
/// A body whose feet ride more than this far under the floating height has
/// its head under, and uses air. Metres.
pub const HEAD_UNDER: f32 = 0.3;
/// The seconds of air a body has with no Swimming skill, and at full skill.
pub const AIR_SECS_UNSKILLED: f32 = 30.0;
pub const AIR_SECS_MASTER: f32 = 90.0;
/// With its head out, a body's air comes back this many times as fast as it
/// goes.
pub const AIR_REFILL_RATE: f32 = 10.0;
/// Out of air, a body is hurt every this many seconds: `DROWN_FIRST_DAMAGE`
/// the first time and double each time after, until it breathes or dies.
/// An amount, like a fall's (the user's rule of 2026-12-01): hit points buy
/// time and nothing kills by rule.
pub const DROWN_INTERVAL_SECS: f32 = 2.0;
pub const DROWN_FIRST_DAMAGE: f32 = 10.0;
/// One Swimming skill roll per this many seconds of swimming that moved the
/// body (the meditate skill's cadence).
pub const SWIM_TRAIN_SECS: f32 = 6.0;

/// How far along the Swimming skill is, 0 to 1.
fn skill_share(skill: i32) -> f32 {
    skill.clamp(0, SWIM_SKILL_MAX) as f32 / SWIM_SKILL_MAX as f32
}

/// A swimmer's share of its run speed at a Swimming skill.
pub fn swim_speed_share(skill: i32) -> f32 {
    SWIM_SPEED_SHARE + (SWIM_SPEED_SHARE_MASTER - SWIM_SPEED_SHARE) * skill_share(skill)
}

/// The seconds of air a body holds at a Swimming skill.
pub fn air_capacity(skill: i32) -> f32 {
    AIR_SECS_UNSKILLED + (AIR_SECS_MASTER - AIR_SECS_UNSKILLED) * skill_share(skill)
}

/// What the drowning costs the `step`th time (from 0) since the body last
/// breathed. The doubling stops growing past a number no hit points reach.
pub fn drown_damage(step: u32) -> f32 {
    DROWN_FIRST_DAMAGE * 2f32.powi(step.min(24) as i32)
}

// --- Rivers (the client repo's docs/design/rivers_and_currents.md) --------

/// A river's water is looked for this many half widths from its line: past
/// its banks by more than a grid cell's diagonal (the narrowest river is 20 m
/// wide, the ground a 10 m grid), so the edge of its reach lies in triangles
/// of bank alone and the water never runs out past it. Lockstep with
/// `ZoneLayout.RIVER_REACH`.
pub const RIVER_REACH: f32 = 2.25;
/// How wide a river may be, metres: the ground is a 10 m grid, so a channel
/// narrower than two cells cannot be dug.
pub const RIVER_MIN_WIDTH: f32 = 20.0;
pub const RIVER_MAX_WIDTH: f32 = 40.0;
/// The steepest a river's surface may fall, metres down for each metre along:
/// a chute or a fall that a swimmer rides down no faster than a walker comes
/// down the bank beside it (45 degrees), into water deep enough to catch a
/// fall (the terrain author's report holds the depth).
pub const RIVER_MAX_GRADE: f32 = 1.0;
/// The fastest a current may run anywhere, metres a second. Held to the two
/// rules of the design by `the_current_obeys_both_rules`: a fresh swimmer
/// always makes headway against it (it is under the swim speed with no
/// skill, 1.75 m/s), and a river is never a faster road than running (the
/// best swim with it is no more than the run speed).
pub const MAX_CURRENT: f32 = 1.3;
/// A river's mouth and the still water it ends in share a level, to this.
const MOUTH_LEVEL_SLACK: f32 = 0.01;

/// One point of a river's line, from its source down: where (world x and z),
/// the level of the surface there, and the current mid-stream (m/s).
#[derive(Debug, Clone, Deserialize)]
pub struct RiverPoint {
    pub at: [f32; 2],
    pub level: f32,
    pub speed: f32,
}

/// A river: water along a line whose surface falls from its source to its
/// mouth, carrying a swimmer along it.
#[derive(Debug, Clone, Deserialize)]
pub struct River {
    pub name: String,
    pub width: f32,
    pub points: Vec<RiverPoint>,
}

/// Where a point lies against a river: the level and the current mid-stream
/// at the nearest point of its line, the way the line runs there (a unit
/// vector, source to mouth), how steeply the surface falls there (metres
/// down for each metre along; where the nearest point is a point of the
/// line, the wedge outside a bend, as steeply as the steeper of the
/// stretches that meet there, so a bend in a rapid is part of the rapid),
/// and how far the point is from the line.
#[derive(Debug, Clone, Copy, PartialEq)]
struct RiverAt {
    level: f32,
    speed: f32,
    along: (f32, f32),
    grade: f32,
    off: f32,
    half: f32,
}

impl River {
    /// The nearest point of the line to (x, z), within its reach.
    fn at(&self, x: f32, z: f32) -> Option<RiverAt> {
        let half = self.width * 0.5;
        let mut best: Option<(usize, f32, RiverAt)> = None;
        for (i, pair) in self.points.windows(2).enumerate() {
            let (a, b) = (&pair[0], &pair[1]);
            let (abx, abz) = (b.at[0] - a.at[0], b.at[1] - a.at[1]);
            let len_sq = abx * abx + abz * abz;
            let t = (((x - a.at[0]) * abx + (z - a.at[1]) * abz) / len_sq).clamp(0.0, 1.0);
            let (px, pz) = (a.at[0] + abx * t, a.at[1] + abz * t);
            let off = ((x - px).powi(2) + (z - pz).powi(2)).sqrt();
            // Keep-only-when-nearer: NaN compares false and is no river.
            if off <= half * RIVER_REACH && best.is_none_or(|(_, _, b)| off < b.off) {
                let len = len_sq.sqrt();
                best = Some((
                    i,
                    t,
                    RiverAt {
                        level: a.level + (b.level - a.level) * t,
                        speed: a.speed + (b.speed - a.speed) * t,
                        along: (abx / len, abz / len),
                        grade: self.grade_of(i),
                        off,
                        half,
                    },
                ));
            }
        }
        best.map(|(i, t, mut at)| {
            // At a point of the line the stretch on its other side meets it
            // too (none past the source or the mouth).
            let other = if t <= 0.0 {
                i.checked_sub(1)
            } else if t >= 1.0 && i + 2 < self.points.len() {
                Some(i + 1)
            } else {
                None
            };
            if let Some(j) = other {
                at.grade = at.grade.max(self.grade_of(j));
            }
            at
        })
    }

    /// How steeply stretch `i` (point `i` to point `i + 1`) falls, metres
    /// down for each metre along.
    fn grade_of(&self, i: usize) -> f32 {
        let (a, b) = (&self.points[i], &self.points[i + 1]);
        let (abx, abz) = (b.at[0] - a.at[0], b.at[1] - a.at[1]);
        (a.level - b.level) / (abx * abx + abz * abz).sqrt()
    }

    /// The design's rules for one river, against the still waters it may end
    /// in.
    fn check(&self, lakes: &[Water], seas: &[Sea]) -> Result<(), String> {
        let name = &self.name;
        if self.points.len() < 2 {
            return Err(format!("river '{name}' needs two points at least"));
        }
        if !(self.width >= RIVER_MIN_WIDTH && self.width <= RIVER_MAX_WIDTH) {
            return Err(format!(
                "river '{name}' is {} m wide; a river is {RIVER_MIN_WIDTH} to {RIVER_MAX_WIDTH} m",
                self.width
            ));
        }
        for p in &self.points {
            let placed = p.at[0].is_finite() && p.at[1].is_finite() && p.level.is_finite();
            if !placed {
                return Err(format!("river '{name}' has a point that is no number"));
            }
            if !(p.speed >= 0.0 && p.speed <= MAX_CURRENT) {
                return Err(format!(
                    "river '{name}' runs at {} m/s somewhere; no current is over {MAX_CURRENT}",
                    p.speed
                ));
            }
        }
        for pair in self.points.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            let len = ((b.at[0] - a.at[0]).powi(2) + (b.at[1] - a.at[1]).powi(2)).sqrt();
            if !(len > 0.5) {
                return Err(format!("river '{name}' has two points at one place"));
            }
            if b.level > a.level {
                return Err(format!(
                    "river '{name}' runs uphill at ({}, {})",
                    b.at[0], b.at[1]
                ));
            }
            if (a.level - b.level) / len > RIVER_MAX_GRADE {
                return Err(format!(
                    "river '{name}' falls more steeply than {RIVER_MAX_GRADE} at ({}, {})",
                    b.at[0], b.at[1]
                ));
            }
        }
        // It ends in still water, at that water's level: nothing is carried
        // against a wall or off the map, and the hand-over has no step.
        let mouth = &self.points[self.points.len() - 1];
        let ends_in_a_lake = lakes.iter().any(|w| {
            let d =
                ((mouth.at[0] - w.center[0]).powi(2) + (mouth.at[1] - w.center[1]).powi(2)).sqrt();
            d <= w.radius && (mouth.level - w.level).abs() <= MOUTH_LEVEL_SLACK
        });
        let ends_in_a_sea = seas.iter().any(|s| {
            s.contains(mouth.at[0], mouth.at[1])
                && (mouth.level - s.level).abs() <= MOUTH_LEVEL_SLACK
        });
        if !(ends_in_a_lake || ends_in_a_sea) {
            return Err(format!(
                "river '{name}' does not end in still water at that water's level"
            ));
        }
        Ok(())
    }
}

/// One still water: a level surface over whatever ground lies below it near
/// its centre.
#[derive(Debug, Clone, Deserialize)]
pub struct Water {
    pub name: String,
    /// World x and z.
    pub center: [f32; 2],
    /// The height of the surface.
    pub level: f32,
    /// The shore's radius before the outline's wobble.
    pub radius: f32,
}

/// One sea: a level surface over whatever ground lies below it inside its
/// outline, a polygon (world x and z) that closes past the plate's edge, so
/// the sea is open there and nowhere else (the terrain author's report and
/// `the_compiled_sea_is_closed_on_the_plate_and_open_past_it` hold that).
/// Its `open_sea` outline marks the far water, deeper than a corpse is kept
/// reachable, where the sea meets the plate's edge (the plate's hold stops a
/// swimmer there). Nothing tires a swimmer in it (2026-12-17).
#[derive(Debug, Clone, Deserialize)]
pub struct Sea {
    pub name: String,
    /// The height of the surface.
    pub level: f32,
    /// The sea's outline, world x and z.
    pub outline: Vec<[f32; 2]>,
    /// The open sea's outline, world x and z; empty for none.
    #[serde(default)]
    pub open_sea: Vec<[f32; 2]>,
}

impl Sea {
    /// Whether (x, z) lies inside the sea's outline (wet or not).
    pub fn contains(&self, x: f32, z: f32) -> bool {
        inside_polygon(&self.outline, x, z)
    }

    /// Whether (x, z) lies inside the open sea's outline (wet or not).
    pub fn in_open(&self, x: f32, z: f32) -> bool {
        inside_polygon(&self.open_sea, x, z)
    }

    fn check(&self) -> Result<(), String> {
        let finite = |poly: &[[f32; 2]]| poly.iter().all(|p| p[0].is_finite() && p[1].is_finite());
        if !self.level.is_finite() || !finite(&self.outline) || !finite(&self.open_sea) {
            return Err(format!(
                "sea '{}' has a number that is no number",
                self.name
            ));
        }
        if self.outline.len() < 3 || (!self.open_sea.is_empty() && self.open_sea.len() < 3) {
            return Err(format!(
                "sea '{}' has an outline of fewer than three points",
                self.name
            ));
        }
        Ok(())
    }
}

/// Whether (x, z) lies inside a polygon (even-odd: a ray to +x crosses its
/// edges an odd number of times). A point that is not a number is outside:
/// every comparison with NaN is false, so no edge is ever crossed.
fn inside_polygon(poly: &[[f32; 2]], x: f32, z: f32) -> bool {
    let mut inside = false;
    let n = poly.len();
    for i in 0..n {
        let (a, b) = (poly[i], poly[(i + 1) % n]);
        if (a[1] > z) != (b[1] > z) {
            let cross = a[0] + (z - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
            if x < cross {
                inside = !inside;
            }
        }
    }
    inside
}

/// How far (x, z) is from the line between two points.
fn off_line(a: [f32; 2], b: [f32; 2], x: f32, z: f32) -> f32 {
    let (abx, abz) = (b[0] - a[0], b[1] - a[1]);
    let len_sq = abx * abx + abz * abz;
    let t = if len_sq > 0.0 {
        (((x - a[0]) * abx + (z - a[1]) * abz) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (dx, dz) = (x - (a[0] + abx * t), z - (a[1] + abz * t));
    (dx * dx + dz * dz).sqrt()
}

#[derive(Deserialize)]
struct Parsed {
    #[serde(default)]
    water: Vec<Water>,
    #[serde(default)]
    river: Vec<River>,
    #[serde(default)]
    sea: Vec<Sea>,
}

/// The waters of a ground. A ground built on its own has none.
#[derive(Debug, Clone, Default)]
pub struct Waters {
    list: Vec<Water>,
    rivers: Vec<River>,
    seas: Vec<Sea>,
}

impl Waters {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Waters from a list; a number that is not finite or a radius that is
    /// not positive is refused.
    pub fn new(list: Vec<Water>) -> Result<Self, String> {
        for w in &list {
            let placed = w.center[0].is_finite() && w.center[1].is_finite() && w.level.is_finite();
            let sized = w.radius.is_finite() && w.radius > 0.0;
            if !(placed && sized) {
                return Err(format!("water '{}' has a number that is no size", w.name));
            }
        }
        Ok(Self {
            list,
            rivers: Vec::new(),
            seas: Vec::new(),
        })
    }

    /// The same waters with `seas` beside them; a sea with a number that is
    /// no number or an outline of fewer than three points is refused. Seas
    /// come before rivers, which may end in one.
    pub fn with_seas(mut self, seas: Vec<Sea>) -> Result<Self, String> {
        for s in &seas {
            s.check()?;
        }
        self.seas = seas;
        Ok(self)
    }

    /// The same waters with `rivers` running into them; a river that breaks
    /// a rule of the design (`River::check`) is refused.
    pub fn with_rivers(mut self, rivers: Vec<River>) -> Result<Self, String> {
        for r in &rivers {
            r.check(&self.list, &self.seas)?;
        }
        self.rivers = rivers;
        Ok(self)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let parsed: Parsed = toml::from_str(text).map_err(|e| e.to_string())?;
        Self::new(parsed.water)?
            .with_seas(parsed.sea)?
            .with_rivers(parsed.river)
    }

    pub fn list(&self) -> &[Water] {
        &self.list
    }

    pub fn rivers(&self) -> &[River] {
        &self.rivers
    }

    pub fn seas(&self) -> &[Sea] {
        &self.seas
    }

    /// The river over (x, z), given the ground there: the nearest within
    /// reach whose level stands over the ground.
    fn river_over(&self, x: f32, z: f32, ground: f32) -> Option<RiverAt> {
        self.rivers
            .iter()
            .filter_map(|r| r.at(x, z))
            .filter(|at| ground < at.level)
            .min_by(|a, b| a.off.total_cmp(&b.off))
    }

    /// The level of the water over (x, z), given the ground there: `Some`
    /// where the ground is below a water's level within its reach. A point
    /// that is not a number is dry.
    ///
    /// Within a river's reach the river decides: its mouth shares the level
    /// of the still water it runs into, so the hand-over has no step, and a
    /// lake's reach (wide, for its wobbling shore) never claims the channel
    /// running into it.
    pub fn level_over(&self, x: f32, z: f32, ground: f32) -> Option<f32> {
        if let Some(at) = self.river_over(x, z, ground) {
            return Some(at.level);
        }
        let lake = self
            .list
            .iter()
            .find(|w| {
                let (dx, dz) = (x - w.center[0], z - w.center[1]);
                // Keep-only-when-inside: NaN compares false and is dry.
                ground < w.level && (dx * dx + dz * dz).sqrt() <= w.radius * WATER_REACH
            })
            .map(|w| w.level);
        lake.or_else(|| {
            self.seas
                .iter()
                .find(|s| ground < s.level && s.contains(x, z))
                .map(|s| s.level)
        })
    }

    /// Whether any water comes within `r` of (x, z): a river's or a lake's
    /// reach, or a sea's outline. Where none does, every point within `r` is
    /// dry whatever the ground is, so somebody with many points to ask about
    /// asks this once for all of them (a river's line is a hundred stretches
    /// long, and `level_over` measures to each). A point or an `r` that is not
    /// a number is told there may be.
    pub fn near(&self, x: f32, z: f32, r: f32) -> bool {
        if !(x.is_finite() && z.is_finite() && r.is_finite()) {
            return true;
        }
        let far = |dx: f32, dz: f32| (dx * dx + dz * dz).sqrt();
        self.rivers.iter().any(|river| {
            let reach = river.width * 0.5 * RIVER_REACH + r;
            river
                .points
                .windows(2)
                .any(|pair| off_line(pair[0].at, pair[1].at, x, z) <= reach)
        }) || self
            .list
            .iter()
            .any(|w| far(x - w.center[0], z - w.center[1]) <= w.radius * WATER_REACH + r)
            || self.seas.iter().any(|s| {
                let n = s.outline.len();
                s.contains(x, z)
                    || (0..n).any(|i| off_line(s.outline[i], s.outline[(i + 1) % n], x, z) <= r)
            })
    }

    /// Whether (x, z) is in a sea's open water: inside a sea's outline and
    /// its open-sea outline (wet or not; the caller asks whether a body
    /// swims there).
    pub fn in_open_sea(&self, x: f32, z: f32) -> bool {
        self.seas
            .iter()
            .any(|s| s.contains(x, z) && s.in_open(x, z))
    }

    /// Whether (x, z) is within a river's reach (wet or not): there the
    /// river, not a lake, decides the water.
    pub fn in_river_reach(&self, x: f32, z: f32) -> bool {
        self.rivers.iter().any(|r| r.at(x, z).is_some())
    }

    /// The current over (x, z), given the ground there, metres a second along
    /// x and z: the river's speed mid-stream along its line, falling away to
    /// nothing at its banks (half its width from the line). Nothing in still
    /// water or on dry ground. Only a swimmer is carried by it
    /// (`tick/movement.rs`). Past its mouth the line's last stretch still
    /// carries a swimmer the rest of its reach, out into the still water.
    pub fn current_at(&self, x: f32, z: f32, ground: f32) -> (f32, f32) {
        match self.river_over(x, z, ground) {
            Some(at) if at.off < at.half => {
                let push = at.speed * (1.0 - (at.off / at.half).powi(2));
                (at.along.0 * push, at.along.1 * push)
            }
            _ => (0.0, 0.0),
        }
    }

    /// How steeply the water's surface falls over (x, z), given the ground
    /// there: a river's fall along its line, metres down for each metre.
    /// Nothing in still water or on dry ground. What holds a boat at the
    /// head of a rapid (`vehicles::BOAT_MAX_GRADE`).
    pub fn grade_at(&self, x: f32, z: f32, ground: f32) -> f32 {
        self.river_over(x, z, ground).map_or(0.0, |at| at.grade)
    }

    /// The height a floating body's feet ride at over (x, z): `Some` where
    /// the water is deeper than the draft (swimming depth), `None` where it
    /// is waded or dry.
    pub fn float_height(&self, x: f32, z: f32, ground: f32) -> Option<f32> {
        self.level_over(x, z, ground)
            .map(|level| level - FLOAT_DRAFT)
            .filter(|float| ground < *float)
    }

    /// The rivers, for the boot line and the logs.
    pub fn describe_rivers(&self) -> String {
        let names: Vec<&str> = self.rivers.iter().map(|r| r.name.as_str()).collect();
        format!("{} ({})", self.rivers.len(), names.join(", "))
    }

    /// The still waters, for the boot line and the logs.
    pub fn describe(&self) -> String {
        let names: Vec<&str> = self.list.iter().map(|w| w.name.as_str()).collect();
        format!("{} ({})", self.list.len(), names.join(", "))
    }

    /// The seas, for the boot line and the logs.
    pub fn describe_seas(&self) -> String {
        let names: Vec<&str> = self.seas.iter().map(|s| s.name.as_str()).collect();
        format!("{} ({})", self.seas.len(), names.join(", "))
    }
}

/// The waters this binary was built with. A file that does not parse stops
/// the server at first use.
pub fn compiled() -> &'static Arc<Waters> {
    static WATERS: OnceLock<Arc<Waters>> = OnceLock::new();
    WATERS.get_or_init(|| {
        Arc::new(
            Waters::parse(WATERS_TOML).unwrap_or_else(|e| {
                panic!("waters.toml must be valid; fix the embedded file: {e}")
            }),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pond() -> Waters {
        Waters::new(vec![Water {
            name: "pond".into(),
            center: [10.0, -20.0],
            level: 5.0,
            radius: 10.0,
        }])
        .unwrap()
    }

    /// A square bay 100 m across at level 0, its open sea the southern half.
    fn bay() -> Waters {
        Waters::empty()
            .with_seas(vec![Sea {
                name: "bay".into(),
                level: 0.0,
                outline: vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]],
                open_sea: vec![[0.0, 50.0], [100.0, 50.0], [100.0, 100.0], [0.0, 100.0]],
            }])
            .unwrap()
    }

    #[test]
    fn a_sea_is_where_the_ground_is_below_its_level_inside_its_outline() {
        let w = bay();
        assert_eq!(w.level_over(50.0, 20.0, -5.0), Some(0.0));
        assert_eq!(
            w.level_over(50.0, 20.0, 0.5),
            None,
            "dry ground in the outline"
        );
        assert_eq!(
            w.level_over(150.0, 20.0, -5.0),
            None,
            "low ground outside it"
        );
        assert_eq!(w.level_over(f32::NAN, 20.0, -5.0), None);
        assert_eq!(w.float_height(50.0, 20.0, -5.0), Some(-FLOAT_DRAFT));
        assert_eq!(w.float_height(50.0, 20.0, -1.0), None, "waded");
        assert!(!w.in_open_sea(50.0, 20.0));
        assert!(w.in_open_sea(50.0, 80.0));
        assert!(!w.in_open_sea(150.0, 80.0), "open water is inside the sea");
        assert!(!w.in_open_sea(50.0, f32::NAN));
    }

    /// Where `near` says no water comes, there is none, on the zone's own
    /// waters: every point within that far is dry, on the lowest ground there
    /// is. And it says so over most of the zone, or nobody would ask it.
    #[test]
    fn no_water_near_is_no_water_anywhere_near() {
        use rand::{Rng, SeedableRng};
        let w = compiled();
        let mut rng = rand::rngs::StdRng::seed_from_u64(20261222);
        let (mut dry, mut wet, mut missed) = (0, 0, 0);
        for _ in 0..3_000 {
            let (x, z) = (
                rng.gen_range(-2000.0..2000.0f32),
                rng.gen_range(-2000.0..2000.0f32),
            );
            let r = rng.gen_range(0.0..40.0f32);
            let near = w.near(x, z, r);
            // The edge of the circle, where a reach left out would show, and
            // its inside.
            let any = (0..48).any(|k| {
                let (sin, cos) = (k as f32 / 32.0 * std::f32::consts::TAU).sin_cos();
                let off = if k < 32 {
                    r
                } else {
                    r * rng.gen_range(0.0..1.0f32)
                };
                w.level_over(x + cos * off, z + sin * off, -1_000.0)
                    .is_some()
            });
            if near {
                wet += 1;
                missed += usize::from(!any);
            } else {
                dry += 1;
                assert!(!any, "water within {r} m of ({x}, {z})");
            }
        }
        assert!(dry > 1_500 && wet > 200, "{dry} dry, {wet} near water");
        assert!(missed * 10 < wet, "{missed} of {wet} near nothing");
        for bad in [f32::NAN, f32::INFINITY] {
            assert!(w.near(bad, 0.0, 1.0) && w.near(0.0, bad, 1.0) && w.near(0.0, 0.0, bad));
        }
        assert!(!Waters::empty().near(0.0, 0.0, 40.0));
    }

    #[test]
    fn a_river_and_a_lake_come_before_the_sea() {
        let mut w = Waters::new(vec![Water {
            name: "pool".into(),
            center: [20.0, 20.0],
            level: 3.0,
            radius: 5.0,
        }])
        .unwrap()
        .with_seas(bay().seas)
        .unwrap();
        assert_eq!(
            w.level_over(20.0, 20.0, -2.0),
            Some(3.0),
            "the lake decides"
        );
        w = w
            .with_rivers(vec![River {
                name: "creek".into(),
                width: 20.0,
                points: vec![
                    RiverPoint {
                        at: [80.0, -60.0],
                        level: 2.0,
                        speed: 0.5,
                    },
                    RiverPoint {
                        at: [80.0, 30.0],
                        level: 0.0,
                        speed: 0.5,
                    },
                ],
            }])
            .unwrap();
        assert_eq!(
            w.level_over(80.0, -20.0, -1.0).map(|l| l > 0.0),
            Some(true),
            "the river decides"
        );
        assert!(w.current_at(80.0, -20.0, -1.0) != (0.0, 0.0));
    }

    #[test]
    fn a_river_may_end_in_a_sea_at_its_level_and_nowhere_else() {
        let river = |level: f32, end: [f32; 2]| River {
            name: "creek".into(),
            width: 20.0,
            points: vec![
                RiverPoint {
                    at: [80.0, -60.0],
                    level: 2.0,
                    speed: 0.5,
                },
                RiverPoint {
                    at: end,
                    level,
                    speed: 0.5,
                },
            ],
        };
        assert!(bay().with_rivers(vec![river(0.0, [80.0, 30.0])]).is_ok());
        assert!(
            bay().with_rivers(vec![river(1.0, [80.0, 30.0])]).is_err(),
            "above the sea"
        );
        assert!(
            bay().with_rivers(vec![river(0.0, [180.0, 30.0])]).is_err(),
            "outside it"
        );
    }

    #[test]
    fn a_sea_with_a_bad_outline_is_refused() {
        let sea = |outline: Vec<[f32; 2]>, level: f32| Sea {
            name: "bad".into(),
            level,
            outline,
            open_sea: Vec::new(),
        };
        let square = vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]];
        assert!(Waters::empty()
            .with_seas(vec![sea(square.clone(), 0.0)])
            .is_ok());
        assert!(Waters::empty()
            .with_seas(vec![sea(vec![[0.0, 0.0], [1.0, 0.0]], 0.0)])
            .is_err());
        assert!(Waters::empty()
            .with_seas(vec![sea(square.clone(), f32::NAN)])
            .is_err());
        let mut nan = square;
        nan[1][0] = f32::INFINITY;
        assert!(Waters::empty().with_seas(vec![sea(nan, 0.0)]).is_err());
    }

    #[test]
    fn water_is_where_the_ground_is_below_the_level_within_reach() {
        let w = pond();
        assert_eq!(w.level_over(10.0, -20.0, 0.0), Some(5.0));
        // Ground at or above the level is dry, in the middle of the lake too.
        assert_eq!(w.level_over(10.0, -20.0, 5.0), None);
        assert_eq!(w.level_over(10.0, -20.0, 7.0), None);
        // Inside the reach (1.9 radii) and past it.
        assert_eq!(w.level_over(10.0 + 18.9, -20.0, 0.0), Some(5.0));
        assert_eq!(w.level_over(10.0 + 19.1, -20.0, 0.0), None);
        // A point or a ground that is not a number is dry.
        assert_eq!(w.level_over(f32::NAN, -20.0, 0.0), None);
        assert_eq!(w.level_over(10.0, -20.0, f32::NAN), None);
        assert_eq!(Waters::empty().level_over(10.0, -20.0, 0.0), None);
    }

    #[test]
    fn a_body_floats_only_where_the_water_is_deeper_than_its_draft() {
        let w = pond();
        // 5 m of water: afloat, feet 1.3 m under the surface.
        assert_eq!(w.float_height(10.0, -20.0, 0.0), Some(5.0 - FLOAT_DRAFT));
        // 1.2 m of water is waded; 1.4 m is swum.
        assert_eq!(w.float_height(10.0, -20.0, 3.8), None);
        assert!(w.float_height(10.0, -20.0, 3.6).is_some());
    }

    #[test]
    fn a_water_with_no_size_is_refused() {
        let bad = |level: f32, radius: f32| {
            Waters::new(vec![Water {
                name: "bad".into(),
                center: [0.0, 0.0],
                level,
                radius,
            }])
        };
        assert!(bad(f32::NAN, 10.0).is_err());
        assert!(bad(5.0, 0.0).is_err());
        assert!(bad(5.0, f32::INFINITY).is_err());
        assert!(Waters::parse(
            "[[water]]\nname = \"x\"\ncenter = [0.0, 0.0]\nlevel = 1.0\nradius = 2.0\n"
        )
        .is_ok());
    }

    /// A mere at the origin and a river running into it from the east:
    /// level 14 at its source (200, 0), 12 at (100, 0) and the mere's 10 at
    /// its mouth (20, 0), inside the mere.
    fn mere_and_river() -> Waters {
        Waters::new(vec![Water {
            name: "mere".into(),
            center: [0.0, 0.0],
            level: 10.0,
            radius: 30.0,
        }])
        .unwrap()
        .with_rivers(vec![river(&[
            (200.0, 14.0, 1.0),
            (100.0, 12.0, 1.2),
            (20.0, 10.0, 0.8),
        ])])
        .unwrap()
    }

    /// A river along z = 0 through (x, level, speed) points, 24 m wide.
    fn river(points: &[(f32, f32, f32)]) -> River {
        River {
            name: "the run".into(),
            width: 24.0,
            points: points
                .iter()
                .map(|&(x, level, speed)| RiverPoint {
                    at: [x, 0.0],
                    level,
                    speed,
                })
                .collect(),
        }
    }

    #[test]
    fn a_rivers_level_falls_along_its_line() {
        let w = mere_and_river();
        assert_eq!(w.level_over(200.0, 0.0, 0.0), Some(14.0));
        assert_eq!(w.level_over(150.0, 0.0, 0.0), Some(13.0));
        assert_eq!(w.level_over(150.0, 9.0, 0.0), Some(13.0));
        // Within reach (2.25 half widths, 27 m) and past it.
        assert_eq!(w.level_over(150.0, 26.9, 0.0), Some(13.0));
        assert_eq!(w.level_over(150.0, 27.1, 0.0), None);
        // Ground at or over the level there is dry.
        assert_eq!(w.level_over(150.0, 0.0, 13.0), None);
        // Swimming depth and wading depth, against the level there.
        assert_eq!(w.float_height(150.0, 0.0, 10.0), Some(13.0 - FLOAT_DRAFT));
        assert_eq!(w.float_height(150.0, 0.0, 12.0), None);
        // Not a number is dry.
        assert_eq!(w.level_over(f32::NAN, 0.0, 0.0), None);
    }

    #[test]
    fn a_bend_falls_as_steeply_as_its_steeper_stretch() {
        // A gentle stretch south, then a rapid east: the wedge outside the
        // bend is part of the rapid, the source's and the mouth's ends are
        // their own stretches'.
        let river = River {
            name: "the bend".into(),
            width: 12.0,
            points: vec![
                RiverPoint {
                    at: [0.0, 0.0],
                    level: 10.0,
                    speed: 0.5,
                },
                RiverPoint {
                    at: [0.0, -20.0],
                    level: 9.9,
                    speed: 0.5,
                },
                RiverPoint {
                    at: [20.0, -20.0],
                    level: 8.0,
                    speed: 0.5,
                },
            ],
        };
        let (gentle, steep) = (0.1 / 20.0, 1.9 / 20.0);
        let near = |v: f32, want: f32| (v - want).abs() < 1e-6;
        assert!(near(river.at(1.0, -10.0).expect("in reach").grade, gentle));
        assert!(near(river.at(10.0, -21.0).expect("in reach").grade, steep));
        let wedge = river.at(-3.0, -23.0).expect("in reach");
        assert!(near(wedge.grade, steep), "{wedge:?}");
        assert!(near(river.at(-2.0, 3.0).expect("in reach").grade, gentle));
        assert!(near(river.at(23.0, -18.0).expect("in reach").grade, steep));
    }

    #[test]
    fn the_current_runs_down_the_middle_and_dies_at_the_banks() {
        let w = mere_and_river();
        let (cx, cz) = w.current_at(150.0, 0.0, 0.0);
        // Down the line, west, at the speed there (1.1 halfway between).
        assert!((cx + 1.1).abs() < 1e-5 && cz.abs() < 1e-5, "{cx} {cz}");
        // Three quarters of the way to the bank: 1 - 0.75^2 of it.
        let (cx, _) = w.current_at(150.0, 9.0, 0.0);
        assert!((cx + 1.1 * (1.0 - 0.75f32.powi(2))).abs() < 1e-5, "{cx}");
        // At the bank and past it (still water within reach), none.
        assert_eq!(w.current_at(150.0, 12.0, 0.0), (0.0, 0.0));
        assert_eq!(w.current_at(150.0, 15.0, 0.0), (0.0, 0.0));
        // In the mere past the river's reach, none: still water is still.
        assert_eq!(w.current_at(-10.0, 0.0, 0.0), (0.0, 0.0));
        assert_eq!(w.current_at(10.0, 28.0, 0.0), (0.0, 0.0));
        // On dry ground, none.
        assert_eq!(w.current_at(150.0, 0.0, 20.0), (0.0, 0.0));
        assert_eq!(w.current_at(400.0, 0.0, 0.0), (0.0, 0.0));
    }

    #[test]
    fn a_river_that_breaks_a_rule_is_refused() {
        let mere = || {
            Waters::new(vec![Water {
                name: "mere".into(),
                center: [0.0, 0.0],
                level: 10.0,
                radius: 30.0,
            }])
            .unwrap()
        };
        let with = |r: River| mere().with_rivers(vec![r]);
        assert!(with(river(&[(200.0, 14.0, 1.0), (20.0, 10.0, 1.0)])).is_ok());
        // Uphill.
        assert!(with(river(&[(200.0, 9.0, 1.0), (20.0, 10.0, 1.0)])).is_err());
        // Steeper than the grade allows (5 m down in 2 m).
        assert!(with(river(&[(22.0, 15.0, 1.0), (20.0, 10.0, 1.0)])).is_err());
        // A current over the most.
        assert!(with(river(&[
            (200.0, 14.0, MAX_CURRENT + 0.1),
            (20.0, 10.0, 1.0)
        ]))
        .is_err());
        assert!(with(river(&[(200.0, 14.0, -0.5), (20.0, 10.0, 1.0)])).is_err());
        // Ending on dry land, or in the mere at another level.
        assert!(with(river(&[(200.0, 14.0, 1.0), (60.0, 10.0, 1.0)])).is_err());
        assert!(with(river(&[(200.0, 14.0, 1.0), (20.0, 11.0, 1.0)])).is_err());
        // Too narrow, too wide, one point, a point that is no number.
        let mut narrow = river(&[(200.0, 14.0, 1.0), (20.0, 10.0, 1.0)]);
        narrow.width = 10.0;
        assert!(with(narrow).is_err());
        let mut wide = river(&[(200.0, 14.0, 1.0), (20.0, 10.0, 1.0)]);
        wide.width = 60.0;
        assert!(with(wide).is_err());
        assert!(with(river(&[(20.0, 10.0, 1.0)])).is_err());
        assert!(with(river(&[(f32::NAN, 14.0, 1.0), (20.0, 10.0, 1.0)])).is_err());
    }

    /// The design's two rules, on the numbers: a fresh swimmer always makes
    /// headway against the fastest current, and the best swimmer going with
    /// it is no faster than a run (a speed buff raises the swim with the run,
    /// never the current, so both rules hold under one).
    #[test]
    fn the_current_obeys_both_rules() {
        let run = crate::world::RUN_SPEED;
        assert!(
            MAX_CURRENT < SWIM_SPEED_SHARE * run,
            "a fresh swimmer cannot swim against it"
        );
        assert!(
            MAX_CURRENT + SWIM_SPEED_SHARE_MASTER * run <= run,
            "a river is a faster road than running"
        );
    }

    /// The compiled rivers against the compiled ground: each has swimming
    /// depth somewhere, and each is closed along its banks and at its source
    /// (ground at or over its level at the edge of its reach), except where
    /// it runs into the still water it ends in.
    #[test]
    fn every_compiled_river_is_deep_somewhere_and_closed_at_its_banks() {
        let terrain = crate::world::terrain::compiled();
        let waters = compiled();
        // No water at a point on the edge of a river's reach, unless it is
        // the still water the river runs into.
        let dry_at_the_edge = |r: &River, x: f32, z: f32| {
            let in_still_water = waters.list().iter().any(|w| {
                ((x - w.center[0]).powi(2) + (z - w.center[1]).powi(2)).sqrt()
                    <= w.radius * WATER_REACH
            }) || waters.seas().iter().any(|s| s.contains(x, z));
            assert!(
                in_still_water || terrain.water_level(x, z).is_none(),
                "{}: open at its edge at ({x}, {z}): ground {}, water {:?}",
                r.name,
                terrain.ground(x, z),
                terrain.water_level(x, z)
            );
        };
        for r in waters.rivers() {
            let reach = r.width * 0.5 * RIVER_REACH;
            let mut deepest = 0.0f32;
            for pair in r.points.windows(2) {
                let (a, b) = (&pair[0], &pair[1]);
                let (abx, abz) = (b.at[0] - a.at[0], b.at[1] - a.at[1]);
                let len = (abx * abx + abz * abz).sqrt();
                let (ux, uz) = (abx / len, abz / len);
                let steps = (len / 2.0).ceil() as i32;
                for i in 0..=steps {
                    let t = i as f32 / steps as f32;
                    let (x, z) = (a.at[0] + abx * t, a.at[1] + abz * t);
                    let level = a.level + (b.level - a.level) * t;
                    deepest = deepest.max(level - terrain.ground(x, z));
                    for side in [-1.0f32, 1.0] {
                        for back in [0.0f32, 3.0] {
                            let off = reach - back;
                            let (sx, sz) = (x - uz * off * side, z + ux * off * side);
                            dry_at_the_edge(r, sx, sz);
                        }
                    }
                }
            }
            // The source: the edge of the reach straight back up the line.
            let (a, b) = (&r.points[0], &r.points[1]);
            let (abx, abz) = (b.at[0] - a.at[0], b.at[1] - a.at[1]);
            let len = (abx * abx + abz * abz).sqrt();
            for back in [0.0f32, 3.0] {
                let off = reach - back;
                dry_at_the_edge(r, a.at[0] - abx / len * off, a.at[1] - abz / len * off);
            }
            assert!(
                deepest > FLOAT_DRAFT + 1.0,
                "{}: no swimming depth (deepest {deepest} m)",
                r.name
            );
        }
    }

    /// The compiled waters against the compiled ground: each has swimming
    /// depth somewhere, and each is closed at its edge. Water is level, so
    /// ground below the level at the very end of a water's reach would be a
    /// place where the surface stops in mid-air: a swimmer crossing it would
    /// be dropped to the ground beyond. The terrain author's report holds
    /// the same rule before a ground is written.
    #[test]
    fn every_compiled_water_is_deep_somewhere_and_closed_at_its_edge() {
        let terrain = crate::world::terrain::compiled();
        for w in compiled().list() {
            let (cx, cz) = (w.center[0], w.center[1]);
            let reach = w.radius * WATER_REACH;
            let mut deepest = 0.0f32;
            let mut open: Option<(f32, f32, f32)> = None;
            let step = 2.0;
            let n = (reach / step).ceil() as i32 + 1;
            for iz in -n..=n {
                for ix in -n..=n {
                    let (x, z) = (cx + ix as f32 * step, cz + iz as f32 * step);
                    let d = ((x - cx).powi(2) + (z - cz).powi(2)).sqrt();
                    let ground = terrain.ground(x, z);
                    if d <= reach {
                        deepest = deepest.max(w.level - ground);
                    }
                    // The last 15 m inside the reach, and 15 m past it, but
                    // not a river's channel running in (the river decides
                    // there, and its own test holds its banks).
                    if (d - reach).abs() <= 15.0
                        && ground < w.level
                        && !compiled().in_river_reach(x, z)
                        && open.is_none()
                    {
                        open = Some((x, z, ground));
                    }
                }
            }
            assert!(
                deepest > FLOAT_DRAFT + 1.0,
                "{}: no swimming depth (deepest {deepest} m)",
                w.name
            );
            assert!(
                open.is_none(),
                "{}: ground below the level ({}) at the edge of its reach: {open:?}",
                w.name,
                w.level
            );
        }
    }

    /// The sea twin of the test above. A sea is open only where its outline
    /// leaves the plate (the plate's hold is its edge there); everywhere
    /// inside the plate, the ground just outside its outline stands at or
    /// over its level, so no swimmer crossing the outline is dropped to the
    /// ground beyond. A river running in decides its own channel. And a sea
    /// has swimming depth somewhere.
    #[test]
    fn every_compiled_sea_is_deep_and_closed_inside_the_plate() {
        let terrain = crate::world::terrain::compiled();
        let seas = compiled().seas();
        assert!(!seas.is_empty(), "the zone has a sea");
        for s in seas {
            let o = &s.outline;
            let near_edge = |x: f32, z: f32| {
                (0..o.len()).any(|i| {
                    let (a, b) = (o[i], o[(i + 1) % o.len()]);
                    let (dx, dz) = (b[0] - a[0], b[1] - a[1]);
                    let len2 = dx * dx + dz * dz;
                    let t = (((x - a[0]) * dx + (z - a[1]) * dz) / len2).clamp(0.0, 1.0);
                    let (px, pz) = (a[0] + t * dx, a[1] + t * dz);
                    (x - px).powi(2) + (z - pz).powi(2) <= 15.0 * 15.0
                })
            };
            let min_x = o.iter().map(|p| p[0]).fold(f32::INFINITY, f32::min) - 20.0;
            let max_x = o.iter().map(|p| p[0]).fold(f32::NEG_INFINITY, f32::max) + 20.0;
            let min_z = o.iter().map(|p| p[1]).fold(f32::INFINITY, f32::min) - 20.0;
            let max_z = o.iter().map(|p| p[1]).fold(f32::NEG_INFINITY, f32::max) + 20.0;
            let step = 2.0;
            let (mut deepest, mut checked) = (0.0f32, 0usize);
            let mut open: Option<(f32, f32, f32)> = None;
            let mut x = min_x;
            while x <= max_x {
                let mut z = min_z;
                while z <= max_z {
                    if terrain.on_plate(x, z) {
                        let ground = terrain.ground(x, z);
                        if s.contains(x, z) {
                            deepest = deepest.max(s.level - ground);
                        } else if ground < s.level
                            && !compiled().in_river_reach(x, z)
                            && open.is_none()
                            && near_edge(x, z)
                        {
                            open = Some((x, z, ground));
                        }
                        if !s.contains(x, z) && near_edge(x, z) {
                            checked += 1;
                        }
                    }
                    z += step;
                }
                x += step;
            }
            assert!(
                deepest > FLOAT_DRAFT + 1.0,
                "{}: no swimming depth (deepest {deepest} m)",
                s.name
            );
            assert!(
                checked > 1000,
                "{}: only {checked} points read beside its outline",
                s.name
            );
            assert!(
                open.is_none(),
                "{}: ground below the level ({}) just outside its outline: {open:?}",
                s.name,
                s.level
            );
        }
    }
}
