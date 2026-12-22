//! The flight map: where an air vehicle may fly and where anyone aboard one
//! may be set down (the client repo's docs/design/vehicles.md and
//! player_flight.md).
//!
//! Built once from the server's own ground, lazily, the first time a vehicle
//! asks (`Terrain::flight_map`). Two answers, one per question:
//!
//! - **Landable** is the ground a body could walk or swim to from a settlement
//!   (`RoamMap::build_floors` with water as a road): a body is set down only
//!   there, so a vehicle never puts anyone on a perch no foot reaches (the
//!   ridge's crest, a cliff's face, the mountains outside the zone).
//! - **Flyable** is a grid of 10 m cells: every cell within
//!   [`FLY_MARGIN_CELLS`] of a landable one, and every cell the zone's walls
//!   enclose (a hole the walkers go round, such as a lake's middle or a
//!   cliff's face, is flown over). The outermost ring of cells never is. So
//!   the mountains that close the zone close it to a rider too: a flier is
//!   held at the edge of the flyable cells exactly as a walker is held at
//!   the plate's edge.
//!
//! The rule that makes it hold: anything outside the flyable cells that
//! touches the plate's rim is outside the zone. The test
//! `no_rider_reaches_the_rim_of_the_compiled_zone` reads it on the real ground.

use super::{roam_map::RoamMap, terrain::Terrain};
use std::collections::VecDeque;

/// How far past the last landable cell a rider may fly, in cells (120 m on
/// the zone's 10 m cells): room to turn at a cliff's foot and to cross a
/// ridge whose crest no foot reaches.
pub const FLY_MARGIN_CELLS: usize = 12;

#[derive(Debug, Clone)]
pub struct FlightMap {
    gs: usize,
    cell: f32,
    min_x: f32,
    min_z: f32,
    landable: RoamMap,
    flyable: Vec<bool>,
}

impl FlightMap {
    /// The flight map of `terrain`, read from the settlements at `froms`.
    pub fn build(terrain: &Terrain, froms: &[(f32, f32)]) -> Self {
        let gs = terrain.grid_size();
        let cell = terrain.cell_size();
        let (min_x, min_z) = terrain.min_corner();
        let landable = RoamMap::build_floors(terrain, froms, true);
        let idx = |cx: usize, cz: usize| cz * gs + cx;
        // Distance in cells (the king's move) from the nearest landable cell,
        // out to the margin.
        let mut dist = vec![usize::MAX; gs * gs];
        let mut queue = VecDeque::new();
        for cz in 0..gs {
            for cx in 0..gs {
                if landable.cell_reached(cx, cz) {
                    dist[idx(cx, cz)] = 0;
                    queue.push_back((cx, cz));
                }
            }
        }
        while let Some((cx, cz)) = queue.pop_front() {
            let d = dist[idx(cx, cz)];
            if d >= FLY_MARGIN_CELLS {
                continue;
            }
            for (nx, nz) in neighbours8(cx, cz, gs) {
                if dist[idx(nx, nz)] == usize::MAX {
                    dist[idx(nx, nz)] = d + 1;
                    queue.push_back((nx, nz));
                }
            }
        }
        let rim = |cx: usize, cz: usize| cx == 0 || cz == 0 || cx + 1 == gs || cz + 1 == gs;
        let mut flyable: Vec<bool> = (0..gs * gs)
            .map(|i| dist[i] != usize::MAX && !rim(i % gs, i / gs))
            .collect();
        // The outside: every cell not yet flyable that the rim reaches
        // without crossing a flyable one. What is left enclosed is a hole in
        // the zone, flown over like the ground round it.
        let mut outside = vec![false; gs * gs];
        let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
        for cz in 0..gs {
            for cx in 0..gs {
                if rim(cx, cz) && !flyable[idx(cx, cz)] {
                    outside[idx(cx, cz)] = true;
                    queue.push_back((cx, cz));
                }
            }
        }
        while let Some((cx, cz)) = queue.pop_front() {
            for (nx, nz) in neighbours8(cx, cz, gs) {
                let i = idx(nx, nz);
                if !flyable[i] && !outside[i] {
                    outside[i] = true;
                    queue.push_back((nx, nz));
                }
            }
        }
        for (i, f) in flyable.iter_mut().enumerate() {
            if !outside[i] && !rim(i % gs, i / gs) {
                *f = true;
            }
        }
        Self {
            gs,
            cell,
            min_x,
            min_z,
            landable,
            flyable,
        }
    }

    /// The grid cell under a point, or `None` off the grid (and for a point
    /// that is not finite).
    fn cell_at(&self, x: f32, z: f32) -> Option<usize> {
        let extent = self.gs as f32 * self.cell;
        let (lx, lz) = (x - self.min_x, z - self.min_z);
        if !(lx >= 0.0 && lx <= extent && lz >= 0.0 && lz <= extent) {
            return None;
        }
        let cx = ((lx / self.cell).floor() as usize).min(self.gs - 1);
        let cz = ((lz / self.cell).floor() as usize).min(self.gs - 1);
        Some(cz * self.gs + cx)
    }

    /// Whether a rider may be over this point.
    pub fn flyable(&self, x: f32, z: f32) -> bool {
        self.cell_at(x, z).is_some_and(|i| self.flyable[i])
    }

    /// Whether a rider may be let down at this point: ground a body could
    /// walk or swim to from the town.
    pub fn landable(&self, x: f32, z: f32) -> bool {
        self.landable.roamable(x, z)
    }

    /// The flyable share of the grid, for the boot line.
    pub fn flyable_share(&self) -> f32 {
        if self.flyable.is_empty() {
            return 0.0;
        }
        self.flyable.iter().filter(|f| **f).count() as f32 / self.flyable.len() as f32
    }

    /// Whether any flyable cell lies on the grid's outermost ring of
    /// cells (never, by construction; a test holds it).
    pub fn touches_rim(&self) -> bool {
        let gs = self.gs;
        (0..gs * gs).any(|i| {
            let (cx, cz) = (i % gs, i / gs);
            self.flyable[i] && (cx == 0 || cz == 0 || cx + 1 == gs || cz + 1 == gs)
        })
    }
}

/// The up-to-eight cells round `(cx, cz)` on a grid `gs` cells a side.
fn neighbours8(cx: usize, cz: usize, gs: usize) -> impl Iterator<Item = (usize, usize)> {
    (-1i64..=1)
        .flat_map(|dz| (-1i64..=1).map(move |dx| (dx, dz)))
        .filter(|&(dx, dz)| dx != 0 || dz != 0)
        .filter_map(move |(dx, dz)| {
            let (nx, nz) = (cx as i64 + dx, cz as i64 + dz);
            (nx >= 0 && nz >= 0 && (nx as usize) < gs && (nz as usize) < gs)
                .then_some((nx as usize, nz as usize))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 20 x 20 grid of 10 m cells (x and z from -100 to 100): a floor at 0
    /// in the middle, a wall of mountains `wall` high round the outside three
    /// rings of cells.
    fn walled(wall: f32) -> Terrain {
        let n = 21;
        let mut h = vec![0.0; n * n];
        for iz in 0..n {
            for ix in 0..n {
                let edge = ix.min(iz).min(n - 1 - ix).min(n - 1 - iz);
                if edge < 3 {
                    h[iz * n + ix] = wall;
                }
            }
        }
        Terrain::from_heights(20, 10.0, [0.0; 3], 0.0, h).expect("a valid ground")
    }

    /// The middle is flyable and landable; the mountains are neither; the
    /// rim never is.
    #[test]
    fn a_walled_basin_is_flown_inside_and_not_over_its_walls() {
        let map = FlightMap::build(&walled(200.0), &[(0.0, 0.0)]);
        assert!(map.flyable(0.0, 0.0) && map.landable(0.0, 0.0));
        assert!(
            map.flyable(55.0, 0.0),
            "inside the margin past the last floor"
        );
        assert!(!map.landable(-85.0, 0.0), "a mountain is no landing");
        assert!(!map.flyable(-95.0, -95.0), "the rim is never flown");
        assert!(!map.touches_rim());
    }

    /// A flat plate with nothing round it: the whole of it is flown but its
    /// outermost ring.
    #[test]
    fn a_flat_plate_is_flown_to_one_cell_inside_its_rim() {
        let map = FlightMap::build(&Terrain::flat(20, 10.0, 0.0), &[(0.0, 0.0)]);
        assert!(map.flyable(85.0, 85.0));
        assert!(!map.flyable(95.0, 0.0));
        assert!(!map.touches_rim());
    }

    /// A hole the walkers go round (a pillar too steep to climb, in the
    /// middle of the basin) is flown over, as the ground round it is.
    #[test]
    fn a_hole_in_the_zone_is_flown_over() {
        let n = 41;
        let mut h = vec![0.0; n * n];
        for iz in 0..n {
            for ix in 0..n {
                let edge = ix.min(iz).min(n - 1 - ix).min(n - 1 - iz);
                if edge < 3 {
                    h[iz * n + ix] = 300.0;
                }
                // A plug 120 m across and 200 m tall in the middle: its top is
                // no floor any foot reaches, and it is wider than the margin.
                let (dx, dz) = (ix as i64 - 20, iz as i64 - 20);
                if dx.abs() <= 6 && dz.abs() <= 6 {
                    h[iz * n + ix] = 200.0;
                }
            }
        }
        let t = Terrain::from_heights(40, 10.0, [0.0; 3], 0.0, h).expect("a valid ground");
        let map = FlightMap::build(&t, &[(-120.0, -120.0)]);
        assert!(!map.landable(0.0, 0.0), "the plug's top is no landing");
        assert!(map.flyable(0.0, 0.0), "but it is flown over");
        assert!(!map.touches_rim());
    }

    /// The zone itself: nothing flyable reaches the plate's rim (the
    /// mountains and the plate's own edge over the sea close the zone to a
    /// rider), both settlements and every camp are flown over, and the share
    /// is about the walkable half, the Sundered Bay and their margin.
    #[test]
    fn no_rider_reaches_the_rim_of_the_compiled_zone() {
        let t = crate::world::terrain::compiled();
        let map = t.flight_map();
        assert!(!map.touches_rim());
        for (x, z) in crate::world::roam::SETTLEMENTS {
            assert!(map.flyable(x, z) && map.landable(x, z), "({x}, {z})");
        }
        for spawn in crate::world::zones::load_camps() {
            let [x, _, z] = spawn.pos;
            assert!(
                map.flyable(x, z) && map.landable(x, z),
                "{} at ({x}, {z}) is not flown to and landed by",
                spawn.mob.name
            );
        }
        let share = map.flyable_share();
        assert!((0.45..0.85).contains(&share), "flyable share {share}");
    }

    /// The zone's flight map drawn coarse, one character a 40 m square: `#`
    /// landable, `+` flown over only, `.` neither. Map north up.
    /// `cargo test -p projectdawn-server --lib print_the_flight_map -- --ignored --nocapture`
    #[test]
    #[ignore = "prints the map; nothing to assert"]
    fn print_the_flight_map() {
        let t = crate::world::terrain::compiled();
        let map = t.flight_map();
        let (min_x, min_z) = t.min_corner();
        let extent = t.grid_size() as f32 * t.cell_size();
        let step = 40.0;
        let n = (extent / step) as usize;
        // North is the world's -z: the first row printed is the lowest z.
        for row in 0..n {
            let z = min_z + (row as f32 + 0.5) * step;
            let line: String = (0..n)
                .map(|col| {
                    let x = min_x + (col as f32 + 0.5) * step;
                    if map.landable(x, z) {
                        '#'
                    } else if map.flyable(x, z) {
                        '+'
                    } else {
                        '.'
                    }
                })
                .collect();
            println!("{line}");
        }
    }
}
