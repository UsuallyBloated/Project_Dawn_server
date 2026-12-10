//! The zone's compiled ground held to the content that stands on it (the first
//! hills, `first_hills_plan.md` in the client repo): every camp spawn and NPC
//! on a floor, the town flat, and the zone closed: the mountains outside the
//! walkable edge are a face at their foot, so nobody walks out.
//! The client's `tools/author_terrain.gd` reports the same before it writes the
//! heights; these hold it on the server side, so a hand edit of `terrain.toml`
//! (which its hash refuses anyway), of `zone_camps.toml` or of `npcs.toml` that
//! puts a mob or an NPC on a face fails here.

use super::connection::Vec3f;
use super::terrain::{compiled, Terrain, SLOPE_LIMIT_DEG, SLOPE_SLACK};
use super::{fall, npcs, safe_areas, zones};

/// The spawn and the four corners of its jitter square: a mob spawns anywhere
/// inside `radius` of its spawn point on x and z (`spawn_points.rs`).
fn jitter_square(x: f32, z: f32, r: f32) -> [(f32, f32); 5] {
    [
        (x, z),
        (x - r, z - r),
        (x + r, z - r),
        (x - r, z + r),
        (x + r, z + r),
    ]
}

fn slope_deg(t: &Terrain, x: f32, z: f32) -> f32 {
    let (gx, gz) = t.gradient(x, z);
    (gx * gx + gz * gz).sqrt().atan().to_degrees()
}

#[test]
fn every_camp_spawns_on_a_floor() {
    let t = compiled();
    let mut bad = Vec::new();
    for c in zones::load_camps() {
        for (x, z) in jitter_square(c.pos[0], c.pos[2], c.radius) {
            if !fall::is_floor(t.gradient(x, z)) {
                bad.push(format!(
                    "{} at ({x}, {z}): {:.1} deg",
                    c.mob.name,
                    slope_deg(t, x, z)
                ));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "camp spawns on ground no body stands on: {bad:?}"
    );
}

#[test]
fn every_npc_stands_on_flat_ground() {
    let t = compiled();
    for n in npcs::all() {
        let (x, z) = (n.pos[0], n.pos[2]);
        assert!(
            fall::is_floor(t.gradient(x, z)),
            "{} stands on {:.1} deg",
            n.name,
            slope_deg(t, x, z)
        );
        assert_eq!(
            t.ground(x, z),
            t.floor_y(),
            "{} is not on the floor",
            n.name
        );
    }
}

#[test]
fn the_town_square_is_flat() {
    let t = compiled();
    for area in safe_areas::areas() {
        let c = area.center();
        let r = area.radius.ceil() as i32;
        for dx in -r..=r {
            for dz in -r..=r {
                let (x, z) = (c.x + dx as f32, c.z + dz as f32);
                if ((dx * dx + dz * dz) as f32).sqrt() > area.radius {
                    continue;
                }
                assert_eq!(
                    t.ground(x, z),
                    t.floor_y(),
                    "{} is not flat at ({x}, {z})",
                    area.name
                );
                assert_eq!(
                    t.gradient(x, z),
                    (0.0, 0.0),
                    "{} slopes at ({x}, {z})",
                    area.name
                );
            }
        }
    }
}

/// The ground as the client's collider splits it: two triangles a cell, the
/// lower one on the cell's first corner and the upper one on its last, cut from
/// `(x1, z0)` to `(x0, z1)`. A triangle's index is `(cell z * grid + cell x) *
/// 2`, plus 1 for the upper one.
struct Walk {
    gs: usize,
    cell: f32,
    half: f32,
    /// Steeper than the slope rule's limit: a step up onto it is refused.
    face: Vec<bool>,
    /// The height of the triangle's middle.
    mid: Vec<f32>,
    /// Whether a walk from the town gets there.
    reached: Vec<bool>,
}

/// A triangle's corners as grid offsets from its cell.
fn corners(which: usize) -> [(i32, i32); 3] {
    if which == 0 {
        [(0, 0), (1, 0), (0, 1)]
    } else {
        [(1, 0), (1, 1), (0, 1)]
    }
}

impl Walk {
    fn triangle_at(&self, x: f32, z: f32) -> usize {
        let max = self.gs as f32 - 0.001;
        let fx = ((x + self.half) / self.cell).clamp(0.0, max);
        let fz = ((z + self.half) / self.cell).clamp(0.0, max);
        let (cx, cz) = (fx as usize, fz as usize);
        let upper = usize::from((fx - cx as f32) + (fz - cz as f32) > 1.0);
        (cz * self.gs + cx) * 2 + upper
    }

    fn centre(&self, tri: usize) -> (f32, f32) {
        let (cell, which) = (tri / 2, tri % 2);
        let (cx, cz) = ((cell % self.gs) as f32, (cell / self.gs) as f32);
        let (sx, sz) = corners(which)
            .iter()
            .fold((0.0, 0.0), |(x, z), c| (x + c.0 as f32, z + c.1 as f32));
        (
            -self.half + (cx + sx / 3.0) * self.cell,
            -self.half + (cz + sz / 3.0) * self.cell,
        )
    }

    /// Every other triangle that shares a corner with this one.
    fn neighbours(&self, tri: usize) -> Vec<usize> {
        let (cell, which) = (tri / 2, tri % 2);
        let (cx, cz) = ((cell % self.gs) as i32, (cell / self.gs) as i32);
        let mine = corners(which);
        let mut out = Vec::new();
        for dz in -1..=1 {
            for dx in -1..=1 {
                let (nx, nz) = (cx + dx, cz + dz);
                if nx < 0 || nz < 0 || nx >= self.gs as i32 || nz >= self.gs as i32 {
                    continue;
                }
                for other in 0..2 {
                    if dx == 0 && dz == 0 && other == which {
                        continue;
                    }
                    let shares = corners(other)
                        .iter()
                        .any(|c| mine.contains(&(c.0 + dx, c.1 + dz)));
                    if shares {
                        out.push((nz as usize * self.gs + nx as usize) * 2 + other);
                    }
                }
            }
        }
        out
    }
}

/// Who can walk where on the compiled ground, by the slope rule's own reading
/// (`Terrain::slope_ok`): a step that rises onto a face is refused, so a face
/// is entered only from above, and from a face (which no body stands on) the
/// only way is down. Triangle middles stand in for the heights; the walkers in
/// `nobody_walks_out_of_the_zone` hold this reading to the real step.
fn walk_from_town(t: &Terrain) -> Walk {
    let gs = t.grid_size();
    let cell = t.cell_size();
    let half = gs as f32 * cell * 0.5;
    let limit = SLOPE_LIMIT_DEG.to_radians().tan() * (1.0 + SLOPE_SLACK);
    // Water is a road (the client repo's water_and_swimming.md, ledger 4): a
    // swimmer crosses swimming-depth water whatever its bed does, riding at
    // the floating height, and lands wherever the ground rises out of it at
    // a slope it could walk. So a vertex under swimming depth stands at the
    // floating height in this reading, and every shore of a water is reached
    // from every other.
    let h = |ix: usize, iz: usize| {
        let (x, z) = (-half + ix as f32 * cell, -half + iz as f32 * cell);
        let ground = t.mesh_height(x, z).expect("a grid vertex is on the mesh");
        t.float_height(x, z).unwrap_or(ground).max(ground)
    };
    let mut walk = Walk {
        gs,
        cell,
        half,
        face: vec![false; gs * gs * 2],
        mid: vec![0.0; gs * gs * 2],
        reached: vec![false; gs * gs * 2],
    };
    for cz in 0..gs {
        for cx in 0..gs {
            let (h00, h10, h01, h11) = (h(cx, cz), h(cx + 1, cz), h(cx, cz + 1), h(cx + 1, cz + 1));
            let tri = (cz * gs + cx) * 2;
            let lower = ((h10 - h00).powi(2) + (h01 - h00).powi(2)).sqrt() / cell;
            let upper = ((h11 - h01).powi(2) + (h11 - h10).powi(2)).sqrt() / cell;
            walk.face[tri] = lower > limit;
            walk.face[tri + 1] = upper > limit;
            walk.mid[tri] = (h00 + h10 + h01) / 3.0;
            walk.mid[tri + 1] = (h10 + h11 + h01) / 3.0;
        }
    }
    let start = walk.triangle_at(0.0, 0.0);
    walk.reached[start] = true;
    let mut queue = std::collections::VecDeque::from([start]);
    while let Some(tri) = queue.pop_front() {
        for next in walk.neighbours(tri) {
            if walk.reached[next] {
                continue;
            }
            // Onto a face, or off one: downhill only.
            if (walk.face[tri] || walk.face[next]) && walk.mid[next] > walk.mid[tri] {
                continue;
            }
            walk.reached[next] = true;
            queue.push_back(next);
        }
    }
    walk
}

/// Every way out of the zone the ground offers, as lines to read (none, on
/// the compiled ground). Two halves. The walk from the town (the slope rule
/// read over every triangle) must reach about half the plate and no part of
/// its outer rows. Then the real step holds that reading: from every walked
/// triangle that touches one the walk did not reach, walkers head for the
/// unreached ground and 45 degrees either side of it (the zigzag the slope
/// rule's face condition closes), each step as long as a hasted run's; none
/// may ever stand on ground the walk did not reach (a walker may press against
/// a face, which holds nobody).
fn ways_out(t: &Terrain) -> Vec<String> {
    // Selos' Melody at its full 1.65 on the 5 m/s run, one 20 Hz tick.
    const STEP: f32 = 0.42;
    const STEPS: usize = 160;
    let walk = walk_from_town(t);
    let gs = walk.gs;
    let mut out = Vec::new();

    let reached = walk.reached.iter().filter(|r| **r).count();
    let share = reached as f32 / walk.reached.len() as f32;
    if !(0.45..0.56).contains(&share) {
        out.push(format!(
            "a walk from the town reaches {:.1}% of the plate (the two basins are about half of it)",
            share * 100.0
        ));
    }
    let mut edge_cells = 0usize;
    for cz in 0..gs {
        for cx in 0..gs {
            let outer = cx < 3 || cz < 3 || cx >= gs - 3 || cz >= gs - 3;
            let tri = (cz * gs + cx) * 2;
            if outer && (walk.reached[tri] || walk.reached[tri + 1]) {
                edge_cells += 1;
            }
        }
    }
    if edge_cells > 0 {
        out.push(format!(
            "a walk from the town reaches {edge_cells} cells of the plate's outer rows"
        ));
    }

    let mut walkers = 0usize;
    let mut stood = 0usize;
    for tri in 0..walk.reached.len() {
        if !walk.reached[tri] || walk.face[tri] {
            continue;
        }
        let (x, z) = walk.centre(tri);
        let (mut ox, mut oz) = (0.0, 0.0);
        for n in walk.neighbours(tri) {
            if !walk.reached[n] {
                let (nx, nz) = walk.centre(n);
                ox += nx - x;
                oz += nz - z;
            }
        }
        let len = (ox * ox + oz * oz).sqrt();
        if len < 1e-3 {
            continue;
        }
        let (ox, oz) = (ox / len, oz / len);
        for turn in [-45f32, 0.0, 45.0] {
            walkers += 1;
            let (sin, cos) = turn.to_radians().sin_cos();
            let (dx, dz) = ((ox * cos - oz * sin) * STEP, (ox * sin + oz * cos) * STEP);
            let mut p = t.ground_vec(Vec3f { x, y: 0.0, z });
            for _ in 0..STEPS {
                p = t.player_step(p, dx, dz).pos;
                let at = walk.triangle_at(p.x, p.z);
                if !walk.reached[at] && !walk.face[at] {
                    stood += 1;
                    if stood <= 8 {
                        out.push(format!(
                            "a walker from ({x:.0}, {z:.0}), {turn} degrees off outward, stood at \
                             ({:.1}, {:.1}, {:.1}), where no walk from the town reaches",
                            p.x, p.y, p.z
                        ));
                    }
                    break;
                }
            }
        }
    }
    if walkers < 3000 {
        out.push(format!(
            "only {walkers} walkers: the zone's edge is longer than that"
        ));
    }
    out
}

/// The walkable world is closed: the mountains stand outside its edge (the
/// client's `data/zone_layout.gd` BASINS; `tools/author_terrain.gd` raises
/// them), their foot a face all the way round, so no client walks or climbs
/// out of the zone or off the plate.
#[test]
fn nobody_walks_out_of_the_zone() {
    let found = ways_out(compiled());
    assert!(found.is_empty(), "ways out of the zone: {found:#?}");
}

/// Nor jumps out (docs/design/standing_on_scenery.md, the exploit ledger's
/// third row). The server takes a jump (1.2 m up) from any footing, and the
/// zone's standable tops are more footing: the same walkers as above, through
/// the real movement step on the compiled ground with the compiled obstacles
/// standing on it, jumping every time they land, never stand on ground no walk
/// from the town reaches. The mountains' foot rises 30 m in its first 10 m, so
/// a jump tops none of it.
#[test]
fn nobody_jumps_out_of_the_zone() {
    use crate::world::connection::PerConnection;
    use crate::world::obstacles::{Span, BODY_RADIUS, P2};
    use crate::world::tick::run_body_step;
    use std::time::Instant;
    const TICKS: u32 = 120;
    // The most triangles of unreached floor a jump may get a body onto.
    const LEDGE_MOST: usize = 8;
    let t = compiled()
        .clone()
        .with_obstacles(std::sync::Arc::clone(crate::world::obstacles::compiled()));
    let walk = walk_from_town(&t);
    let mut server = renet::RenetServer::new(crate::world::connection_config());
    server.add_connection(1);
    let dt = crate::world::TICK_DT.as_secs_f32();
    let began = Instant::now();
    let (mut walkers, mut jumps, mut ledges) = (0usize, 0usize, 0usize);
    let mut out = Vec::new();
    for tri in 0..walk.reached.len() {
        if !walk.reached[tri] || walk.face[tri] {
            continue;
        }
        let (x, z) = walk.centre(tri);
        let (mut ox, mut oz) = (0.0, 0.0);
        for n in walk.neighbours(tri) {
            if !walk.reached[n] {
                let (nx, nz) = walk.centre(n);
                ox += nx - x;
                oz += nz - z;
            }
        }
        let len = (ox * ox + oz * oz).sqrt();
        if len < 1e-3 {
            continue;
        }
        let (ox, oz) = (ox / len, oz / len);
        // From free ground only: a triangle's middle can lie inside a crag at
        // the mountains' foot, and a body put out of one is put on the
        // nearest free floor, which there can be past the face.
        let start = t.ground_vec(Vec3f { x, y: 0.0, z });
        if !t
            .obstacles()
            .is_free_at(P2::of(start), BODY_RADIUS, Span::on_foot(start.y))
        {
            continue;
        }
        for turn in [-45f32, 0.0, 45.0] {
            walkers += 1;
            let (sin, cos) = turn.to_radians().sin_cos();
            let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), began);
            conn.ready = true;
            conn.in_world = true;
            conn.max_hp = 1.0e9;
            conn.hp = 1.0e9;
            conn.pos = start;
            conn.latest_direction = Vec3f {
                x: ox * cos - oz * sin,
                y: 0.0,
                z: ox * sin + oz * cos,
            };
            for n in 0..TICKS {
                let now = began + crate::world::TICK_DT * n;
                conn.last_move_received = Some(now);
                conn.jump_wanted = true;
                let was_up = conn.vertical.airborne;
                run_body_step(&mut server, 1, &mut conn, &t, now, dt);
                if conn.vertical.airborne && !was_up {
                    jumps += 1;
                }
                if conn.vertical.airborne || conn.swimming {
                    continue;
                }
                let at = walk.triangle_at(conn.pos.x, conn.pos.z);
                if walk.reached[at] || walk.face[at] {
                    continue;
                }
                // Ground no walk reaches. A ledge in the hills a jump gets onto
                // (a floor triangle or two closed in by faces) is a perch like
                // any other, which the evade rule covers; what must not be
                // reached is ground that leads on: unreached floor that runs to
                // the plate's outer rows or spreads wide (the mountains' flanks
                // outside the walkable edge).
                let (size, outer) = unreached_floor_from(&walk, at);
                if outer || size > LEDGE_MOST {
                    if out.len() < 8 {
                        out.push(format!(
                            "a jumper from ({x:.0}, {z:.0}), {turn} degrees off outward, stood at \
                             ({:.1}, {:.1}, {:.1}) on unreached ground of {size} triangles \
                             (to the outer rows: {outer})",
                            conn.pos.x, conn.pos.y, conn.pos.z
                        ));
                    }
                    break;
                }
                ledges += 1;
            }
        }
    }
    assert!(walkers > 3000, "only {walkers} jumpers");
    assert!(jumps > walkers, "the jumpers hardly jumped ({jumps} jumps)");
    assert!(out.is_empty(), "ways out of the zone by a jump: {out:#?}");
    // Ledges are allowed, but a jump onto one should stay rare: many would
    // mean the hills' faces stopped being faces.
    assert!(
        ledges < 200,
        "{ledges} jumper ticks stood on ledges no walk reaches"
    );
}

/// How many triangles of unreached floor join the one at `start` (across
/// shared edges, faces and reached ground left out), and whether any of them
/// lies in the plate's three outer rows.
fn unreached_floor_from(walk: &Walk, start: usize) -> (usize, bool) {
    let mut seen = vec![false; walk.reached.len()];
    let mut stack = vec![start];
    seen[start] = true;
    let (mut size, mut outer) = (0usize, false);
    while let Some(k) = stack.pop() {
        size += 1;
        let (cx, cz) = ((k / 2) % walk.gs, (k / 2) / walk.gs);
        if cx < 3 || cz < 3 || cx >= walk.gs - 3 || cz >= walk.gs - 3 {
            outer = true;
        }
        for n in walk.neighbours(k) {
            if !seen[n] && !walk.reached[n] && !walk.face[n] {
                seen[n] = true;
                stack.push(n);
            }
        }
    }
    (size, outer)
}

/// The test above reads a real hole: the same ground with a level corridor cut
/// through the mountains behind the east door, out to the plate's edge.
#[test]
fn a_gap_in_the_mountains_is_a_way_out() {
    let t = compiled();
    let gs = t.grid_size();
    let cell = t.cell_size();
    let half = gs as f32 * cell * 0.5;
    let floor = t.ground(1880.0, 900.0);
    let mut heights = Vec::with_capacity((gs + 1) * (gs + 1));
    for iz in 0..=gs {
        for ix in 0..=gs {
            let (x, z) = (-half + ix as f32 * cell, -half + iz as f32 * cell);
            let h = t.mesh_height(x, z).expect("a grid vertex is on the mesh");
            let in_corridor = x >= 1880.0 && (870.0..=930.0).contains(&z);
            heights.push(if in_corridor { floor } else { h });
        }
    }
    let holed = Terrain::from_heights(gs, cell, [0.0, 0.0, 0.0], t.floor_y(), heights)
        .expect("the same grid with other heights");
    let found = ways_out(&holed);
    assert!(
        found.iter().any(|line| line.contains("outer rows")),
        "a corridor to the plate's edge went unseen: {found:#?}"
    );
}

/// Nobody steps off the plate. The mountains at its edge are reached by a GM's
/// flight alone, and past the mesh the ground is the floor: before the hold
/// (`Terrain::hold_to_plate`) a step out from the edge was an ordinary step
/// downhill, the fall from the mountains' height took every hit point, and the
/// corpse lay on ground that is no part of the map (a GM's did, 2026-11-30).
/// From points all round the edge, on it and a little inside it, walkers head
/// straight out and 45 degrees either side with the real step; every one stays
/// on the plate with the mesh under its feet.
#[test]
fn nobody_steps_off_the_plate() {
    const STEP: f32 = 0.42;
    let t = compiled();
    let half = t.grid_size() as f32 * t.cell_size() * 0.5;
    let mut walkers = 0usize;
    let mut bad = Vec::new();
    let mut along = -half;
    while along <= half {
        for (x, z, ox, oz) in [
            (half, along, 1.0f32, 0.0f32),
            (-half, along, -1.0, 0.0),
            (along, half, 0.0, 1.0),
            (along, -half, 0.0, -1.0),
        ] {
            for inset in [0.0f32, 0.3, 3.0] {
                for turn in [-45f32, 0.0, 45.0] {
                    walkers += 1;
                    let (sin, cos) = turn.to_radians().sin_cos();
                    let (dx, dz) = ((ox * cos - oz * sin) * STEP, (ox * sin + oz * cos) * STEP);
                    let start = t.ground_vec(Vec3f {
                        x: x - ox * inset,
                        y: 0.0,
                        z: z - oz * inset,
                    });
                    let mut p = start;
                    for _ in 0..40 {
                        p = t.player_step(p, dx, dz).pos;
                        if !t.on_plate(p.x, p.z) || t.mesh_height(p.x, p.z) != Some(p.y) {
                            if bad.len() < 8 {
                                bad.push(format!(
                                    "a walker from ({:.1}, {:.1}), {turn} degrees off outward, \
                                     stood at ({:.2}, {:.2}, {:.2})",
                                    start.x, start.z, p.x, p.y, p.z
                                ));
                            }
                            break;
                        }
                    }
                }
            }
        }
        along += 37.0;
    }
    assert!(walkers > 3000, "only {walkers} walkers round the edge");
    assert!(bad.is_empty(), "steps off the plate: {bad:#?}");
}

/// Nobody is put out of the zone (`Obstacles::place`, `Terrain::walks_to`). A
/// body put inside a solid near the zone's edge (the crags at the mountains'
/// foot) is put on free floor beside it; the nearest such floor can be the top
/// of the foot's cliff, outside the zone, and on 2026-12-10 it was, for 41 of
/// 237,947 bodies put inside solids on walkable ground. Every walk solid within
/// 20 m of ground the walk from the town does not reach: a body put at its
/// middle and at points just inside its corners, on ground the walk reaches,
/// must be put on ground the walk reaches.
#[test]
fn nobody_is_put_out_of_the_zone() {
    use crate::world::obstacles::{FLAG_WALK, P2};
    let t = compiled()
        .clone()
        .with_obstacles(std::sync::Arc::clone(crate::world::obstacles::compiled()));
    let walk = walk_from_town(&t);
    let obs = t.obstacles();
    let near_the_edge = |q: P2| {
        (0..8).any(|k| {
            let a = k as f32 * std::f32::consts::FRAC_PI_4;
            !walk.reached[walk.triangle_at(q.x + 20.0 * a.cos(), q.z + 20.0 * a.sin())]
        })
    };
    let (mut tried, mut out) = (0usize, Vec::new());
    for i in 0..obs.len() {
        let Some(p) = obs.prism(i) else { continue };
        if p.flags & FLAG_WALK == 0 {
            continue;
        }
        let n = p.corners.len() as f32;
        let mid = P2::new(
            p.corners.iter().map(|c| c.x).sum::<f32>() / n,
            p.corners.iter().map(|c| c.z).sum::<f32>() / n,
        );
        if !near_the_edge(mid) {
            continue;
        }
        let inner = p
            .corners
            .iter()
            .map(|c| P2::new(mid.x + (c.x - mid.x) * 0.8, mid.z + (c.z - mid.z) * 0.8));
        for q in std::iter::once(mid).chain(inner) {
            if !walk.reached[walk.triangle_at(q.x, q.z)] {
                continue;
            }
            tried += 1;
            let asked = t.ground_vec(Vec3f {
                x: q.x,
                y: 0.0,
                z: q.z,
            });
            let put = obs.place(&t, asked);
            if !walk.reached[walk.triangle_at(put.x, put.z)] {
                out.push(format!(
                    "put at ({:.1}, {:.1}, {:.1}), set at ({:.1}, {:.1}, {:.1})",
                    asked.x, asked.y, asked.z, put.x, put.y, put.z
                ));
            }
        }
    }
    assert!(tried > 1000, "only {tried} placements near the zone's edge");
    assert!(out.is_empty(), "bodies put out of the zone: {out:#?}");
}
