//! Proofs about the server's own route map (`data/routes.bin`) on the
//! server's own ground: what the making's unit tests show on little plates,
//! held on the zone as it ships.
//!
//! The whole map is walked by the tool before it writes the file
//! (`make_routes`: every place of every block, every step of every way out,
//! and every step out of a block for what the map lacks), which is minutes
//! of every core. Here a part of it is walked in every `cargo test`: the
//! tile where the town is thickest, a tile of open country and a tile with a
//! cliff's top in it, both ways (what is wrong in the map, and what it
//! lacks); the town's named rooms; and the tile of open country and the tile
//! at the cliff's top made again and held against the file.

use super::{file, make, on, tile_of, Routes, CELL, NO_DOOR, PHASE, TILE};
use crate::world::connection::Vec3f;
use crate::world::obstacles::{self, P2};
use crate::world::roam::SETTLEMENTS;
use crate::world::roam_map::RoamMap;
use crate::world::terrain::{self, Terrain};
use crate::world::STARTER_SPAWN;
use std::collections::VecDeque;
use std::sync::Arc;

const ROOMS: &str = include_str!("../../../data/town_rooms.txt");
/// How near a named spot a place of the map must be (the room proofs' own
/// reach, `tests/world/rooms.rs`).
const AT: f32 = 0.35;
/// A spot in open country: trees, rocks and slopes, no buildings. The tile it
/// lies in is the one made again (`a_tile_made_again_is_the_tile_in_the_file`).
const OPEN_COUNTRY: (f32, f32) = (30.0, 30.0);
/// A spot on gentle ground at the top of a cliff some ten metres high, in the
/// east of the valley: places in its tile step down onto the cliff's face,
/// and the walk goes on down it to the ground below. (Found on 2026-12-29
/// by looking through the ground for a gentle cell with a face beside and
/// below it. When the ground changes, any tile whose places step onto a
/// face will do: `make::missing` says how many of a tile's steps do.)
const CLIFF_TOP: (f32, f32) = (1195.0, 325.0);

/// The zone with every door open, as the map was made on it, and its map.
fn zone() -> (Terrain, Arc<Routes>) {
    let ground = terrain::compiled()
        .clone()
        .with_obstacles(Arc::clone(obstacles::compiled()));
    let routes = file::for_ground(&ground)
        .unwrap_or_else(|why| panic!("data/routes.bin is no map of the zone: {why}"));
    (make::doors_open(&ground), routes)
}

/// Where the zone's map is begun from: the ground an animal may be put on
/// (as the `make_routes` tool works it out).
fn begun_from(ground: &Terrain) -> RoamMap {
    RoamMap::build_from(ground, &SETTLEMENTS)
}

/// The town's named rooms, landings and lookouts: the building, what the
/// spot is, and where.
fn spots() -> Vec<(String, Vec3f)> {
    let mut all = Vec::new();
    let mut building = String::new();
    for line in ROOMS.lines().filter(|l| !l.starts_with('#')) {
        let mut words = line.split(' ');
        match words.next() {
            Some("building") => building = words.next().unwrap_or("").to_string(),
            Some("spot") => {
                let p: Vec<f32> = words
                    .by_ref()
                    .take(3)
                    .map(|v| v.parse().expect("a number"))
                    .collect();
                let what: Vec<&str> = words.collect();
                all.push((
                    format!("{building}: {}", what.join(" ")),
                    Vec3f {
                        x: p[0],
                        y: p[1],
                        z: p[2],
                    },
                ));
            }
            _ => {}
        }
    }
    all
}

/// The blocks a walk from `from` comes to by the ways out.
fn walked_to(routes: &Routes, from: u32) -> Vec<bool> {
    let mut seen = vec![false; routes.block_count()];
    seen[from as usize] = true;
    let mut queue = VecDeque::from([from]);
    while let Some(i) = queue.pop_front() {
        for way in routes.ways_out(i) {
            if !seen[way.to as usize] {
                seen[way.to as usize] = true;
                queue.push_back(way.to);
            }
        }
    }
    seen
}

/// Every named room of the town is a place of the map, and a walk from where
/// a new character arrives comes to it: up the stairs, through the doors,
/// along the wall. Three are not, and each was looked at (2026-12-29). In
/// two kitchens (`market_19_2`, `waterfront_9_1`) the walk comes in at the
/// door and the named spot lies behind the kitchen table, on floor that is
/// in the map and that no walk comes to. Every way round the table is a
/// body's width and less than a lattice step more, and no row of the
/// lattice lies in it: 0.936 m between the table and a wall in the one
/// (13.6 cm to spare; the other end of that table is 0.59 m from its wall);
/// in the other 0.800 m between the table and a bin (nothing to spare) and
/// 0.955 m between the table and the wall (15.5 cm, a stool standing in
/// it). The Watch house's barracks is no place of the map: between the
/// landing of its outside stair and the sill of the door upstairs is a
/// crack 5 cm wide (x -749.97 to -749.92) with the yard 3.6 m below it, the
/// lattice's column at x -749.93 lies in it, and no step of the feet ends
/// with the body's middle over a crack. A creature with no route to a room
/// does as it did before there was a map.
#[test]
fn the_towns_rooms_are_in_the_map_and_joined_to_the_arrival_point() {
    /// How many of the named spots the map may miss. Three were missed by
    /// the trial of 2026-12-28; a change to the town or the lattice may move
    /// it a little, and more than this is a map that has lost the town.
    const MISSED_MOST: usize = 6;
    let (open, routes) = zone();
    let arrival = open.footing(STARTER_SPAWN, STARTER_SPAWN);
    let (home, _) = routes
        .near(&open, arrival, 1.0)
        .expect("the arrival point is a place of the map");
    let reached = walked_to(&routes, home);
    let all = spots();
    assert!(all.len() > 500, "{} named spots", all.len());
    let mut missed = Vec::new();
    for (name, at) in &all {
        match routes.near(&open, *at, AT) {
            Some((block, _)) if reached[block as usize] => {}
            Some(_) => missed.push(format!("{name} (a place of the map, not walked to)")),
            None => missed.push(format!("{name} (no place of the map)")),
        }
    }
    println!(
        "{} of {} named spots walked to; missed: {missed:#?}",
        all.len() - missed.len(),
        all.len()
    );
    assert!(missed.len() <= MISSED_MOST, "{missed:#?}");
    // And most of the map is one piece with the town: the zone's ground is
    // walked from end to end.
    let joined = reached.iter().filter(|r| **r).count();
    println!(
        "{joined} of {} blocks are walked to from the arrival point",
        reached.len()
    );
    assert!(
        joined * 10 > reached.len() * 9,
        "{joined} of {}",
        reached.len()
    );
}

/// The tile a spot lies in.
fn tile_at(x: f32, z: f32) -> (i16, i16) {
    let (ix, iz) = on(x, z);
    tile_of(ix, iz).0
}

/// Where the town is thickest, and in a tile of open country, the file's map
/// is one a creature's feet walk today, and all of it. Every place of every
/// block is one a body stands at, on its block's floor and on no face, in
/// the doorways its block names (`make::places`: the town's doors are asked
/// here); every place steps to its neighbours and back, and every step of
/// every way out is taken and ends in the block it names (`make::faults`);
/// every step the feet take from a place has a way out of the map and comes
/// to a place the map has (`make::missing`); and every place a making
/// begins from in the tile is in the map (`make::unbegun`). The third tile
/// has a cliff's top in it: there the steps the feet take from a place lead
/// onto the cliff's face too, where the map has no place and no way out,
/// and the walk must say so without calling it a lack. (The walk of the
/// whole map, down every face its places step onto, is the tool's:
/// `make::unreached`.) A change to how creatures step that breaks this is a
/// change the map must be made again for (and `file::MAKER` raised).
#[test]
fn the_map_is_walked_where_the_town_is_thickest() {
    let (open, routes) = zone();
    let roam = begun_from(&open);
    let seed = |x: f32, z: f32| roam.roamable(x, z);
    for (name, tile, least, doors, cliff) in [
        (
            "the market",
            tile_at(STARTER_SPAWN.x, STARTER_SPAWN.z),
            100,
            true,
            false,
        ),
        (
            "open country",
            tile_at(OPEN_COUNTRY.0, OPEN_COUNTRY.1),
            20,
            false,
            false,
        ),
        (
            "a cliff's top",
            tile_at(CLIFF_TOP.0, CLIFF_TOP.1),
            50,
            false,
            true,
        ),
    ] {
        let (first, blocks) = routes.tile_blocks(tile);
        assert!(
            blocks.len() > least,
            "{} blocks in the tile of {name}",
            blocks.len()
        );
        // The market's tile has doorways in it, so its blocks' doors are
        // asked of doors there are.
        let in_doorways = blocks.iter().filter(|b| b.doors[0] != NO_DOOR).count();
        assert_eq!(in_doorways > 0, doors, "{name}: {in_doorways} in doorways");
        let range = first as usize..first as usize + blocks.len();
        let (stood, found) = make::places(&routes, &open, range.clone(), 10);
        assert!(found.is_empty(), "{name}: {found:#?}");
        let (asked, found) = make::faults(&routes, &open, range.clone(), 10);
        assert!(found.is_empty(), "{name}: {found:#?}");
        let (more, lacks, onto_faces) = make::missing(&routes, &open, range.clone(), 10);
        assert!(lacks.is_empty(), "{name}: {lacks:#?}");
        let (points, lacks, begun) = make::unbegun(&routes, &open, &seed, tile, 10);
        assert!(lacks.is_empty(), "{name}: {lacks:#?}");
        assert!(stood > 0 && asked > 0 && more > 0 && points > 0);
        // The blocks a making begins in are blocks of this tile.
        assert!(!begun.is_empty() && begun.iter().all(|b| range.contains(&(*b as usize))));
        // At the cliff's top the feet step from places onto the face, each
        // such step from a block of the tile onto a point of a face.
        if cliff {
            assert!(
                onto_faces.len() > 50,
                "{name}: {} steps onto a face: the tile has no cliff's top in it any more, choose another spot",
                onto_faces.len()
            );
            assert!(onto_faces
                .iter()
                .all(|(block, _, _)| range.contains(&(*block as usize))));
            // And down those faces the feet come off only onto places the
            // map has (`make::unreached`, set out from this tile's blocks
            // alone: of the blocks that leaves it not come to, it is asked
            // nothing here).
            let from: Vec<u32> = range.clone().map(|i| i as u32).collect();
            let (down, told) = make::unreached(&routes, &open, &from, &onto_faces, 2000);
            let lacking: Vec<&String> = told
                .iter()
                .filter(|line| line.contains("a place the map lacks"))
                .collect();
            assert!(lacking.is_empty(), "{name}: {lacking:#?}");
            assert!(down > 1000, "{name}: {down} steps asked down its faces");
        }
        println!(
            "{name}: {} blocks ({in_doorways} in doorways), {stood} places asked, {asked} steps for what is wrong, {more} for what is missing ({} onto faces), {points} points a making begins from ({} blocks)",
            blocks.len(),
            onto_faces.len(),
            begun.len()
        );
    }
}

/// One tile of open country made again, with the tiles round it, is the tile
/// in the file: block for block, on the ground and on every top, and way out
/// for way out, each with the block it leads into. And so is the tile with
/// the cliff's top in it, made again by a making that goes down faces. (That
/// shows the two makings agree where a cliff is; it does not show that
/// anything in that tile is there only by the way down, since the valley at
/// the cliff's foot is begun from in its own right. That the ground only a
/// way down leads to is in a map is the making's own tests', on grounds laid
/// for it; that the file has what the feet come down to here is asked in
/// `the_map_is_walked_where_the_town_is_thickest`.) The file says what
/// ground and which numbers it was made from; this is for what it cannot
/// say: a change to how a creature steps, or to how the map is cut. When
/// this fails and the change was meant, raise `file::MAKER` and make the map
/// again.
#[test]
fn a_tile_made_again_is_the_tile_in_the_file() {
    let (_, routes) = zone();
    let ground = terrain::compiled()
        .clone()
        .with_obstacles(Arc::clone(obstacles::compiled()));
    let roam = begun_from(&ground);
    let seed = |x: f32, z: f32| roam.roamable(x, z);
    for (name, spot, cliff) in [
        ("open country", OPEN_COUNTRY, false),
        ("a cliff's top", CLIFF_TOP, true),
    ] {
        let down = made_again(&routes, &ground, &seed, name, tile_at(spot.0, spot.1));
        // Round the cliff's top the making goes down the face.
        assert_eq!(
            down > 0,
            cliff,
            "{name}: {down} points of faces gone down in the tiles round it"
        );
    }
}

/// Makes `tile` again with the eight round it and holds it against the
/// file's; how many points of faces that making went down.
fn made_again(
    routes: &Routes,
    ground: &Terrain,
    seed: &(dyn Fn(f32, f32) -> bool + Sync),
    name: &str,
    tile: (i16, i16),
) -> u64 {
    // The tile and the eight round it: what steps into it from next door is
    // flooded too.
    let side = TILE as f32 * CELL;
    let middle = |tx: i16, tz: i16| {
        P2::new(
            f32::from(tx) * side + PHASE.0 + side * 0.5,
            f32::from(tz) * side + PHASE.1 + side * 0.5,
        )
    };
    let window = Some((
        middle(tile.0 - 1, tile.1 - 1),
        middle(tile.0 + 1, tile.1 + 1),
    ));
    let (again, stats) = make::make(ground, seed, window, 4, &|_| {});
    assert!(
        stats.tiles <= 9 && stats.floods >= 9,
        "{name}: the tile and the eight round it"
    );
    assert_eq!(
        stats.lost_exits, 0,
        "{name}: a walk off a face in the tiles round it came to nothing"
    );
    // The tile's blocks, and each one's ways out with the block each leads
    // into (a block's number is the map's own; the block is the same block
    // in either).
    type Out = (u8, (u16, u16), u16, super::Block);
    let of_tile = |routes: &Routes| -> Vec<(super::Block, Vec<Out>)> {
        let (first, blocks) = routes.tile_blocks(tile);
        blocks
            .iter()
            .enumerate()
            .map(|(k, b)| {
                let mut outs: Vec<Out> = routes
                    .ways_out(first + k as u32)
                    .iter()
                    .filter_map(|way| {
                        let to = routes.block(way.to)?;
                        // Into the tile itself only: the tiles beside it
                        // were made with nothing made round them, and what
                        // steps into them from further off is not in this
                        // making.
                        (to.tile == tile).then_some((way.way, way.from, way.len, *to))
                    })
                    .collect();
                outs.sort_unstable_by_key(|(way, from, len, to)| {
                    (*way, *from, *len, to.x0, to.z0, to.ground, to.band)
                });
                (*b, outs)
            })
            .collect()
    };
    let (made, filed) = (of_tile(&again), of_tile(routes));
    let (tops, ways): (usize, usize) = filed.iter().fold((0, 0), |(tops, ways), (b, outs)| {
        (tops + usize::from(!b.ground), ways + outs.len())
    });
    println!(
        "{name}, tile {tile:?}: {} blocks ({tops} on tops), {ways} ways out within it, {} points of faces gone down round it",
        filed.len(),
        stats.descended
    );
    assert!(
        filed.len() - tops > 20 && ways > 20,
        "tile {tile:?} is no {name} any more ({} blocks, {ways} ways): choose another spot",
        filed.len()
    );
    let same_blocks = made.iter().map(|(b, _)| b).eq(filed.iter().map(|(b, _)| b));
    assert!(
        same_blocks && made == filed,
        "{name}: tile {tile:?} made again has {} blocks and the file has {} (the same blocks: {same_blocks}): \
         how a creature steps or how the map is cut has changed; raise file::MAKER and make the map again ({})",
        made.len(),
        filed.len(),
        file::MAKE_AGAIN
    );
    stats.descended
}
