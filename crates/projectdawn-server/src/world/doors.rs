//! The doors' rules (the client repo's docs/design/interiors_and_doors.md,
//! 2026-12-22). A door is a solid like any other while it is shut and is not
//! there while it is open (`obstacles.rs`, which also keeps which are open);
//! here is who may work one, and when one may shut. The step that applies them
//! is `tick/doors.rs`.
//!
//! The doors are the server's. EverQuest's server lets any client walk through
//! a shut one (EQEmu's `zone/doors.cpp` leaves collision to the client); this
//! one moves every body itself, so what a client draws or claims about a door
//! changes nothing. Two rules are Ultima Online's (`BaseDoor.cs`): an open door
//! shuts by itself, and never on anyone standing in the doorway.

use super::connection::Vec3f;
use super::obstacles::{Door, Obstacles, BODY_RADIUS, P2};
use super::terrain::Terrain;
use super::vehicles::{Pose, VehicleKind};
use std::time::Duration;

/// How far a body may be from the middle of a shut door to work it, metres
/// over the ground. Lockstep with the client's `ZoneDoors.REACH`.
pub const DOOR_REACH: f32 = 3.5;
/// How far over or under the foot of a door a body's feet may be to work it:
/// a flight of steps before it, never the floor above or below.
pub const DOOR_REACH_UP: f32 = 1.5;
/// How long a door stands open before it shuts by itself (the user,
/// 2026-12-22: "Doors close by themselves after 10 seconds").
pub const DOOR_CLOSE_SECS: f32 = 10.0;
/// The least time between two uses of a door by one player. A use inside it is
/// dropped in silence: only a modified client, or a double click, sends one.
pub const DOOR_USE_INTERVAL: Duration = Duration::from_millis(250);
/// A door does not shut on a body that would be in the doorway this soon at
/// the pace and heading it has now. Its client is that far ahead of the
/// server's word for where it is, and would have the door shut in its face, or
/// on it.
pub const DOORWAY_LEAD_SECS: f32 = 0.4;
/// How far either side of a shut leaf the sight test for reaching it looks, so
/// the leaf itself, which blocks sight, is never what is in the way.
const REACH_OFF_LEAF: f32 = 0.5;

/// Whether a body standing at `body` is near enough to work `door`. Written to
/// keep only what is in reach, so a position that is not a number reaches
/// nothing.
pub fn within_reach(body: Vec3f, door: &Door) -> bool {
    body.xz_distance_to(door.middle) <= DOOR_REACH
        && (body.y - door.middle.y).abs() <= DOOR_REACH_UP
}

/// Whether nothing stands between a body at `body` and the doorway: it sees one
/// side of the shut leaf or the other. Through the wall beside a door, from
/// the house next to it, a door is in reach and cannot be worked.
pub fn can_touch(terrain: &Terrain, body: Vec3f, door: &Door) -> bool {
    [REACH_OFF_LEAF, -REACH_OFF_LEAF].into_iter().any(|off| {
        terrain.can_see(
            body,
            Vec3f {
                x: door.middle.x + door.through.x * off,
                y: door.middle.y,
                z: door.middle.z + door.through.z * off,
            },
        )
    })
}

/// A living body as a closing door sees it: where its feet are, and how far it
/// goes in `DOORWAY_LEAD_SECS` (nothing, for one standing still).
#[derive(Debug, Clone, Copy)]
pub struct Passer {
    pub at: Vec3f,
    pub lead: P2,
}

impl Passer {
    pub fn standing(at: Vec3f) -> Self {
        Passer {
            at,
            lead: P2::new(0.0, 0.0),
        }
    }
}

/// Whether anyone among `bodies` is in door `id`'s doorway, or about to be: the
/// shut leaf would touch them where they stand or on the next bit of their
/// way. A door never shuts on a body, so it can never push one through to the
/// other side.
pub fn doorway_held(obstacles: &Obstacles, id: u16, bodies: &[Passer]) -> bool {
    bodies.iter().any(|b| {
        let from = P2::of(b.at);
        let to = P2::new(from.x + b.lead.x, from.z + b.lead.z);
        obstacles.leaf_meets(id, from, to, b.at.y, BODY_RADIUS)
    })
}

/// Whether door `id`'s leaf, shut, would stand in the hull of a vehicle of
/// `kind` at `pose`: in any of its circles, at any of the heights it fills
/// (`VehicleKind::spans`, what the hull's own test of a solid asks with:
/// `vehicles::hull_clear_of_solids`). A door never shuts on a hull, as it never
/// shuts on a body: the leaf would be a solid inside it, and the vehicle could
/// not move again until somebody opened the door.
pub fn doorway_held_by_hull(
    obstacles: &Obstacles,
    id: u16,
    kind: &VehicleKind,
    pose: Pose,
) -> bool {
    kind.hull.iter().any(|c| {
        let (x, z) = pose.to_world(c.x, c.z);
        let at = P2::new(x, z);
        kind.spans(pose.pos.y)
            .any(|span| obstacles.leaf_meets(id, at, at, span.feet, c.r))
    })
}

#[cfg(test)]
mod tests {
    use super::super::obstacles::Prism;
    use super::*;
    use std::sync::Arc;

    fn v(x: f32, y: f32, z: f32) -> Vec3f {
        Vec3f { x, y, z }
    }

    /// Two houses side by side, their shared wall along x = 0, each with a door
    /// in its front wall (along z = 0) 1.2 m from it.
    fn street() -> Terrain {
        let mut solids = vec![Prism::rect(-0.15, 0.0, 0.15, 6.0, 0.0, 3.0)];
        for side in [-1.0f32, 1.0] {
            let wall = |a: f32, b: f32| {
                let (x0, x1) = ((a * side).min(b * side), (a * side).max(b * side));
                Prism::rect(x0, 0.0, x1, 0.3, 0.0, 3.0)
            };
            solids.push(wall(0.15, 0.65));
            solids.push(wall(1.75, 5.0));
            let (x0, x1) = (
                (0.65 * side).min(1.75 * side),
                (0.65 * side).max(1.75 * side),
            );
            solids.push(Prism::door(x0, 0.0, x1, 0.3, 0.0, 2.3));
        }
        Terrain::flat(20, 20.0, 0.0)
            .with_obstacles(Arc::new(Obstacles::from_prisms(&solids).unwrap()))
    }

    #[test]
    fn a_door_is_worked_from_in_front_of_it_and_from_behind_it() {
        let t = street();
        let door = t.obstacles().door(1).unwrap();
        assert!((door.middle.x - 1.2).abs() < 1e-5);
        for at in [
            v(1.2, 0.0, -0.4),
            v(1.2, 0.0, 0.7),
            v(2.5, 0.0, -2.5),
            v(3.0, 0.0, 2.5),
        ] {
            assert!(
                within_reach(at, &door) && can_touch(&t, at, &door),
                "{at:?}"
            );
        }
        // Too far, a floor above, a cellar below, and nowhere at all.
        for at in [
            v(1.2, 0.0, -3.5),
            v(1.2, 2.6, -1.0),
            v(1.2, -2.0, -1.0),
            v(f32::NAN, 0.0, 0.0),
        ] {
            assert!(!within_reach(at, &door), "{at:?}");
        }
    }

    #[test]
    fn a_door_is_not_worked_through_the_wall_beside_it() {
        let t = street();
        let door = t.obstacles().door(1).unwrap();
        // Inside the next house, 1.7 m from this one's door.
        let next_door = v(-0.6, 0.0, 1.0);
        assert!(within_reach(next_door, &door));
        assert!(!can_touch(&t, next_door, &door));
        // Its own door it reaches, and the open air round both.
        let own = t.obstacles().door(0).unwrap();
        assert!(within_reach(next_door, &own) && can_touch(&t, next_door, &own));
        assert!(can_touch(&t, v(-0.6, 0.0, -1.0), &door));
    }

    #[test]
    fn a_door_stays_open_for_anyone_in_its_way() {
        let t = street();
        let o = t.obstacles();
        let held = |at: Vec3f, lead: (f32, f32)| {
            doorway_held(
                o,
                1,
                &[Passer {
                    at,
                    lead: P2::new(lead.0, lead.1),
                }],
            )
        };
        let still = (0.0, 0.0);
        assert!(!doorway_held(o, 1, &[]));
        assert!(held(v(1.2, 0.0, 0.15), still), "in the doorway");
        assert!(held(v(1.2, 0.0, -0.3), still), "half in it");
        assert!(!held(v(1.2, 0.0, -0.6), still), "before it");
        assert!(held(v(1.2, 0.0, -0.9), (0.0, 2.0)), "about to walk in");
        assert!(!held(v(1.2, 0.0, -0.9), (0.0, -2.0)), "walking off");
        assert!(!held(v(1.2, 0.0, -0.9), (3.0, 0.0)), "walking past");
        assert!(!held(v(1.2, 2.6, 0.15), still), "on the floor above");
        assert!(!held(v(-1.2, 0.0, 0.15), still), "in the other doorway");
        assert!(doorway_held(
            o,
            1,
            &[
                Passer::standing(v(9.0, 0.0, 9.0)),
                Passer::standing(v(1.2, 0.0, 0.15))
            ]
        ));
    }

    /// A gate three metres wide and five high, in a wall along z = 0 that has
    /// no lintel over it: what a vehicle can stand or hang in.
    fn gate() -> Terrain {
        let solids = [
            Prism::rect(-9.0, -0.15, -1.5, 0.15, 0.0, 5.0),
            Prism::rect(1.5, -0.15, 9.0, 0.15, 0.0, 5.0),
            Prism::door(-1.5, -0.15, 1.5, 0.15, 0.0, 5.0),
        ];
        Terrain::flat(20, 20.0, 0.0)
            .with_obstacles(Arc::new(Obstacles::from_prisms(&solids).unwrap()))
    }

    #[test]
    fn a_door_stays_open_for_a_hull_in_its_way() {
        let t = gate();
        let o = t.obstacles();
        let griffon = crate::world::vehicles::kind("griffon").expect("a griffon");
        let held = |x: f32, y: f32, z: f32| {
            let pose = Pose {
                pos: v(x, y, z),
                yaw: 0.0,
            };
            doorway_held_by_hull(o, 0, griffon, pose)
        };
        assert!(held(0.0, 0.0, 0.0), "standing in the gateway");
        assert!(held(0.0, 0.0, 0.4), "half in it");
        assert!(held(0.0, 3.0, 0.0), "hanging in it");
        assert!(held(0.0, -2.0, 0.0), "its top in it");
        assert!(!held(0.0, 0.0, 1.0), "before it");
        assert!(!held(0.0, 5.0, 0.0), "over it");
        assert!(!held(4.0, 0.0, 0.0), "at the wall beside it");
        assert!(
            !doorway_held_by_hull(
                o,
                7,
                griffon,
                Pose {
                    pos: v(0.0, 0.0, 0.0),
                    yaw: 0.0
                }
            ),
            "a door that is not there holds nothing"
        );
    }

    /// The door step shuts a door only where `doorway_held_by_hull` says no
    /// hull is in the way, and the vehicle step lets a hull be only where no
    /// solid is in it (`vehicles::hull_clear_of_solids`). The two must agree:
    /// wherever the first says the gate may shut, the hull is clear of the
    /// shut gate. Every kind, all round the gate, at every height and heading.
    #[test]
    fn a_door_that_may_shut_is_never_in_a_hull() {
        let t = gate();
        let o = t.obstacles();
        let (mut held, mut clear) = (0u32, 0u32);
        for kind in crate::world::vehicles::kinds() {
            for xi in -8..=8 {
                for zi in -24..=24 {
                    for yi in -6..=12 {
                        for turn in 0..4 {
                            let pose = Pose {
                                pos: v(xi as f32 * 0.37, yi as f32 * 0.5, zi as f32 * 0.21),
                                yaw: turn as f32 * 0.9,
                            };
                            if doorway_held_by_hull(o, 0, kind, pose) {
                                held += 1;
                                continue;
                            }
                            clear += 1;
                            assert!(
                                crate::world::vehicles::hull_clear_of_solids(&t, kind, pose)
                                    || !walls_clear(&t, kind, pose),
                                "the gate would shut inside a {} at {pose:?}",
                                kind.id
                            );
                        }
                    }
                }
            }
        }
        assert!(held > 1_000 && clear > 1_000, "{held} held, {clear} clear");
    }

    /// The same of a leaf hung over open ground, with nothing else over the
    /// spot under it (a door at the head of an outside stair): open, it was
    /// not there and the ground below was bare; shut, it was a top over that
    /// ground. The ground under it is no spot either way.
    #[test]
    fn the_ground_under_a_hung_leaf_answers_the_same_open_or_shut() {
        use crate::world::vehicles::landing_spot;
        let solids = [Prism::door(-0.5, -0.1, 0.5, 0.1, 2.5, 4.5)];
        let t = Terrain::flat(20, 20.0, 0.0)
            .with_obstacles(Arc::new(Obstacles::from_prisms(&solids).unwrap()));
        let o = t.obstacles();
        for open in [false, true] {
            o.set_open(0, open);
            assert!(
                landing_spot(&t, 0.0, 0.0).is_none(),
                "under the leaf, open {open}"
            );
            assert!(
                landing_spot(&t, 0.0, 1.0).is_some(),
                "beside it, open {open}"
            );
        }
    }

    /// A doorway is no place to set a body down from a vehicle, nor to put a
    /// vehicle down, whether its door stands open or shut; and whatever the
    /// door does, a spot answers as it did. A vehicle remembers the last spot
    /// that answered (`Vehicle::set_down`): with the door open a spot in the
    /// gateway answered, the door shut on it, and everyone aboard when the
    /// vehicle ended was sent to the town's arrival point instead.
    #[test]
    fn a_doorway_is_no_spot_to_set_a_body_down_open_or_shut() {
        use crate::world::vehicles::landing_spot;
        let t = gate();
        let o = t.obstacles();
        for open in [false, true] {
            o.set_open(0, open);
            assert!(landing_spot(&t, 0.0, 0.0).is_none(), "in it, open {open}");
            assert!(
                landing_spot(&t, 0.0, 0.5).is_none(),
                "half in it, open {open}"
            );
            assert!(
                landing_spot(&t, 0.0, 1.0).is_some(),
                "before it, open {open}"
            );
            assert!(
                landing_spot(&t, 0.0, -1.0).is_some(),
                "behind it, open {open}"
            );
        }
        let (mut spots, mut none) = (0u32, 0u32);
        for xi in -40..=40 {
            for zi in -30..=30 {
                let (x, z) = (xi as f32 * 0.11, zi as f32 * 0.07);
                o.set_open(0, false);
                let shut = landing_spot(&t, x, z).is_some();
                o.set_open(0, true);
                let open = landing_spot(&t, x, z).is_some();
                assert_eq!(shut, open, "the door changed the answer at ({x}, {z})");
                if shut {
                    spots += 1;
                } else {
                    none += 1;
                }
            }
        }
        o.set_open(0, false);
        assert!(spots > 500 && none > 500, "{spots} spots, {none} none");
    }

    /// Whether the hull is clear of everything but the gate: with the gate open.
    fn walls_clear(t: &Terrain, kind: &VehicleKind, pose: Pose) -> bool {
        t.obstacles().set_open(0, true);
        let clear = crate::world::vehicles::hull_clear_of_solids(t, kind, pose);
        t.obstacles().set_open(0, false);
        clear
    }
}
