//! The zone's compiled ground held to the content that stands on it (the first
//! hills, `first_hills_plan.md` in the client repo): every camp spawn and NPC
//! on a floor, the town flat on its terraces, and the zone closed: the mountains outside the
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

/// The heights of Coldrun's three terraces (the client's
/// data/terrain_features.toml `[[terrace]]`s): the quay, the market and the
/// upper town. Every NPC stands on one of them.
const COLDRUN_LEVELS: [f32; 3] = [2.5, super::ARRIVAL_LEVEL, 15.0];

#[test]
fn every_npc_stands_on_flat_ground() {
    let t = compiled();
    for n in npcs::all() {
        let (x, z) = (n.pos[0], n.pos[2]);
        assert_eq!(
            t.gradient(x, z),
            (0.0, 0.0),
            "{} stands on {:.1} deg",
            n.name,
            slope_deg(t, x, z)
        );
        assert!(
            COLDRUN_LEVELS.contains(&t.ground(x, z)),
            "{} is on none of Coldrun's terraces ({:.2} m)",
            n.name,
            t.ground(x, z)
        );
    }
}

/// Every arrival point (where a port lands) is flat within a body's reach of
/// it; Coldrun's, the starter spawn, on the market's level.
#[test]
fn every_arrival_is_flat() {
    let t = compiled();
    let flat_round = |c: Vec3f, radius: f32, level: f32, what: &str| {
        let r = radius.ceil() as i32;
        for dx in -r..=r {
            for dz in -r..=r {
                let (x, z) = (c.x + dx as f32, c.z + dz as f32);
                if ((dx * dx + dz * dz) as f32).sqrt() > radius {
                    continue;
                }
                assert_eq!(t.ground(x, z), level, "{what} is not flat at ({x}, {z})");
                assert_eq!(t.gradient(x, z), (0.0, 0.0), "{what} slopes at ({x}, {z})");
            }
        }
    };
    for area in safe_areas::areas() {
        let a = area.arrival();
        flat_round(
            a,
            3.0,
            t.ground(a.x, a.z),
            &format!("{}'s arrival", area.name),
        );
    }
    assert_eq!(
        t.ground(super::STARTER_SPAWN.x, super::STARTER_SPAWN.z),
        super::ARRIVAL_LEVEL,
        "the starter spawn is not on Coldrun's market"
    );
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
    // From the market of Coldrun, or from the middle of a test's small plate.
    let town = if half > 1000.0 {
        super::STARTER_SPAWN
    } else {
        Vec3f {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        }
    };
    let start = walk.triangle_at(town.x, town.z);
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
    // The valley is a little over half the plate and the Sundered Bay (swum,
    // so reached) about a tenth more.
    if !(0.55..0.70).contains(&share) {
        out.push(format!(
            "a walk from the town reaches {:.1}% of the plate (the valley and the bay are about 64% of it)",
            share * 100.0
        ));
    }
    // The sea reaches the plate's edge on purpose: an outer cell reached in
    // the open sea at swimming depth is held by the plate's hold
    // (`nobody_swims_off_the_plate`). Any other is a way out.
    let half = gs as f32 * walk.cell * 0.5;
    let mut edge_cells = 0usize;
    let mut by_sea = 0usize;
    for cz in 0..gs {
        for cx in 0..gs {
            let outer = cx < 3 || cz < 3 || cx >= gs - 3 || cz >= gs - 3;
            let tri = (cz * gs + cx) * 2;
            if outer && (walk.reached[tri] || walk.reached[tri + 1]) {
                let (x, z) = (
                    -half + (cx as f32 + 0.5) * walk.cell,
                    -half + (cz as f32 + 0.5) * walk.cell,
                );
                if t.waters().in_open_sea(x, z) && t.float_height(x, z).is_some() {
                    by_sea += 1;
                } else {
                    edge_cells += 1;
                }
            }
        }
    }
    if edge_cells > 0 {
        out.push(format!(
            "a walk from the town reaches {edge_cells} cells of the plate's outer rows \
             on land or short of the open sea"
        ));
    }
    if by_sea == 0 && !t.waters().seas().is_empty() {
        out.push(
            "the sea reaches no cell of the plate's outer rows: is the bay at the edge?".into(),
        );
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
        .with_obstacles(crate::world::obstacles::compiled_doors_open());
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

/// Every way out of the zone a climb over the scenery offers, as lines to read
/// (none, on the compiled ground and scenery). Since 2026-12-11 every solid
/// that stands in a body's way is stood on (the client repo's
/// `zone_obstacle_bake.gd`): a body climbs from a crate to a wall to a roof,
/// from one rock to the next, and a chain of tops is a road the jumpers of
/// `nobody_jumps_out_of_the_zone`, who leave from the ground, never walk.
///
/// This reads every chain a jump could make, generously: onto a top from
/// floor the walk reaches (no more than a jump's lift below the top), from a
/// top onto another, and from a top down onto any floor; a jump rises by its
/// whole lift and carries as far as a hasted run over its airtime (further
/// when it drops), edge to edge with a body's width either side. Floor a climb
/// reaches that the walk did not is a ledge at most, as for the jumpers, and a
/// climb carries on from it; none may lead to the plate's outer rows or spread
/// wide.
fn ways_up(t: &Terrain) -> (Vec<String>, usize) {
    use super::obstacles::{Prism, BODY_RADIUS, FLAG_STAND, P2};
    use std::collections::{HashMap, VecDeque};
    // The most triangles of unreached floor a climb may get a body onto.
    const LEDGE_MOST: usize = 8;
    // Selos' Melody at its full 1.65 on the 5 m/s run.
    const SPEED: f32 = 5.0 * 1.65;
    // The tops are found through a grid of this size, in metres.
    const GRID: f32 = 8.0;
    let lift = fall::JUMP_LIFT;
    // How far a jump carries a body, edge to edge, from feet at `from` to feet
    // at `to` (no higher than `from + lift`).
    let carry = |from: f32, to: f32| -> f32 {
        let drop = (from - to).max(-lift);
        let v = fall::JUMP_SPEED;
        let time = (v + (v * v + 2.0 * fall::GRAVITY * drop).max(0.0).sqrt()) / fall::GRAVITY;
        SPEED * time + 2.0 * BODY_RADIUS
    };
    let o = t.obstacles();
    let tops: Vec<Prism> = (0..o.len())
        .map(|i| o.prism(i).expect("every index under len is a prism"))
        .collect();
    let boxes: Vec<(P2, P2)> = tops
        .iter()
        .map(|p| {
            p.corners.iter().fold(
                (P2::new(f32::MAX, f32::MAX), P2::new(f32::MIN, f32::MIN)),
                |(lo, hi), c| {
                    (
                        P2::new(lo.x.min(c.x), lo.z.min(c.z)),
                        P2::new(hi.x.max(c.x), hi.z.max(c.z)),
                    )
                },
            )
        })
        .collect();
    let cell_of = |v: f32| (v / GRID).floor() as i32;
    let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    for (i, p) in tops.iter().enumerate() {
        if p.flags & FLAG_STAND == 0 {
            continue;
        }
        let (lo, hi) = boxes[i];
        for cz in cell_of(lo.z)..=cell_of(hi.z) {
            for cx in cell_of(lo.x)..=cell_of(hi.x) {
                grid.entry((cx, cz)).or_default().push(i);
            }
        }
    }
    let tops_near = |lo: P2, hi: P2| -> Vec<usize> {
        let mut out = Vec::new();
        for cz in cell_of(lo.z)..=cell_of(hi.z) {
            for cx in cell_of(lo.x)..=cell_of(hi.x) {
                if let Some(held) = grid.get(&(cx, cz)) {
                    out.extend_from_slice(held);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    };

    let walk = walk_from_town(t);
    let gs = walk.gs;
    // A triangle's corners in the world, at the walk's own heights (a vertex
    // under swimming depth at the floating height: a swimmer climbs out too).
    let vertex = |ix: usize, iz: usize| -> (P2, f32) {
        let (x, z) = (
            -walk.half + ix as f32 * walk.cell,
            -walk.half + iz as f32 * walk.cell,
        );
        let ground = t.mesh_height(x, z).expect("a grid vertex is on the mesh");
        (
            P2::new(x, z),
            t.float_height(x, z).unwrap_or(ground).max(ground),
        )
    };
    let triangle = |tri: usize| -> [(P2, f32); 3] {
        let (cell, which) = (tri / 2, tri % 2);
        let (cx, cz) = (cell % gs, cell / gs);
        corners(which).map(|(dx, dz)| vertex(cx + dx as usize, cz + dz as usize))
    };
    // Floor a body stands on: the walk's, then any ledge a climb reaches.
    let mut floor: Vec<bool> = (0..walk.reached.len())
        .map(|k| walk.reached[k] && !walk.face[k])
        .collect();
    // The highest floor in each terrain cell, for finding the floor a top is
    // jumped onto from.
    let mut cell_high: Vec<f32> = vec![f32::NEG_INFINITY; gs * gs];
    for k in 0..floor.len() {
        if floor[k] {
            let h = triangle(k)
                .iter()
                .fold(f32::NEG_INFINITY, |m, v| m.max(v.1));
            cell_high[k / 2] = cell_high[k / 2].max(h);
        }
    }
    let cell_rect = |c: usize| -> (P2, P2) {
        let (cx, cz) = ((c % gs) as f32, (c / gs) as f32);
        (
            P2::new(-walk.half + cx * walk.cell, -walk.half + cz * walk.cell),
            P2::new(
                -walk.half + (cx + 1.0) * walk.cell,
                -walk.half + (cz + 1.0) * walk.cell,
            ),
        )
    };
    let cell_index = |v: f32| (((v + walk.half) / walk.cell).floor().max(0.0) as usize).min(gs - 1);

    let mut reached = vec![false; tops.len()];
    let mut queue: VecDeque<usize> = VecDeque::new();
    let mut out = Vec::new();
    // Whether a top is jumped onto from floor in the cells round it: up from
    // floor at most a lift below, or down from floor up to 60 m above.
    let from_floor = |i: usize, cell_high: &[f32]| -> bool {
        let top = tops[i].top;
        let reach = carry(top + 60.0, top);
        let (lo, hi) = boxes[i];
        for cz in cell_index(lo.z - reach)..=cell_index(hi.z + reach) {
            for cx in cell_index(lo.x - reach)..=cell_index(hi.x + reach) {
                let c = cz * gs + cx;
                let high = cell_high[c];
                if high < top - lift {
                    continue;
                }
                let (a, b) = cell_rect(c);
                let rect = [a, P2::new(b.x, a.z), b, P2::new(a.x, b.z)];
                if outline_gap(&rect, &tops[i].corners) <= carry(high, top) {
                    return true;
                }
            }
        }
        false
    };
    for i in 0..tops.len() {
        if tops[i].flags & FLAG_STAND != 0 && from_floor(i, &cell_high) {
            reached[i] = true;
            queue.push_back(i);
        }
    }
    while let Some(a) = queue.pop_front() {
        let top = tops[a].top;
        let (lo, hi) = boxes[a];
        // The furthest a jump from this top carries: down to the floor of
        // the plate under it, which bounds every drop here.
        let reach = carry(top, t.floor_y().min(top - 50.0));
        // Onto other tops.
        for b in tops_near(
            P2::new(lo.x - reach, lo.z - reach),
            P2::new(hi.x + reach, hi.z + reach),
        ) {
            if reached[b] || tops[b].top > top + lift {
                continue;
            }
            if outline_gap(&tops[a].corners, &tops[b].corners) <= carry(top, tops[b].top) {
                reached[b] = true;
                queue.push_back(b);
            }
        }
        // Down (or up) onto floor.
        for cz in cell_index(lo.z - reach)..=cell_index(hi.z + reach) {
            for cx in cell_index(lo.x - reach)..=cell_index(hi.x + reach) {
                for which in 0..2 {
                    let k = (cz * gs + cx) * 2 + which;
                    if floor[k] || walk.face[k] {
                        continue;
                    }
                    let corners3 = triangle(k);
                    let lowest = corners3.iter().fold(f32::INFINITY, |m, v| m.min(v.1));
                    if lowest > top + lift {
                        continue;
                    }
                    let pts: Vec<P2> = corners3.iter().map(|v| v.0).collect();
                    if outline_gap(&pts, &tops[a].corners) > carry(top, lowest) {
                        continue;
                    }
                    let (size, outer) = unreached_floor_from(&walk, k);
                    if outer || size > LEDGE_MOST {
                        if out.len() < 8 {
                            out.push(format!(
                                "a climber on the top at {:.2} m round ({:.1}, {:.1}) reaches \
                                 unreached ground of {size} triangles (to the outer rows: {outer})",
                                top, lo.x, lo.z
                            ));
                        }
                        continue;
                    }
                    // A ledge: its floor is stood on now, and a climb goes on
                    // from it.
                    let mut ledge = vec![k];
                    let mut seen = vec![k];
                    while let Some(n) = ledge.pop() {
                        floor[n] = true;
                        let h = triangle(n)
                            .iter()
                            .fold(f32::NEG_INFINITY, |m, v| m.max(v.1));
                        cell_high[n / 2] = cell_high[n / 2].max(h);
                        for m in walk.neighbours(n) {
                            if !floor[m] && !walk.face[m] && !walk.reached[m] && !seen.contains(&m)
                            {
                                seen.push(m);
                                ledge.push(m);
                            }
                        }
                    }
                    for &n in &seen {
                        let (x, z) = walk.centre(n);
                        let r = walk.cell + carry(lift + 50.0, 0.0);
                        for b in tops_near(P2::new(x - r, z - r), P2::new(x + r, z + r)) {
                            if !reached[b] && from_floor(b, &cell_high) {
                                reached[b] = true;
                                queue.push_back(b);
                            }
                        }
                    }
                }
            }
        }
    }
    (out, reached.iter().filter(|&&r| r).count())
}

/// The least distance between two convex outlines, 0 where they overlap.
fn outline_gap(a: &[super::obstacles::P2], b: &[super::obstacles::P2]) -> f32 {
    use super::obstacles::P2;
    fn inside(poly: &[P2], q: P2) -> bool {
        // Either winding: inside when q is on the same side of every edge.
        let (mut pos, mut neg) = (false, false);
        for k in 0..poly.len() {
            let (p, c) = (poly[k], poly[(k + 1) % poly.len()]);
            let cross = (c.x - p.x) * (q.z - p.z) - (c.z - p.z) * (q.x - p.x);
            pos |= cross > 0.0;
            neg |= cross < 0.0;
        }
        !(pos && neg)
    }
    fn seg_dist(p: P2, a: P2, b: P2) -> f32 {
        let (ex, ez) = (b.x - a.x, b.z - a.z);
        let len2 = ex * ex + ez * ez;
        let s = if len2 > 0.0 {
            (((p.x - a.x) * ex + (p.z - a.z) * ez) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (dx, dz) = (a.x + ex * s - p.x, a.z + ez * s - p.z);
        (dx * dx + dz * dz).sqrt()
    }
    fn cross_sign(o: P2, a: P2, b: P2) -> f32 {
        (a.x - o.x) * (b.z - o.z) - (a.z - o.z) * (b.x - o.x)
    }
    if a.iter().any(|&c| inside(b, c)) || b.iter().any(|&c| inside(a, c)) {
        return 0.0;
    }
    let mut best = f32::INFINITY;
    for i in 0..a.len() {
        let (a0, a1) = (a[i], a[(i + 1) % a.len()]);
        for j in 0..b.len() {
            let (b0, b1) = (b[j], b[(j + 1) % b.len()]);
            if cross_sign(a0, a1, b0) * cross_sign(a0, a1, b1) < 0.0
                && cross_sign(b0, b1, a0) * cross_sign(b0, b1, a1) < 0.0
            {
                return 0.0;
            }
            best = best
                .min(seg_dist(a0, b0, b1))
                .min(seg_dist(a1, b0, b1))
                .min(seg_dist(b0, a0, a1))
                .min(seg_dist(b1, a0, a1));
        }
    }
    best
}

/// Nobody climbs out of the zone over its scenery (`ways_up`), every door open.
#[test]
fn nobody_climbs_out_of_the_zone() {
    let t = compiled()
        .clone()
        .with_obstacles(crate::world::obstacles::compiled_doors_open());
    let (found, reached) = ways_up(&t);
    assert!(
        found.is_empty(),
        "ways out of the zone by a climb: {found:#?}"
    );
    // The proof reads real chains: most of the zone's tops stand within a
    // jump of walked ground (a crate, a boulder, a wall's foot).
    let stand = (0..t.obstacles().len())
        .filter(|&i| {
            t.obstacles()
                .prism(i)
                .is_some_and(|p| p.flags & crate::world::obstacles::FLAG_STAND != 0)
        })
        .count();
    eprintln!("{reached} of {stand} standable tops reached by a climb");
    assert!(
        reached * 4 > stand,
        "only {reached} of {stand} tops reached"
    );
}

/// The climb above reads a real way out: a basin walled by a cliff with open
/// ground behind it to the plate's edge, and a stair of crates up the cliff.
/// Stopped short of the top, the same stair leads nowhere.
#[test]
fn a_stair_up_a_cliff_is_a_way_out() {
    use super::obstacles::{Obstacles, Prism, FLAG_STAND};
    const GS: usize = 40;
    const CELL: f32 = 10.0;
    let half = GS as f32 * CELL * 0.5;
    // The basin: flat at 0 within 100 m of the middle; past it a 30 m step
    // (a face, rising 30 m in a cell) onto flat ground running to the edge.
    let mut heights = Vec::with_capacity((GS + 1) * (GS + 1));
    for iz in 0..=GS {
        for ix in 0..=GS {
            let (x, z) = (-half + ix as f32 * CELL, -half + iz as f32 * CELL);
            heights.push(if x.abs().max(z.abs()) > 105.0 {
                30.0
            } else {
                0.0
            });
        }
    }
    let ground = Terrain::from_heights(GS, CELL, [0.0, 0.0, 0.0], 0.0, heights).expect("a grid");
    let stair = |steps: usize| -> Terrain {
        let prisms: Vec<Prism> = (0..steps)
            .map(|k| {
                let x = 66.0 + 1.3 * k as f32;
                let mut p = Prism::rect(x, -0.5, x + 1.0, 0.5, 0.0, 1.0 + k as f32);
                p.flags |= FLAG_STAND;
                p
            })
            .collect();
        let obstacles = Obstacles::from_prisms(&prisms).expect("the stair");
        ground
            .clone()
            .with_obstacles(std::sync::Arc::new(obstacles))
    };
    assert!(
        ways_up(&ground).0.is_empty(),
        "the bare basin has a way out"
    );
    let (short, reached) = ways_up(&stair(15));
    assert!(short.is_empty(), "a stair to 15 m leads out");
    assert_eq!(reached, 15, "every step of the stair is climbed");
    let (found, _) = ways_up(&stair(30));
    assert!(
        found.iter().any(|line| line.contains("outer rows: true")),
        "a stair up the cliff went unseen: {found:#?}"
    );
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
        .expect("the same grid with other heights")
        .with_waters(std::sync::Arc::new(t.waters().clone()));
    assert!(
        ways_out(&with_compiled_waters(t, grid_heights(t))).is_empty(),
        "the unholed ground already has a way out"
    );
    let found = ways_out(&holed);
    assert!(
        found.iter().any(|line| line.contains("outer rows")),
        "a corridor to the plate's edge went unseen: {found:#?}"
    );
}

/// Every grid vertex's height, row-major by z then x.
fn grid_heights(t: &Terrain) -> Vec<f32> {
    let gs = t.grid_size();
    let half = gs as f32 * t.cell_size() * 0.5;
    let mut out = Vec::with_capacity((gs + 1) * (gs + 1));
    for iz in 0..=gs {
        for ix in 0..=gs {
            let (x, z) = (
                -half + ix as f32 * t.cell_size(),
                -half + iz as f32 * t.cell_size(),
            );
            out.push(t.mesh_height(x, z).expect("a grid vertex is on the mesh"));
        }
    }
    out
}

/// The compiled ground's grid with `heights`, and the compiled waters on it
/// (a ground built from heights alone has none, and the Sundered Bay's bed
/// would read as dry land to the plate's edge).
fn with_compiled_waters(t: &Terrain, heights: Vec<f32>) -> Terrain {
    Terrain::from_heights(
        t.grid_size(),
        t.cell_size(),
        [0.0, 0.0, 0.0],
        t.floor_y(),
        heights,
    )
    .expect("the same grid with other heights")
    .with_waters(std::sync::Arc::new(t.waters().clone()))
}

/// The sea opens the mountains only where the bay meets the plate's edge: a
/// way round a headland on land is still a way out. The compiled ground with a
/// level shelf at 2 m cut through the western headland from the bay's shore
/// (map about (-1780, -910)) to the plate's west edge, where the sea does not
/// reach the edge: the proof must see it.
#[test]
fn a_way_round_the_western_headland_is_a_way_out() {
    let t = compiled();
    let gs = t.grid_size();
    let cell = t.cell_size();
    let half = gs as f32 * cell * 0.5;
    let mut heights = Vec::with_capacity((gs + 1) * (gs + 1));
    for iz in 0..=gs {
        for ix in 0..=gs {
            let (x, z) = (-half + ix as f32 * cell, -half + iz as f32 * cell);
            let h = t.mesh_height(x, z).expect("a grid vertex is on the mesh");
            // World z is map -z: map z -880 to -940 is world z 880 to 940.
            let in_shelf = x <= -1770.0 && (880.0..=940.0).contains(&z);
            heights.push(if in_shelf { 2.0 } else { h });
        }
    }
    let found = ways_out(&with_compiled_waters(t, heights));
    assert!(
        found.iter().any(|line| line.contains("outer rows")),
        "a way round the headland to the plate's edge went unseen: {found:#?}"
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
        .with_obstacles(crate::world::obstacles::compiled_doors_open());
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

/// Nobody the placement puts down stays inside a solid (`Obstacles::place_player`,
/// and the movement step's `way_out` after it). A body put at the middle of every
/// walk solid on ground the walk from the town reaches, at the ground, at the
/// solid's foot and a metre under its top (a character saved before the scenery
/// changed, a flight ended in a rock or a wall), and then left to the real
/// movement step with no key held: within forty ticks it is free of every
/// solid, and a way out is looked for once at most, never again from where it
/// stands. `PD_ZONE_PLACEMENTS=all cargo test a_body_put_in_any_solid` tries the
/// points just inside every corner as well: 1,042,578 placements, half a minute
/// on fourteen threads; none stuck and 244 looked for once (2026-12-24).
#[test]
fn a_body_put_in_any_solid_comes_free_and_is_looked_for_once() {
    use crate::world::connection::PerConnection;
    use crate::world::obstacles::{ways_out_looked_for, Span, BODY_RADIUS, FLAG_WALK, P2};
    use crate::world::tick::run_body_step;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;
    const TICKS: u32 = 40;
    let corners_too = std::env::var("PD_ZONE_PLACEMENTS").is_ok_and(|asked| asked == "all");
    let t = compiled()
        .clone()
        .with_obstacles(crate::world::obstacles::compiled_doors_open());
    let walk = walk_from_town(&t);
    let obs = t.obstacles();
    let dt = crate::world::TICK_DT.as_secs_f32();
    let began = Instant::now();
    let (tried, looked_for) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let bad = super::rooms_content::over_cores(obs.len(), |i| {
        let mut bad = Vec::new();
        let Some(p) = obs.prism(i).filter(|p| p.flags & FLAG_WALK != 0) else {
            return bad;
        };
        let n = p.corners.len() as f32;
        let mid = P2::new(
            p.corners.iter().map(|c| c.x).sum::<f32>() / n,
            p.corners.iter().map(|c| c.z).sum::<f32>() / n,
        );
        let inner = p
            .corners
            .iter()
            .filter(|_| corners_too)
            .map(|c| P2::new(mid.x + (c.x - mid.x) * 0.8, mid.z + (c.z - mid.z) * 0.8));
        let mut server = renet::RenetServer::new(crate::world::connection_config());
        server.add_connection(1);
        for q in std::iter::once(mid).chain(inner) {
            if !walk.reached[walk.triangle_at(q.x, q.z)] {
                continue;
            }
            for y in [t.ground(q.x, q.z), p.base, p.top - 1.0] {
                tried.fetch_add(1, Ordering::Relaxed);
                let asked = Vec3f { x: q.x, y, z: q.z };
                let put = obs.place_player(&t, asked);
                let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), began);
                conn.ready = true;
                conn.in_world = true;
                (conn.max_hp, conn.hp) = (1.0e9, 1.0e9);
                conn.teleport_to(put);
                let mut looked = Vec::new();
                for tick in 0..TICKS {
                    let before = ways_out_looked_for();
                    let now = began + crate::world::TICK_DT * tick;
                    run_body_step(&mut server, 1, &mut conn, &t, now, dt);
                    if ways_out_looked_for() != before {
                        looked.push(tick);
                    }
                }
                looked_for.fetch_add(usize::from(!looked.is_empty()), Ordering::Relaxed);
                let end = conn.pos;
                let free = conn.vertical.airborne
                    || obs.is_free_at(P2::of(end), BODY_RADIUS, Span::on_foot(end.y));
                if !free || looked.len() > 1 {
                    bad.push(format!(
                        "put at ({:.2}, {:.2}, {:.2}), set at ({:.2}, {:.2}, {:.2}), after \
                         {TICKS} ticks at ({:.2}, {:.2}, {:.2}), {}; a way out looked for \
                         in ticks {looked:?}",
                        asked.x,
                        asked.y,
                        asked.z,
                        put.x,
                        put.y,
                        put.z,
                        end.x,
                        end.y,
                        end.z,
                        if free { "free" } else { "inside a solid" }
                    ));
                }
            }
        }
        bad
    });
    let (tried, looked_for) = (tried.into_inner(), looked_for.into_inner());
    println!("{tried} bodies put in solids; a way out looked for after it for {looked_for}");
    assert!(
        tried > 100_000,
        "only {tried} placements in the zone's solids"
    );
    assert!(
        bad.is_empty(),
        "{} bodies stuck or looked for twice: {:#?}",
        bad.len(),
        &bad[..bad.len().min(12)]
    );
}
