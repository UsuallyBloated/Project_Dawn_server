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
//! Not in this slice: air, drowning and the Swimming skill (slice 2).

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
/// slows it too). The design's figure with no Swimming skill; the skill that
/// raises it to 0.70 comes with slice 2. Lockstep with `player.gd`.
pub const SWIM_SPEED_SHARE: f32 = 0.35;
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

#[derive(Deserialize)]
struct Parsed {
    #[serde(default)]
    water: Vec<Water>,
}

/// The waters of a ground. A ground built on its own has none.
#[derive(Debug, Clone, Default)]
pub struct Waters {
    list: Vec<Water>,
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
        Ok(Self { list })
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let parsed: Parsed = toml::from_str(text).map_err(|e| e.to_string())?;
        Self::new(parsed.water)
    }

    pub fn list(&self) -> &[Water] {
        &self.list
    }

    /// The level of the water over (x, z), given the ground there: `Some`
    /// where the ground is below a water's level within its reach. A point
    /// that is not a number is dry.
    pub fn level_over(&self, x: f32, z: f32, ground: f32) -> Option<f32> {
        self.list
            .iter()
            .find(|w| {
                let (dx, dz) = (x - w.center[0], z - w.center[1]);
                // Keep-only-when-inside: NaN compares false and is dry.
                ground < w.level && (dx * dx + dz * dz).sqrt() <= w.radius * WATER_REACH
            })
            .map(|w| w.level)
    }

    /// The height a floating body's feet ride at over (x, z): `Some` where
    /// the water is deeper than the draft (swimming depth), `None` where it
    /// is waded or dry.
    pub fn float_height(&self, x: f32, z: f32, ground: f32) -> Option<f32> {
        self.level_over(x, z, ground)
            .map(|level| level - FLOAT_DRAFT)
            .filter(|float| ground < *float)
    }

    /// For the boot line and the logs.
    pub fn describe(&self) -> String {
        let names: Vec<&str> = self.list.iter().map(|w| w.name.as_str()).collect();
        format!("{} ({})", self.list.len(), names.join(", "))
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
                    // The last 15 m inside the reach, and 15 m past it.
                    if (d - reach).abs() <= 15.0 && ground < w.level && open.is_none() {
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
}
