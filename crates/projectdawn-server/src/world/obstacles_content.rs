//! The zone's compiled obstacles held to the content that stands among them
//! (`docs/design/obstacle_collision.md`): the town's people, the arrival
//! points and every camp's spawns on free ground, Coldrun's four gates open
//! and its walls shut everywhere else, its people walked to from the arrival
//! point, and no pocket: no free ground a body
//! could be put on and never leave. The
//! client's exporter bakes the scenery; these hold it on the server side, so
//! a wall drawn across a gate, a tent pitched on a spawn or a fence closed
//! all the way round fails here before anyone meets it.

use super::connection::Vec3f;
use super::obstacles::{
    compiled, compiled_doors_open, Obstacles, Prism, Span, BODY_HEIGHT, BODY_RADIUS, CLIMB_WALK,
    ESCAPE_CELL, ESCAPE_NEED, ESCAPE_REACH, FLAG_DOOR, FLAG_STAND, FLAG_WALK, P2, STEP_UP,
};
use super::rooms_content::over_cores;
use super::{npcs, safe_areas, terrain, zones};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// How far a camp's spawn may be moved to stand clear of its own camp's
/// scenery (`Obstacles::clear_of` at spawn): past this the camp and its set
/// piece need moving apart.
const SPAWN_SHIFT_LIMIT: f32 = 6.0;
/// The pocket search's cell, metres: a passage narrower than a body plus this
/// reads as closed, so a squeeze that tight is refused as well.
const POCKET_CELL: f32 = 0.2;
/// Two solids nearer than a body is wide belong to one cluster: nothing
/// walks between them.
const BODY_WIDTH: f32 = 2.0 * BODY_RADIUS;

/// Coldrun's walls, world coordinates (`tools/blender/build_coldrun.py`,
/// client repo, where map y is -z): the west wall stands on x = `COLDRUN_WEST`,
/// the east on `COLDRUN_EAST`, the north along z = `COLDRUN_NORTH`; the town's
/// fourth side is the harbour, and the wall's two sea towers stand at
/// z = `COLDRUN_FRONT`. The gate and seal tests below walk the compiled walls,
/// which the client bakes from that script, so a wall moved there without
/// these fails here.
const COLDRUN_WEST: f32 = -905.0;
const COLDRUN_EAST: f32 = -735.0;
const COLDRUN_NORTH: f32 = 650.0;
const COLDRUN_FRONT: f32 = 800.0;
/// Coldrun's four gates: the name, the middle of the way through, and the
/// way out (a unit step on x or z).
const COLDRUN_GATES: [(&str, f32, f32, f32, f32); 4] = [
    ("the Shore Gate", -905.0, 782.0, -1.0, 0.0),
    ("the Water Gate", -735.0, 782.0, 1.0, 0.0),
    ("the Charter Gate", -735.0, 676.0, 1.0, 0.0),
    ("the Keep postern", -884.0, 650.0, 0.0, -1.0),
];
/// The plug the seal test puts in each gate: this far either side of the
/// gate's middle along the wall (the widest gap left in a wall for a gate is
/// 8.4 m, between gatehouse towers 3.4 m wide, so the plug ends inside them),
/// and this far in front of and behind the wall's line.
const GATE_PLUG_HALF: f32 = 6.0;
const GATE_PLUG_DEPTH: f32 = 4.0;
/// The seal test's cell, metres: a gap a body passes with less than this to
/// spare reads as shut.
const SEAL_CELL: f32 = 0.1;
/// How far outside a wall's line the seal test looks for a way out, and how
/// far past the line a body must get to count as out (the wall is 2.2 m
/// thick).
const SEAL_MARGIN: f32 = 12.0;
const SEAL_OUT: f32 = 3.0;

/// The solids that stand in a body's way, less the doors: a shut door is a way
/// through, since whoever is behind it can open it.
fn walk_prisms(o: &Obstacles) -> Vec<Prism> {
    (0..o.len())
        .filter_map(|i| o.prism(i))
        .filter(|p| p.flags & (FLAG_WALK | FLAG_DOOR) == FLAG_WALK)
        .collect()
}

fn bounds(p: &Prism) -> (f32, f32, f32, f32) {
    let mut b = (
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    );
    for c in &p.corners {
        b = (b.0.min(c.x), b.1.min(c.z), b.2.max(c.x), b.3.max(c.z));
    }
    b
}

/// How far a point is from a convex outline (0 inside it).
fn point_gap(p: &Prism, q: P2) -> f32 {
    let n = p.corners.len();
    let mut inside = true;
    let mut near = f32::INFINITY;
    for k in 0..n {
        let a = p.corners[k];
        let b = p.corners[(k + 1) % n];
        let (ex, ez) = (b.x - a.x, b.z - a.z);
        let len2 = ex * ex + ez * ez;
        if len2 <= 0.0 {
            continue;
        }
        if (q.x - a.x) * ez - (q.z - a.z) * ex > 0.0 {
            inside = false;
        }
        let t = (((q.x - a.x) * ex + (q.z - a.z) * ez) / len2).clamp(0.0, 1.0);
        let (dx, dz) = (q.x - (a.x + ex * t), q.z - (a.z + ez * t));
        near = near.min((dx * dx + dz * dz).sqrt());
    }
    if inside {
        0.0
    } else {
        near
    }
}

/// The gap between two convex outlines, near enough: the least distance from
/// a corner of either to the other (two outlines that cross without a corner
/// inside the other read as their corners' distance, which is small).
fn gap(a: &Prism, b: &Prism) -> f32 {
    let from_a = a.corners.iter().map(|c| point_gap(b, *c));
    let from_b = b.corners.iter().map(|c| point_gap(a, *c));
    from_a.chain(from_b).fold(f32::INFINITY, f32::min)
}

/// The walk prisms grouped into clusters nothing walks through: each
/// cluster's members' indices.
fn clusters(prisms: &[Prism]) -> Vec<Vec<usize>> {
    const CELL: f32 = 8.0;
    let cell = |v: f32| (v / CELL).floor() as i32;
    let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    for (i, p) in prisms.iter().enumerate() {
        let b = bounds(p);
        for cz in cell(b.1 - BODY_WIDTH)..=cell(b.3 + BODY_WIDTH) {
            for cx in cell(b.0 - BODY_WIDTH)..=cell(b.2 + BODY_WIDTH) {
                grid.entry((cx, cz)).or_default().push(i);
            }
        }
    }
    let mut parent: Vec<usize> = (0..prisms.len()).collect();
    fn find(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    for held in grid.values() {
        for (k, &i) in held.iter().enumerate() {
            for &j in &held[k + 1..] {
                let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                if ri != rj && gap(&prisms[i], &prisms[j]) < BODY_WIDTH {
                    parent[ri] = rj;
                }
            }
        }
    }
    let mut by_root: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..prisms.len() {
        let r = find(&mut parent, i);
        by_root.entry(r).or_default().push(i);
    }
    by_root.into_values().filter(|m| m.len() >= 2).collect()
}

/// Whether a solid stands in the way of a body on foot with its feet at
/// `feet`: `Obstacles::meets`, for a prism on its own. A lintel over a doorway
/// is walked under, and a low step is walked onto.
fn in_the_way(p: &Prism, feet: f32) -> bool {
    p.base < feet + BODY_HEIGHT && (p.flags & FLAG_STAND == 0 || p.top > feet + STEP_UP)
}

/// The pockets a cluster closes: each a set of free cells (where a body could
/// stand, on ground as high as `ground` says) from which no walk reaches the
/// window's edge. Returned as the middles of each pocket's cells.
fn pockets_of(prisms: &[Prism], members: &[usize], ground: &dyn Fn(P2) -> f32) -> Vec<Vec<P2>> {
    let mut b = (
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    );
    for &i in members {
        let pb = bounds(&prisms[i]);
        b = (b.0.min(pb.0), b.1.min(pb.1), b.2.max(pb.2), b.3.max(pb.3));
    }
    // A margin a body can walk round the whole cluster in.
    let margin = 2.0;
    let (x0, z0) = (b.0 - margin, b.1 - margin);
    let w = ((b.2 + margin - x0) / POCKET_CELL).ceil() as usize + 1;
    let h = ((b.3 + margin - z0) / POCKET_CELL).ceil() as usize + 1;
    let at =
        |cx: usize, cz: usize| P2::new(x0 + cx as f32 * POCKET_CELL, z0 + cz as f32 * POCKET_CELL);
    // Blocked: a body's centre there touches a solid. Marked prism by prism
    // over each one's own neighbourhood, not asked cell by cell.
    let mut blocked = vec![false; w * h];
    for p in prisms {
        let pb = bounds(p);
        if pb.2 < x0 - 1.0
            || pb.0 > x0 + w as f32 * POCKET_CELL + 1.0
            || pb.3 < z0 - 1.0
            || pb.1 > z0 + h as f32 * POCKET_CELL + 1.0
        {
            continue;
        }
        let lo_x = (((pb.0 - BODY_RADIUS - x0) / POCKET_CELL).floor().max(0.0)) as usize;
        let lo_z = (((pb.1 - BODY_RADIUS - z0) / POCKET_CELL).floor().max(0.0)) as usize;
        let hi_x =
            ((((pb.2 + BODY_RADIUS - x0) / POCKET_CELL).ceil()).max(0.0) as usize).min(w - 1);
        let hi_z =
            ((((pb.3 + BODY_RADIUS - z0) / POCKET_CELL).ceil()).max(0.0) as usize).min(h - 1);
        for cz in lo_z..=hi_z {
            for cx in lo_x..=hi_x {
                if !blocked[cz * w + cx]
                    && point_gap(p, at(cx, cz)) < BODY_RADIUS
                    && in_the_way(p, ground(at(cx, cz)))
                {
                    blocked[cz * w + cx] = true;
                }
            }
        }
    }
    // Flood the free cells from the window's edge.
    let mut reached = vec![false; w * h];
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for cx in 0..w {
        stack.push((cx, 0));
        stack.push((cx, h - 1));
    }
    for cz in 0..h {
        stack.push((0, cz));
        stack.push((w - 1, cz));
    }
    while let Some((cx, cz)) = stack.pop() {
        let i = cz * w + cx;
        if blocked[i] || reached[i] {
            continue;
        }
        reached[i] = true;
        if cx > 0 {
            stack.push((cx - 1, cz));
        }
        if cx + 1 < w {
            stack.push((cx + 1, cz));
        }
        if cz > 0 {
            stack.push((cx, cz - 1));
        }
        if cz + 1 < h {
            stack.push((cx, cz + 1));
        }
    }
    // What is free and unreached, gathered into pockets.
    let mut out = Vec::new();
    let mut seen = vec![false; w * h];
    for start in 0..w * h {
        if blocked[start] || reached[start] || seen[start] {
            continue;
        }
        let mut cells = Vec::new();
        let mut stack = vec![start];
        while let Some(i) = stack.pop() {
            if blocked[i] || reached[i] || seen[i] {
                continue;
            }
            seen[i] = true;
            let (cx, cz) = (i % w, i / w);
            cells.push(at(cx, cz));
            if cx > 0 {
                stack.push(i - 1);
            }
            if cx + 1 < w {
                stack.push(i + 1);
            }
            if cz > 0 {
                stack.push(i - w);
            }
            if cz + 1 < h {
                stack.push(i + w);
            }
        }
        out.push(cells);
    }
    out
}

fn xz(v: Vec3f) -> P2 {
    P2::new(v.x, v.z)
}

/// Free for a body standing there on the ground: a roof or an awning over a
/// shopkeeper's head is no wall to them (every solid in a body's way is a
/// floor since 2026-12-11, and a floor is met only where it meets the body).
fn free_standing(o: &Obstacles, at: Vec3f) -> bool {
    let feet = npcs::floor_under(at.x, at.z);
    o.is_free_at(xz(at), BODY_RADIUS, Span::on_foot(feet))
}

/// With every door shut, as the world begins: nobody stands in a doorway either.
#[test]
fn the_towns_people_and_every_arrival_point_stand_on_free_ground() {
    let o = compiled();
    let mut bad = Vec::new();
    for n in npcs::all() {
        if !free_standing(o, n.position()) {
            bad.push(format!("{} at {:?}", n.name, n.pos));
        }
    }
    for area in safe_areas::areas() {
        if !free_standing(o, area.arrival()) {
            bad.push(format!("the arrival point of {}", area.name));
        }
    }
    if !free_standing(o, super::STARTER_SPAWN) {
        bad.push("the starter spawn".into());
    }
    assert!(bad.is_empty(), "standing inside the scenery: {bad:?}");
}

/// A camp's spawns may fall on its own set piece (the camp is drawn where the
/// camp is); the spawner stands each mob at the nearest free point. That
/// point must be near: a spawn moved further than `SPAWN_SHIFT_LIMIT` means a
/// set piece covers its camp.
#[test]
fn every_camp_spawn_is_on_or_beside_free_ground() {
    let o = compiled();
    let mut bad = Vec::new();
    let mut moved = 0;
    for c in zones::load_camps() {
        let r = c.radius;
        for (dx, dz) in [(0.0, 0.0), (-r, -r), (r, -r), (-r, r), (r, r)] {
            let at = P2::new(c.pos[0] + dx, c.pos[2] + dz);
            let put = o.clear_of(at, BODY_RADIUS);
            let shift = ((put.x - at.x).powi(2) + (put.z - at.z).powi(2)).sqrt();
            if shift > 0.0 {
                moved += 1;
            }
            if !o.is_free(put, BODY_RADIUS) || shift > SPAWN_SHIFT_LIMIT {
                bad.push(format!(
                    "{} at ({}, {}) moved {shift:.1} m",
                    c.mob.name, at.x, at.z
                ));
            }
        }
    }
    println!("{moved} spawn points and jitter corners are moved clear of scenery");
    assert!(bad.is_empty(), "camp spawns buried in scenery: {bad:?}");
}

/// A body walks out of Coldrun through each of its four gates and back in,
/// with the real step on the real ground and the real obstacles (under the
/// wall's walk, which runs on over each arch), and a body walked at the wall
/// beside each gate is held outside it.
#[test]
fn coldruns_four_gates_are_open_and_the_wall_beside_them_is_not() {
    let o = compiled();
    let t = terrain::compiled();
    let walk = |from: P2, to: P2| -> P2 {
        let mut at = t.ground_vec(Vec3f {
            x: from.x,
            y: 0.0,
            z: from.z,
        });
        for _ in 0..2000 {
            let (dx, dz) = (to.x - at.x, to.z - at.z);
            let left = (dx * dx + dz * dz).sqrt();
            if left < 0.3 {
                break;
            }
            let step = t.player_step(at, dx / left * 0.25, dz / left * 0.25);
            let r = o.resolve_at(xz(at), xz(step.pos), BODY_RADIUS, Span::on_foot(at.y));
            let next = t.ground_vec(Vec3f {
                x: r.x,
                y: 0.0,
                z: r.z,
            });
            if next.xz_distance_to(at) < 1e-4 {
                break;
            }
            at = next;
        }
        xz(at)
    };
    for (name, gx, gz, ox, oz) in COLDRUN_GATES {
        let inside = P2::new(gx - ox * 14.0, gz - oz * 14.0);
        let outside = P2::new(gx + ox * 14.0, gz + oz * 14.0);
        let reached = walk(inside, outside);
        assert!(
            reached.dist_to(outside) < 0.5,
            "{name} is shut going out: stopped at {reached:?}"
        );
        let back = walk(outside, inside);
        assert!(
            back.dist_to(inside) < 0.5,
            "{name} is shut coming in: stopped at {back:?}"
        );
        // 20 m along the wall from the gate, the side away from the sea
        // (or west, for the postern): no way through.
        let side = if oz == 0.0 { (0.0, -1.0) } else { (1.0, 0.0) };
        let a = P2::new(outside.x + side.0 * 20.0, outside.z + side.1 * 20.0);
        let b = P2::new(inside.x + side.0 * 20.0, inside.z + side.1 * 20.0);
        let held = walk(a, b);
        let past = (held.x - gx) * ox + (held.z - gz) * oz;
        assert!(
            past > 0.0,
            "a body walked through the wall beside {name}: reached {held:?}"
        );
    }
}

/// The free ground a body on foot (its feet at `ground`) reaches from `start`
/// in steps of `cell`, kept inside `window` (x0, z0, x1, z1), with each of
/// `plugs` (a gate's middle and whether its wall runs along x) stopped up: the
/// first point reached that `escaped` calls out, or None. Two free points a
/// cell apart have no solid between them: a solid is grown by the body's
/// radius, so the thinnest wall bars a band wider than a cell. What hangs over
/// a head is no wall: a tower with a door on either side of the town's wall
/// is a way through it, floors overhead or none.
fn seal_flood(
    o: &Obstacles,
    ground: &dyn Fn(P2) -> f32,
    start: P2,
    window: (f32, f32, f32, f32),
    cell: f32,
    plugs: &[(P2, bool)],
    escaped: impl Fn(P2) -> bool,
) -> Option<P2> {
    let (x0, z0, x1, z1) = window;
    let nx = ((x1 - x0) / cell) as i32;
    let nz = ((z1 - z0) / cell) as i32;
    let index = |i: i32, j: i32| i as usize * (nz as usize + 1) + j as usize;
    let at = |i: i32, j: i32| P2::new(x0 + i as f32 * cell, z0 + j as f32 * cell);
    let plugged = |p: P2| {
        plugs.iter().any(|&(g, along_x)| {
            let (along, across) = if along_x {
                (p.x - g.x, p.z - g.z)
            } else {
                (p.z - g.z, p.x - g.x)
            };
            along.abs() <= GATE_PLUG_HALF && across.abs() <= GATE_PLUG_DEPTH
        })
    };
    let open = |p: P2| !plugged(p) && o.is_free_at(p, BODY_RADIUS, Span::on_foot(ground(p)));
    let mut seen = vec![false; (nx as usize + 1) * (nz as usize + 1)];
    let si = ((start.x - x0) / cell).round() as i32;
    let sj = ((start.z - z0) / cell).round() as i32;
    let mut queue = std::collections::VecDeque::from([(si, sj)]);
    seen[index(si, sj)] = true;
    while let Some((i, j)) = queue.pop_front() {
        let here = at(i, j);
        if escaped(here) {
            return Some(here);
        }
        for (di, dj) in [
            (1, 0),
            (-1, 0),
            (0, 1),
            (0, -1),
            (1, 1),
            (1, -1),
            (-1, 1),
            (-1, -1),
        ] {
            let (a, b) = (i + di, j + dj);
            if a < 0 || b < 0 || a > nx || b > nz || seen[index(a, b)] {
                continue;
            }
            seen[index(a, b)] = true;
            if open(at(a, b)) {
                queue.push_back((a, b));
            }
        }
    }
    None
}

/// Coldrun's walls let a body through at their four gates and nowhere else:
/// with the gates stopped up, nobody walking from the arrival point gets
/// past a wall's line, anywhere along the west, north and east walls
/// (the fourth side is the harbour; the search stops at the line of the two
/// sea towers). A run of wall that stops short of a tower, a gate tower set
/// a body's width off its wall or a corner left open fails here, and so does
/// a tower with doors both ways (every door stands open here); the gate test
/// above tries one spot beside each gate.
#[test]
fn coldruns_walls_are_shut_everywhere_but_at_their_gates() {
    let o = &*compiled_doors_open();
    let ground = |p: P2| terrain::compiled().ground(p.x, p.z);
    let window = (
        COLDRUN_WEST - SEAL_MARGIN,
        COLDRUN_NORTH - SEAL_MARGIN,
        COLDRUN_EAST + SEAL_MARGIN,
        COLDRUN_FRONT,
    );
    let escaped = |p: P2| {
        p.x < COLDRUN_WEST - SEAL_OUT
            || p.x > COLDRUN_EAST + SEAL_OUT
            || p.z < COLDRUN_NORTH - SEAL_OUT
    };
    let start = xz(super::STARTER_SPAWN);
    let plugs: Vec<(P2, bool)> = COLDRUN_GATES
        .iter()
        .map(|&(_, x, z, _, oz)| (P2::new(x, z), oz != 0.0))
        .collect();
    // The search can get out at all: on a coarse grid, the gates open.
    assert!(
        seal_flood(o, &ground, start, window, 0.4, &[], escaped).is_some(),
        "with its gates open a body walks out of Coldrun"
    );
    let out = seal_flood(o, &ground, start, window, SEAL_CELL, &plugs, escaped);
    assert!(
        out.is_none(),
        "a way through Coldrun's walls that is no gate: a body reached {out:?}"
    );
}

/// The seal search finds a slit a body fits through and passes one it does
/// not: a walled yard 40 m across with gates like the town's. A tower hollow
/// all the way through, with a floor overhead, is a way out too.
#[test]
fn the_seal_search_finds_a_slit_in_a_wall_and_passes_one_too_narrow() {
    let half = 20.0;
    let (lo, hi) = (half - 0.5, half + 0.5);
    let flat = |_: P2| 0.0;
    let yard = |slit: f32| {
        // Each wall in two runs either side of a 9 m gate; the east wall's
        // southern run is also broken by a slit `slit` wide at z = -12, clear
        // of the gate's plug.
        let mut walls = vec![
            Prism::rect(-hi, lo, -4.5, hi, 0.0, 3.0),
            Prism::rect(4.5, lo, hi, hi, 0.0, 3.0),
            Prism::rect(-hi, -hi, -4.5, -lo, 0.0, 3.0),
            Prism::rect(4.5, -hi, hi, -lo, 0.0, 3.0),
            Prism::rect(-hi, 4.5, -lo, hi, 0.0, 3.0),
            Prism::rect(-hi, -hi, -lo, -4.5, 0.0, 3.0),
            Prism::rect(lo, 4.5, hi, hi, 0.0, 3.0),
        ];
        if slit > 0.0 {
            walls.push(Prism::rect(lo, -12.0 + slit * 0.5, hi, -4.5, 0.0, 3.0));
            walls.push(Prism::rect(lo, -hi, hi, -12.0 - slit * 0.5, 0.0, 3.0));
        } else {
            walls.push(Prism::rect(lo, -hi, hi, -4.5, 0.0, 3.0));
        }
        Obstacles::from_prisms(&walls).unwrap()
    };
    let window = (-half - 4.0, -half - 4.0, half + 4.0, half + 4.0);
    let plugs = [
        (P2::new(0.0, half), true),
        (P2::new(0.0, -half), true),
        (P2::new(half, 0.0), false),
        (P2::new(-half, 0.0), false),
    ];
    let out = |p: P2| p.x.abs() > half + 3.0 || p.z.abs() > half + 3.0;
    let start = P2::new(0.0, 0.0);
    assert!(
        seal_flood(&yard(0.0), &flat, start, window, SEAL_CELL, &[], out).is_some(),
        "the yard's gates are open"
    );
    assert!(
        seal_flood(&yard(0.0), &flat, start, window, SEAL_CELL, &plugs, out).is_none(),
        "a whole wall holds"
    );
    // A body is 0.8 m wide: a 1 m slit lets it out, a 0.7 m one does not.
    assert!(
        seal_flood(&yard(1.0), &flat, start, window, SEAL_CELL, &plugs, out).is_some(),
        "a 1 m slit is a way out"
    );
    assert!(
        seal_flood(&yard(0.7), &flat, start, window, SEAL_CELL, &plugs, out).is_none(),
        "a 0.7 m slit holds a body"
    );
    // The 1 m slit under a floor 2.6 m up, as a tower's two doorways are.
    let roofed = |slit: f32| {
        let o = yard(slit);
        let mut prisms: Vec<Prism> = (0..o.len()).filter_map(|i| o.prism(i)).collect();
        prisms.push(Prism::rect(lo - 2.0, -14.0, hi + 2.0, -10.0, 2.6, 2.9));
        Obstacles::from_prisms(&prisms).unwrap()
    };
    assert!(
        seal_flood(&roofed(1.0), &flat, start, window, SEAL_CELL, &plugs, out).is_some(),
        "a floor overhead hid a way out"
    );
    assert!(
        seal_flood(&roofed(0.0), &flat, start, window, SEAL_CELL, &plugs, out).is_none(),
        "a floor overhead is no way out"
    );
}

/// Every one of the town's people can be walked to from the arrival point,
/// and back, by the real step on the real ground among the real obstacles:
/// up and down the stairs between Coldrun's terraces and along its streets.
/// No fall is taken (a move that drops further than `STAIR_DROP` ends), so a
/// shopkeeper reached only by stepping off a terrace's edge fails here; so
/// does one whose service range reaches nothing a body can stand on.
#[test]
fn every_one_of_the_towns_people_is_walked_to_from_the_arrival_point_and_back() {
    let t = terrain::compiled()
        .clone()
        .with_obstacles(compiled_doors_open());
    let window = (
        COLDRUN_WEST - 4.0,
        COLDRUN_NORTH - 4.0,
        COLDRUN_EAST + 4.0,
        COLDRUN_FRONT + 14.0,
    );
    let from_arrival = walk_reach(&t, super::STARTER_SPAWN, window, WALK_CELL);
    let near = |reach: &HashMap<(i32, i32), Vec3f>, target: Vec3f| {
        reach
            .values()
            .any(|p| p.distance_to(target) <= npcs::NPC_SERVICE_RANGE - 3.0)
    };
    let mut bad = Vec::new();
    for n in npcs::all() {
        let at = n.position();
        if !near(&from_arrival, at) {
            bad.push(format!("{} is not reached from the arrival point", n.name));
            continue;
        }
        // And back: from the nearest spot to them the arrival is reached.
        let start = from_arrival
            .values()
            .copied()
            .min_by(|a, b| a.distance_to(at).total_cmp(&b.distance_to(at)))
            .expect("reached");
        let back = walk_reach(&t, start, window, WALK_CELL);
        if !near(&back, super::STARTER_SPAWN) {
            bad.push(format!("no way back to the arrival point from {}", n.name));
        }
    }
    println!(
        "{} cells of Coldrun are walked to from the arrival point",
        from_arrival.len()
    );
    assert!(bad.is_empty(), "{bad:?}");
}

/// The Abstention, the merchant ship at Coldrun's middle pier
/// (`tools/blender/place_abstention.py` in the client repo), is boarded on
/// foot: from the quay along the pier, up the gangplank to her main deck, up
/// her stairs to the stern and the bow decks, and from each of them back to the
/// quay. Her keel clears the basin's bed by a swimmer's height, so a diver
/// passes under her, and her hull stops one at the surface.
#[test]
fn the_abstention_is_boarded_from_the_quay_and_left_again() {
    let t = terrain::compiled()
        .clone()
        .with_obstacles(std::sync::Arc::clone(compiled()));
    let window = (-836.0, 800.0, -812.0, 852.0);
    let quay = Vec3f {
        x: -824.0,
        y: 2.5,
        z: 804.0,
    };
    let decks = [
        (
            "main deck",
            Vec3f {
                x: -817.5,
                y: 2.7,
                z: 834.0,
            },
        ),
        (
            "stern deck",
            Vec3f {
                x: -818.0,
                y: 5.1,
                z: 820.0,
            },
        ),
        (
            "bow deck",
            Vec3f {
                x: -819.5,
                y: 4.2,
                z: 844.0,
            },
        ),
    ];
    let spot = |reach: &HashMap<(i32, i32), Vec3f>, at: Vec3f| {
        reach.values().copied().find(|p| p.distance_to(at) <= 0.8)
    };
    let aboard = walk_reach(&t, quay, window, SHIP_WALK_CELL);
    for (name, at) in decks {
        let there = spot(&aboard, at).unwrap_or_else(|| panic!("the {name} is not reached"));
        let back = walk_reach(&t, there, window, SHIP_WALK_CELL);
        assert!(spot(&back, quay).is_some(), "no way off from the {name}");
    }

    let keel = P2::new(-819.495, 832.0);
    let bed = t.ground(keel.x, keel.z);
    let o = t.obstacles();
    let held = |feet: f32| !o.is_free_at(keel, BODY_RADIUS, Span::in_air(feet));
    assert!(!held(bed), "a diver on the bed ({bed}) passes under her");
    assert!(held(-1.3), "her hull stops a swimmer at the surface");
}

/// Her stairs are 1.5 m between their rails, so her walk is searched finer.
const SHIP_WALK_CELL: f32 = 0.5;

/// The walk search's cell, metres, and the most a move may drop (a stair's
/// riser is 0.44 m; a terrace's retaining wall is 5 m and more).
pub(super) const WALK_CELL: f32 = 1.0;
const STAIR_DROP: f32 = 0.6;
/// The most short steps a one-cell move may take (a slope as steep as the
/// slope rule allows halves a step).
const WALK_STEPS: usize = 16;

/// The cells (`cell` apart, inside `window`) a body walks to from `start`,
/// each with where it stands there: `walk_tree` without the ways.
fn walk_reach(
    t: &terrain::Terrain,
    start: Vec3f,
    window: (f32, f32, f32, f32),
    cell: f32,
) -> HashMap<Cell, Vec3f> {
    walk_tree(t, start, window, cell)
        .into_iter()
        .map(|(k, (p, _))| (k, p))
        .collect()
}

/// A cell of the walk search.
pub(super) type Cell = (i32, i32);

/// The cells (`cell` apart, inside `window`) a body walks to from `start`,
/// each with where it stands there and the cell it came from (the first from
/// itself): four neighbours a cell, each move taken
/// in short steps by the movement step's own rules (`Terrain::foot_step`,
/// then the obstacles' `resolve_at` on the body's span), and refused when a
/// step is refused, turned aside, puts the head into a deck, drops further
/// than `STAIR_DROP` or ends afloat.
pub(super) fn walk_tree(
    t: &terrain::Terrain,
    start: Vec3f,
    window: (f32, f32, f32, f32),
    cell: f32,
) -> HashMap<Cell, (Vec3f, Cell)> {
    let o = t.obstacles();
    let (x0, z0, x1, z1) = window;
    let key = |p: Vec3f| {
        (
            ((p.x - x0) / cell).round() as i32,
            ((p.z - z0) / cell).round() as i32,
        )
    };
    let centre = |k: (i32, i32)| P2::new(x0 + k.0 as f32 * cell, z0 + k.1 as f32 * cell);
    let inside = |p: P2| p.x >= x0 && p.x <= x1 && p.z >= z0 && p.z <= z1;
    let mut first = t.footing(start, start);
    let k0 = key(first);
    // Onto the start cell's middle.
    let c0 = centre(k0);
    if let Some(p) = walk_move(t, o, first, c0) {
        first = p;
    }
    let mut seen = HashMap::from([(k0, (first, k0))]);
    let mut queue = std::collections::VecDeque::from([k0]);
    while let Some(k) = queue.pop_front() {
        let here = seen[&k].0;
        for d in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let n = (k.0 + d.0, k.1 + d.1);
            if seen.contains_key(&n) || !inside(centre(n)) {
                continue;
            }
            if let Some(p) = walk_move(t, o, here, centre(n)) {
                seen.insert(n, (p, k));
                queue.push_back(n);
            }
        }
    }
    seen
}

/// Whether a body walks back to where `tree` began from its cell `from`, the
/// way it came. `home` holds the cells already known to, and takes the new
/// ones.
pub(super) fn walks_home(
    t: &terrain::Terrain,
    tree: &HashMap<Cell, (Vec3f, Cell)>,
    from: Cell,
    home: &mut HashSet<Cell>,
) -> bool {
    let mut way = Vec::new();
    let mut k = from;
    while !home.contains(&k) {
        way.push(k);
        let (here, before) = tree[&k];
        let there = tree[&before].0;
        if before != k
            && !walk_move(t, t.obstacles(), here, P2::of(there))
                .is_some_and(|p| (p.y - there.y).abs() < 0.3)
        {
            return false;
        }
        if before == k {
            break;
        }
        k = before;
    }
    home.extend(way);
    true
}

/// One move of the walk search: from `from` toward `to` in steps no longer
/// than a quarter metre (a body holding a key, so a step shortened up a slope
/// is made up by the next), at most `WALK_STEPS` of them; where the body
/// stands at the end, or None (see `walk_reach`).
fn walk_move(t: &terrain::Terrain, o: &Obstacles, from: Vec3f, to: P2) -> Option<Vec3f> {
    let mut at = from;
    for _ in 0..WALK_STEPS {
        let (dx, dz) = (to.x - at.x, to.z - at.z);
        let left = (dx * dx + dz * dz).sqrt();
        if left < 0.05 {
            return Some(at);
        }
        let k = (0.25 / left).min(1.0);
        let step = t.foot_step(at, dx * k, dz * k);
        if step.refused {
            return None;
        }
        let r = o.resolve_at(
            P2::of(at),
            P2::of(step.pos),
            BODY_RADIUS,
            Span::on_foot(at.y),
        );
        if r.deflected || t.head_meets_underside(at, step.pos) {
            return None;
        }
        // Over the water on a pier or a ship's deck is not in it.
        let afloat = t
            .float_height(step.pos.x, step.pos.z)
            .is_some_and(|h| step.pos.y <= h);
        if step.pos.y < at.y - STAIR_DROP || afloat {
            return None;
        }
        at = step.pos;
    }
    None
}

/// No ground a body can be put on is closed off. Thousands of scattered
/// trees, bushes and rocks close a few gaps a body fits in and cannot leave;
/// the placement rule refuses those (`Obstacles::stands`), so they hold
/// nobody. What must never exist is a pocket the rule would use: closed
/// ground big enough to walk about in (a fence all the way round a field, a
/// ring of stones with no way in), where a body put there, or a mob spawned
/// there, is out of the world for good. The inside of a closed house is no
/// such place: its roof lies over all of it, and there is no way in from any
/// ground, roof or camp.
#[test]
fn nothing_in_the_zone_closes_a_pocket_a_body_could_be_put_in() {
    let o = compiled();
    let ground = |p: P2| terrain::compiled().ground(p.x, p.z);
    let prisms = walk_prisms(o);
    let groups = clusters(&prisms);
    let mut found = Vec::new();
    let mut gaps = 0;
    for members in &groups {
        for cells in pockets_of(&prisms, members, &ground) {
            // A pocket smaller across than the walk `can_leave` asks for is
            // safe either way: a cell the rule would use is one a body walked
            // `ESCAPE_NEED` away from, so out of the pocket (the search's
            // cells are coarser than the tightest squeeze a body fits
            // through), and a cell it would not use holds nobody.
            let (mut lo, mut hi) = (cells[0], cells[0]);
            for c in &cells {
                lo = P2::new(lo.x.min(c.x), lo.z.min(c.z));
                hi = P2::new(hi.x.max(c.x), hi.z.max(c.z));
            }
            let over: Vec<&Prism> = prisms
                .iter()
                .filter(|p| {
                    let b = bounds(p);
                    b.0 <= hi.x && b.2 >= lo.x && b.1 <= hi.z && b.3 >= lo.z
                })
                .collect();
            let open: Vec<&P2> = cells
                .iter()
                .filter(|c| over.iter().all(|p| point_gap(p, **c) > 0.0))
                .collect();
            // Between two halves of a roof there is a crack of sky.
            if open.len() * 20 < cells.len() {
                gaps += 1;
                continue;
            }
            let usable = open
                .into_iter()
                .find(|c| o.stands_at(**c, BODY_RADIUS, Span::on_foot(ground(**c))));
            match usable {
                Some(at) if lo.dist_to(hi) >= super::obstacles::ESCAPE_NEED => found.push(format!(
                    "{:.1} m2 at ({:.1}, {:.1}) in a cluster of {}",
                    cells.len() as f32 * POCKET_CELL * POCKET_CELL,
                    at.x,
                    at.z,
                    members.len()
                )),
                _ => gaps += 1,
            }
        }
    }
    println!(
        "{} solids stand in a body's way, in {} clusters of two or more; \
         {gaps} gaps too small to hold anyone",
        prisms.len(),
        groups.len()
    );
    assert!(found.is_empty(), "{} pockets: {found:#?}", found.len());
}

/// The pocket search finds a pocket when there is one (four walls with no
/// door) and none when a door is cut.
#[test]
fn the_pocket_search_finds_a_closed_yard_and_passes_an_open_one() {
    let closed = vec![
        Prism::rect(0.0, 0.0, 10.0, 0.5, 0.0, 3.0),
        Prism::rect(0.0, 9.5, 10.0, 10.0, 0.0, 3.0),
        Prism::rect(0.0, 0.0, 0.5, 10.0, 0.0, 3.0),
        Prism::rect(9.5, 0.0, 10.0, 10.0, 0.0, 3.0),
    ];
    let o = Obstacles::from_prisms(&closed).unwrap();
    let groups = clusters(&closed);
    assert_eq!(groups.len(), 1);
    let level = |_: P2| 0.0;
    let pockets = pockets_of(&closed, &groups[0], &level);
    assert_eq!(pockets.len(), 1, "the yard is one pocket");
    assert!(pockets[0].len() as f32 * POCKET_CELL * POCKET_CELL > 50.0);
    assert!(
        pockets[0].iter().any(|c| o.stands(*c, BODY_RADIUS)),
        "and a body could be put in it"
    );

    let mut open = closed.clone();
    // The east wall stops 2 m short: a door.
    open[3] = Prism::rect(9.5, 0.0, 10.0, 8.0, 0.0, 3.0);
    let groups = clusters(&open);
    let pockets: Vec<_> = groups
        .iter()
        .flat_map(|m| pockets_of(&open, m, &level))
        .collect();
    assert!(pockets.is_empty(), "a yard with a door holds no pocket");

    // A lintel over the door is walked under; one hung at a body's chest is not.
    for (underside, held) in [(3.0, 0), (1.5, 1)] {
        let mut lintel = open.clone();
        lintel.push(Prism::rect(9.5, 8.0, 10.0, 10.0, underside, 4.0));
        let groups = clusters(&lintel);
        let pockets: Vec<_> = groups
            .iter()
            .flat_map(|m| pockets_of(&lintel, m, &level))
            .collect();
        assert_eq!(pockets.len(), held, "a lintel {underside} m up");
    }
}

/// How fine the search for nooks looks, and the squares it looks through.
const NOOK_GRID: f32 = 0.5;
const NOOK_SQUARE: f32 = 8.0;

/// The search for a way out of a spot has an allowance (`CLIMB_WALK`), and a
/// body whose search runs out is put somewhere near, as one shut in is. So
/// nothing in the zone may make a nook that a player can leave and the allowance
/// does not reach: a spot with room for a body where the searches on the level
/// are boxed in (among cargo, between a deck's rails, half way up a stair). A
/// player who logged out in one would be moved at every login, through a wall
/// if nothing nearer would do. Every spot of a half-metre grid on the ground
/// and on every top (and held up by the rims of what stands about it, where a
/// body does not fit down between), wherever enough stands near to box one in: where a search
/// with twice the allowance leaves a player, the real one leaves them too, and
/// it found the way out in no more than two thirds of the allowance. Scenery
/// that makes a costlier nook fails here, before the allowance is all that
/// holds it.
#[test]
fn the_search_for_a_way_out_reaches_every_nook_a_body_can_leave() {
    let t = terrain::compiled()
        .clone()
        .with_obstacles(std::sync::Arc::clone(compiled()));
    let o = t.obstacles();
    // The squares with enough standing in them, or near enough, to box a spot
    // in: three solids at the least, since every one is convex and two leave a
    // way out between them.
    let reach = BODY_RADIUS + ESCAPE_REACH;
    let square = |v: f32| (v / NOOK_SQUARE).floor() as i32;
    let mut crowd: HashMap<(i32, i32), u32> = HashMap::new();
    for p in walk_prisms(o) {
        let b = bounds(&p);
        for sx in square(b.0 - reach)..=square(b.2 + reach) {
            for sz in square(b.1 - reach)..=square(b.3 + reach) {
                *crowd.entry((sx, sz)).or_default() += 1;
            }
        }
    }
    let mut squares: Vec<(i32, i32)> = crowd
        .into_iter()
        .filter(|&(_, solids)| solids >= 3)
        .map(|(at, _)| at)
        .collect();
    squares.sort_unstable();
    let per = (NOOK_SQUARE / NOOK_GRID) as i32;
    // A straight run this long, clear of everything, is a way out at a glance.
    let run = ESCAPE_NEED + ESCAPE_CELL;
    let (nooks, left) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let longest = AtomicU32::new(0);
    let bad = over_cores(squares.len(), |n| {
        let (sx, sz) = squares[n];
        let mut bad = Vec::new();
        for ix in 0..per {
            for iz in 0..per {
                let x = sx as f32 * NOOK_SQUARE + (ix as f32 + 0.5) * NOOK_GRID;
                let z = sz as f32 * NOOK_SQUARE + (iz as f32 + 0.5) * NOOK_GRID;
                let q = P2::new(x, z);
                // The ground, and every top under the spot.
                let mut floors = vec![t.ground(x, z)];
                let mut under = f32::MAX;
                while let Some(top) = o.stand_top(q, under) {
                    floors.push(top);
                    under = top - 0.01;
                }
                let mut judged: Vec<f32> = Vec::new();
                for f in floors {
                    let span = Span::on_foot(f);
                    let open = [(run, 0.0), (-run, 0.0), (0.0, run), (0.0, -run)]
                        .into_iter()
                        .any(|(dx, dz)| {
                            o.run_clear_at(q, P2::new(x + dx, z + dz), BODY_RADIUS, span)
                        });
                    if open {
                        continue;
                    }
                    // Where a body's width finds its floor there, as a login does:
                    // this one, or the rims of what stands about the spot.
                    let y = t.body_floor(x, z, f, terrain::DECK_EPS);
                    if judged.iter().any(|&was| (was - y).abs() < 0.05) {
                        continue;
                    }
                    judged.push(y);
                    let span = Span::on_foot(y);
                    let boxed_in = o.room_at(q, BODY_RADIUS, span).is_some_and(|p| {
                        o.is_free_at(p, BODY_RADIUS, span) && !o.can_leave_at(p, BODY_RADIUS, span)
                    });
                    if !boxed_in {
                        continue;
                    }
                    nooks.fetch_add(1, Ordering::Relaxed);
                    let at = Vec3f { x, y, z };
                    let stays = |put: Vec3f| put.xz_distance_to(at) < 0.01;
                    let (long, walked) = o.place_player_spending(&t, at, 2 * CLIMB_WALK);
                    if !stays(long) {
                        continue;
                    }
                    left.fetch_add(1, Ordering::Relaxed);
                    longest.fetch_max(walked, Ordering::Relaxed);
                    let put = o.place_player(&t, at);
                    if !stays(put) {
                        bad.push(format!(
                            "a player at ({x:.2} {y:.2} {z:.2}) has a way out and is put at \
                             ({:.2} {:.2} {:.2}): the search for it walks {walked} steps",
                            put.x, put.y, put.z
                        ));
                    } else if walked * 3 > CLIMB_WALK * 2 {
                        bad.push(format!(
                            "a player at ({x:.2} {y:.2} {z:.2}): the search for the way out \
                             walks {walked} steps, over two thirds of {CLIMB_WALK}"
                        ));
                    }
                }
            }
        }
        bad
    });
    let (nooks, left) = (nooks.into_inner(), left.into_inner());
    println!(
        "{nooks} nooks in {} squares; a player leaves {left} of them, and the longest \
         search for the way walks {} steps of {CLIMB_WALK}",
        squares.len(),
        longest.into_inner()
    );
    assert!(bad.is_empty(), "{} {bad:#?}", bad.len());
    assert!(nooks > 500 && left > 500, "the search went nowhere");
}

/// How long a placement takes, measured: every 1.5 m over Coldrun and round
/// it, on the ground and one and three storeys up, as a creature and as a
/// player, and every spot a camp's respawn can ask for. A time is no fact on
/// a busy machine, so `cargo test` does not run it; run it alone after any
/// change to the search (`Obstacles::place`, `place_player` and what they
/// ask):
///
/// `cargo test --lib how_long_a_placement_takes -- --ignored --nocapture`
///
/// It prints the mean, the worst and where. The steps a search walks are held
/// by the tests of its allowance; this is what found that it needed one (the
/// worst was 2.08 s and is about 65 ms on a quiet machine; half a second is
/// far too long on any).
#[test]
#[ignore = "a measurement: run it alone, by name"]
fn how_long_a_placement_takes() {
    use std::time::Instant;
    let t = terrain::compiled()
        .clone()
        .with_obstacles(std::sync::Arc::clone(compiled()));
    let o = t.obstacles();
    let measure = |what: &str, asked: Vec<(bool, Vec3f)>| {
        let mut took: Vec<(u128, bool, Vec3f, Vec3f)> = asked
            .into_iter()
            .map(|(player, at)| {
                let t0 = Instant::now();
                let to = if player {
                    o.place_player(&t, at)
                } else {
                    o.place(&t, at)
                };
                (t0.elapsed().as_micros(), player, at, to)
            })
            .collect();
        took.sort_by_key(|k| std::cmp::Reverse(k.0));
        let total: u128 = took.iter().map(|k| k.0).sum();
        println!(
            "{what}: {} placements, {} us on average, {} over 1 ms, {} over 10 ms",
            took.len(),
            total / took.len() as u128,
            took.iter().filter(|k| k.0 > 1_000).count(),
            took.iter().filter(|k| k.0 > 10_000).count()
        );
        for (us, player, at, to) in took.iter().take(6) {
            println!(
                "  {us} us, a {} at ({:.2} {:.2} {:.2}) put at ({:.2} {:.2} {:.2})",
                if *player { "player" } else { "creature" },
                at.x,
                at.y,
                at.z,
                to.x,
                to.y,
                to.z
            );
        }
        took[0].0
    };
    let (cx, cz) = (super::STARTER_SPAWN.x, super::STARTER_SPAWN.z);
    let mut town = Vec::new();
    for i in 0..=226 {
        for j in 0..=226 {
            let (x, z) = (cx - 170.0 + 1.5 * i as f32, cz - 170.0 + 1.5 * j as f32);
            for up in [0.0f32, 3.2, 10.0] {
                let y = t.ground(x, z) + up;
                town.push((false, Vec3f { x, y, z }));
                town.push((true, Vec3f { x, y, z }));
            }
        }
    }
    let worst_in_town = measure("Coldrun", town);
    let mut camps = Vec::new();
    for spawn in zones::load_camps() {
        let r = spawn.radius;
        for i in 0..=24 {
            for j in 0..=24 {
                let x = spawn.pos[0] - r + 2.0 * r * i as f32 / 24.0;
                let z = spawn.pos[2] - r + 2.0 * r * j as f32 / 24.0;
                camps.push((false, Vec3f { x, y: 0.0, z }));
            }
        }
    }
    let worst_at_a_camp = measure("the camps' respawns", camps);
    assert!(
        worst_in_town.max(worst_at_a_camp) < 500_000,
        "a placement took half a second"
    );
}
