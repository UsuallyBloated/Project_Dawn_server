//! Makes the route map of the zone this build compiles in (the ground, what
//! stands on it and its waters): the tool behind
//! `docs/design/mob_navigation.md`'s map. Run it in release after any change
//! to the ground, the scenery or the waters, and commit the file it writes:
//!
//! ```text
//! cargo run --release -p projectdawn-server --bin make_routes -- --out crates/projectdawn-server/data/routes.bin
//! ```
//!
//! That floods the whole plate, about two minutes of every core, and walks
//! the map made before it is written, about as long again. It reads nothing
//! but what the binary carries and touches no database.
//!
//! ```text
//! --out <file>            write the map (the whole plate only). It is walked
//!                         first, and a map with a fault is not written
//! --verify                walk the map made, for what is wrong in it (every
//!                         place is one a body stands at, on its block's
//!                         floor and on no face, in the doorways its block
//!                         names; every place of every block steps to its
//!                         neighbours and back; every step of every way out
//!                         is taken; no two blocks hold one place) and, of
//!                         the whole plate's map (not a window's), for what
//!                         it lacks (every step the feet take from a place
//!                         has a way out and comes to a place the map has;
//!                         down every face they step onto, they come off it
//!                         onto places the map has; every place a making
//!                         begins from is in it) and has too much of (every
//!                         block is come to from a place a making begins
//!                         at, by the ways out or down a face); about as
//!                         long again as the making
//! --check <file>          make nothing: read a file, and say whether it is a
//!                         map of this build's ground (with --verify, walk it)
//! --window x0,z0,x1,z1    make the tiles that touch a box of the ground only
//! --threads <n>           how many tiles to flood at once (every core)
//! --spots                 how many of the town's named rooms the map made
//!                         holds and joins to the arrival point, and which
//!                         it does not
//! --floors x0,z0,x1,z1    what the map made holds in a box of the ground: its
//!                         places by height, and the highest blocks
//! --path x0,z0,x1,z1      the blocks a walk between two spots goes through
//! --probe x,z             make nothing: the eight steps a creature's feet
//!                         take at a spot
//! ```
//!
//! `--out` goes with `--threads`, `--spots`, `--floors` and `--path` only,
//! `--check` with `--verify` and `--threads` only, and `--probe` with nothing:
//! an argument that would be passed over is refused, and so is `--out`,
//! `--check`, `--window` or `--threads` given twice (`--floors`, `--path` and
//! `--probe` may be given more than once, and each is acted on), or an
//! argument whose value is the next argument. `--spots`, `--floors` and
//! `--path` tell of the map this run makes, not of a file.

use projectdawn_server::world::obstacles::{self, P2};
use projectdawn_server::world::roam;
use projectdawn_server::world::roam_map::RoamMap;
use projectdawn_server::world::routes::{self, file, make};
use projectdawn_server::world::terrain;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

/// What to print of a walk over a map (`make::walk`).
fn line(walked: &make::Walked, secs: f32) -> String {
    format!(
        "walked: {} places and steps asked in {secs:.1} s, {}{} faults{}",
        walked.asked,
        walked.faults,
        if walked.or_more { " or more" } else { "" },
        if walked.faults as usize > walked.shown.len() {
            format!(" (the first {} shown)", walked.shown.len())
        } else {
            String::new()
        }
    )
}

/// The numbers of an argument such as `--window x0,z0,x1,z1`: as many as
/// `names` has, every one a number. (One that was no number used to be
/// passed over, and the rest read in its place.)
fn numbers(flag: &str, names: &str, value: &str) -> anyhow::Result<Vec<f32>> {
    let want = names.split(',').count();
    let read: Vec<f32> = value
        .split(',')
        .map(|c| c.trim().parse::<f32>())
        .collect::<Result<_, _>>()
        .map_err(|_| anyhow::anyhow!("{flag} {names}: {value:?} is not that"))?;
    anyhow::ensure!(
        read.len() == want && read.iter().all(|v| v.is_finite()),
        "{flag} {names}: {value:?} is not that"
    );
    Ok(read)
}

fn short(digest: &[u8; 32]) -> String {
    digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut window = None;
    let mut threads = std::thread::available_parallelism().map_or(4, |c| c.get());
    let mut paths: Vec<((f32, f32), (f32, f32))> = Vec::new();
    let mut probes: Vec<(f32, f32)> = Vec::new();
    let mut floors: Vec<[f32; 4]> = Vec::new();
    let mut out: Option<PathBuf> = None;
    let mut check: Option<PathBuf> = None;
    let mut verify = false;
    let mut spots = false;
    // The arguments that are given once, as they are met.
    let mut given: Vec<&str> = Vec::new();
    let mut k = 0;
    while k < args.len() {
        if args[k] == "--verify" || args[k] == "--spots" {
            verify |= args[k] == "--verify";
            spots |= args[k] == "--spots";
            k += 1;
            continue;
        }
        let value = args.get(k + 1).map(String::as_str);
        // A value that begins as an argument does is the next argument, and
        // this one was given none. (`--out --verify` wrote the map to a file
        // called `--verify`; the second read of 2026-12-29.)
        if let Some(v) = value.filter(|v| v.starts_with("--")) {
            anyhow::bail!("{} wants a value, and {v} is the next argument", args[k]);
        }
        if ["--out", "--check", "--window", "--threads"].contains(&args[k].as_str()) {
            anyhow::ensure!(
                !given.contains(&args[k].as_str()),
                "{} is given twice",
                args[k]
            );
            given.push(args[k].as_str());
        }
        match (args[k].as_str(), value) {
            ("--floors", Some(v)) => {
                let n = numbers("--floors", "x0,z0,x1,z1", v)?;
                floors.push([
                    n[0].min(n[2]),
                    n[1].min(n[3]),
                    n[0].max(n[2]),
                    n[1].max(n[3]),
                ]);
            }
            ("--out", Some(v)) => out = Some(PathBuf::from(v)),
            ("--check", Some(v)) => check = Some(PathBuf::from(v)),
            ("--window", Some(v)) => {
                let n = numbers("--window", "x0,z0,x1,z1", v)?;
                window = Some((
                    P2::new(n[0].min(n[2]), n[1].min(n[3])),
                    P2::new(n[0].max(n[2]), n[1].max(n[3])),
                ));
            }
            ("--threads", Some(v)) => {
                threads = v
                    .parse()
                    .map_err(|_| anyhow::anyhow!("--threads <n>: {v:?} is no number"))?;
                anyhow::ensure!(threads >= 1, "--threads <n>: at least one");
            }
            ("--probe", Some(v)) => {
                let n = numbers("--probe", "x,z", v)?;
                probes.push((n[0], n[1]));
            }
            ("--path", Some(v)) => {
                let n = numbers("--path", "x0,z0,x1,z1", v)?;
                paths.push(((n[0], n[1]), (n[2], n[3])));
            }
            (other, None) => anyhow::bail!("{other} wants a value, or is no argument of this tool"),
            (other, _) => anyhow::bail!("unknown argument {other}"),
        }
        k += 2;
    }
    // Nothing asked for is passed over: an argument a run would not act on
    // is refused. (`--out` with `--probe` printed the probe, wrote nothing
    // and ended well.)
    let looks = !floors.is_empty() || !paths.is_empty() || spots;
    anyhow::ensure!(
        out.is_none() || (window.is_none() && check.is_none() && probes.is_empty()),
        "--out writes the map of the whole plate: not with --window, --check or --probe"
    );
    anyhow::ensure!(
        check.is_none() || (window.is_none() && probes.is_empty() && !looks),
        "--check reads a file and makes nothing: with --verify and --threads only"
    );
    anyhow::ensure!(
        check.is_none() || verify || !given.contains(&"--threads"),
        "--check walks nothing without --verify: --threads would be passed over"
    );
    // Where the map is to be written is tried before the minutes of making:
    // a path that cannot be written lost the whole run.
    if let Some(path) = &out {
        anyhow::ensure!(
            !path.is_dir(),
            "--out {}: that is a directory",
            path.display()
        );
        let scratch = path.with_extension("bin.tmp");
        std::fs::write(&scratch, b"")
            .and_then(|()| std::fs::remove_file(&scratch))
            .map_err(|e| {
                anyhow::anyhow!("--out {}: cannot be written there: {e}", path.display())
            })?;
    }
    anyhow::ensure!(
        probes.is_empty()
            || (window.is_none() && !verify && !looks && !given.contains(&"--threads")),
        "--probe makes nothing: by itself only"
    );

    let ground = terrain::compiled()
        .clone()
        .with_obstacles(Arc::clone(obstacles::compiled()));
    println!("ground: {}", ground.describe());
    println!("stands on it: {}", ground.obstacles().describe());
    let ours = file::MadeFrom::of(&ground);
    println!(
        "a map of it is made from: ground {}, obstacles {}, waters {}, rules {}",
        short(&ours.ground),
        short(&ours.obstacles),
        short(&ours.waters),
        short(&ours.rules)
    );
    let open = make::doors_open(&ground);
    if let Some((lo, hi)) = window {
        let (min_x, min_z) = ground.min_corner();
        let extent = ground.grid_size() as f32 * ground.cell_size();
        anyhow::ensure!(
            lo.x <= min_x + extent && hi.x >= min_x && lo.z <= min_z + extent && hi.z >= min_z,
            "--window: that box does not meet the plate, which is ({min_x}, {min_z}) to ({}, {})",
            min_x + extent,
            min_z + extent
        );
    }

    // `--probe x,z`: the steps a creature's feet take from the lattice point
    // nearest a spot on the ground, each way and back, and nothing else.
    if !probes.is_empty() {
        for (x, z) in probes {
            for line in make::probe(&open, x, z) {
                println!("{line}");
            }
        }
        return Ok(());
    }
    let began = Instant::now();
    let roam_map = RoamMap::build_from(&ground, &roam::SETTLEMENTS);
    println!(
        "an animal may be put on {:.1}% of it ({:.1} s)",
        roam_map.share() * 100.0,
        began.elapsed().as_secs_f32()
    );
    // Where a making begins: every lattice point of that ground.
    let seed = |x: f32, z: f32| roam_map.roamable(x, z);

    // `--check <file>`: nothing is made.
    if let Some(path) = &check {
        let bytes = std::fs::read(path)?;
        let read = file::parse(&bytes).map_err(anyhow::Error::msg)?;
        println!(
            "{}: {} bytes, {}, hash {}",
            path.display(),
            bytes.len(),
            read.routes.describe(),
            read.hash_hex
        );
        read.made_from.fits(&ground).map_err(anyhow::Error::msg)?;
        println!("it is a map of this build's ground");
        if verify {
            let began = Instant::now();
            let walked = make::walk(&read.routes, &open, &seed, None, threads);
            println!("{}", line(&walked, began.elapsed().as_secs_f32()));
            for line in &walked.shown {
                println!("  {line}");
            }
            anyhow::ensure!(walked.faults == 0, "the map has faults");
            anyhow::ensure!(
                walked.asked > 0 && read.routes.block_count() > 0,
                "the map holds nothing, and nothing was asked of it"
            );
        }
        return Ok(());
    }
    let began = Instant::now();
    let told = |line: &str| println!("  {line} ({:.0} s)", began.elapsed().as_secs_f32());
    let (map, stats) = make::make(&ground, &seed, window, threads, &told);
    let took = began.elapsed().as_secs_f32();
    println!(
        "made on {threads} threads in {took:.1} s: {}",
        map.describe()
    );
    println!(
        "  {} places ({:.1} a block), {} links, {} steps asked ({:.2} us a step on one core)",
        stats.places,
        stats.places as f32 / stats.blocks.max(1) as f32,
        stats.links,
        stats.steps_asked,
        took * threads as f32 * 1e6 / stats.steps_asked.max(1) as f32
    );
    println!(
        "  {} tile floods in {} rounds; {} pairs of blocks are joined one way only; {} blocks in doorways; {} steps out came to nothing",
        stats.floods, stats.rounds, stats.one_way, stats.door_blocks, stats.lost_exits
    );
    println!("  {} lattice points of faces gone down", stats.descended);
    println!(
        "  {} places stand in more doorways than a block names",
        stats.crowded
    );
    // The tile with the most blocks: what a question asked of one tile's
    // blocks (`Routes::locate`, `near`) goes through at the most.
    let mut fullest = ((0i16, 0i16), 0usize);
    let mut k = 0;
    while k < map.block_count() {
        let tile = map.blocks()[k].tile;
        let count = map.blocks()[k..]
            .iter()
            .take_while(|b| b.tile == tile)
            .count();
        if count > fullest.1 {
            fullest = (tile, count);
        }
        k += count;
    }
    let (fx, fz) = routes::point(
        i32::from(fullest.0 .0) * routes::TILE,
        i32::from(fullest.0 .1) * routes::TILE,
    );
    println!(
        "  the fullest tile holds {} blocks (its corner at ({fx:.0}, {fz:.0}))",
        fullest.1
    );
    // The doors some block stands in the doorway of: the ones a route can
    // lead through.
    let mut doors: Vec<u16> = map
        .blocks()
        .iter()
        .flat_map(|b| b.doors)
        .filter(|d| *d != u16::MAX)
        .collect();
    doors.sort_unstable();
    doors.dedup();
    println!(
        "  {} of {} doors have a block in their doorway",
        doors.len(),
        ground.obstacles().door_count()
    );
    // What the blocks are: by the ground they lie on and by their size.
    let limit = terrain::SLOPE_LIMIT_DEG.to_radians().tan() * (1.0 + terrain::SLOPE_SLACK);
    let mut kinds = [(0u64, 0u64); 3];
    let mut sizes = [(0u64, 0u64); 5];
    for b in map.blocks() {
        let (wide, deep) = b.size();
        let area = u64::from(wide) * u64::from(deep);
        let p = map.place_at(&ground, b, b.x0, b.z0);
        let (x, _, z) = make::xyz(p);
        let (gx, gz) = ground.gradient(x, z);
        let kind = if !b.ground {
            2
        } else if (gx * gx + gz * gz).sqrt() > limit {
            1
        } else {
            0
        };
        kinds[kind].0 += 1;
        kinds[kind].1 += area;
        let size = match area {
            1 => 0,
            2..=9 => 1,
            10..=99 => 2,
            100..=999 => 3,
            _ => 4,
        };
        sizes[size].0 += 1;
        sizes[size].1 += area;
    }
    for (name, (blocks, places)) in ["on the ground", "on a face", "on a top"].iter().zip(kinds) {
        println!("  {name}: {blocks} blocks, {places} places");
    }
    for (name, (blocks, places)) in [
        "1 place",
        "2 to 9",
        "10 to 99",
        "100 to 999",
        "1000 and more",
    ]
    .iter()
    .zip(sizes)
    {
        println!("  of {name}: {blocks} blocks, {places} places");
    }

    map.check().map_err(anyhow::Error::msg)?;
    let area: u64 = map
        .blocks()
        .iter()
        .map(|b| u64::from(b.size().0) * u64::from(b.size().1))
        .sum();
    anyhow::ensure!(
        area == stats.places && stats.lost_exits == 0,
        "the cut lost places: {} flooded, {area} in blocks, {} steps out came to nothing",
        stats.places,
        stats.lost_exits
    );
    // A map that is to be kept is walked whether or not it was asked for:
    // nothing the making got wrong is written.
    if verify || out.is_some() {
        let began = Instant::now();
        let walked = make::walk(&map, &open, &seed, window, threads);
        println!("{}", line(&walked, began.elapsed().as_secs_f32()));
        for line in &walked.shown {
            println!("  {line}");
        }
        if window.is_some() {
            println!(
                "  (a window's map is not asked what it lacks: at the window's edge it lacks what lies beyond)"
            );
        }
        anyhow::ensure!(walked.faults == 0, "the map has faults: nothing is written");
        // A map of nothing has no fault in it and is no map of the zone: a
        // change that left an animal nowhere to be put made one, and it was
        // written (the third read of 2026-12-29).
        anyhow::ensure!(
            out.is_none() || (walked.asked > 0 && map.block_count() > 0),
            "the map holds nothing: nothing is written"
        );
    }
    if let Some(path) = &out {
        let bytes = file::encode(&map, &ours);
        // Read back before it is kept: what the server will load is this.
        let read = file::parse(&bytes).map_err(anyhow::Error::msg)?;
        anyhow::ensure!(
            read.routes == map && read.made_from == ours,
            "the file does not read back as the map made"
        );
        let scratch = path.with_extension("bin.tmp");
        std::fs::write(&scratch, &bytes)?;
        std::fs::rename(&scratch, path)?;
        println!(
            "wrote {}: {} bytes, hash {}",
            path.display(),
            bytes.len(),
            read.hash_hex
        );
    }

    // `--floors x0,z0,x1,z1`: the places the map holds in a box, by height
    // (to the half metre), and its highest blocks: how far up a building the
    // flood came.
    for [x0, z0, x1, z1] in floors {
        let mut by_height: std::collections::BTreeMap<i32, u64> = std::collections::BTreeMap::new();
        let mut highest: Vec<(f32, String)> = Vec::new();
        for (i, b) in map.blocks().iter().enumerate() {
            let mut top = f32::MIN;
            let mut inside = 0u64;
            for lz in b.z0..=b.z1 {
                for lx in b.x0..=b.x1 {
                    let (x, y, z) = make::xyz(map.place_at(&open, b, lx, lz));
                    if x < x0 || x > x1 || z < z0 || z > z1 {
                        continue;
                    }
                    inside += 1;
                    *by_height.entry((y * 2.0).round() as i32).or_default() += 1;
                    top = top.max(y);
                }
            }
            if inside > 0 {
                let (x, y, z) = make::xyz(map.place_at(&open, b, b.x0, b.z0));
                highest.push((
                    top,
                    format!(
                        "block {i} at ({x:.2}, {y:.3}, {z:.2}) {}x{} {} ({} ways out)",
                        b.size().0,
                        b.size().1,
                        if b.ground { "ground" } else { "top" },
                        map.ways_out(i as u32).len()
                    ),
                ));
            }
        }
        println!("floors in ({x0}, {z0}) to ({x1}, {z1}):");
        for (half, places) in &by_height {
            println!("  {:>7.1} m: {places} places", *half as f32 * 0.5);
        }
        highest.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, line) in highest.iter().take(12) {
            println!("  {line}");
        }
    }

    // `--spots`: the town's named rooms, landings and lookouts
    // (`data/town_rooms.txt`, written beside the obstacle file): which of
    // them are places of the map that a walk from the arrival point comes to.
    if spots {
        const ROOMS: &str = include_str!("../../data/town_rooms.txt");
        let start = projectdawn_server::world::STARTER_SPAWN;
        let (sx, sy, sz) = make::xyz(start);
        let arrival = make::spot(sx, open.support(sx, sz, sy, 0.5), sz);
        let home = map.near(&open, arrival, 1.0).map(|(block, _)| block);
        let mut seen = vec![false; map.block_count()];
        if let Some(home) = home {
            seen[home as usize] = true;
            let mut queue = std::collections::VecDeque::from([home]);
            while let Some(i) = queue.pop_front() {
                for way in map.ways_out(i) {
                    if !seen[way.to as usize] {
                        seen[way.to as usize] = true;
                        queue.push_back(way.to);
                    }
                }
            }
        }
        let (mut all, mut missed) = (0, Vec::new());
        let mut building = "";
        for line in ROOMS.lines() {
            let mut words = line.split(' ');
            match words.next() {
                Some("building") => building = words.next().unwrap_or(""),
                Some("spot") => {
                    let p: Vec<f32> = words
                        .by_ref()
                        .take(3)
                        .filter_map(|v| v.parse().ok())
                        .collect();
                    let what: Vec<&str> = words.collect();
                    if p.len() != 3 {
                        continue;
                    }
                    all += 1;
                    match map.near(&open, make::spot(p[0], p[1], p[2]), 0.35) {
                        Some((block, _)) if seen[block as usize] => {}
                        Some(_) => missed.push(format!(
                            "{building}: {} at ({}, {}, {}): a place of the map, not walked to",
                            what.join(" "),
                            p[0],
                            p[1],
                            p[2]
                        )),
                        None => missed.push(format!(
                            "{building}: {} at ({}, {}, {}): no place of the map",
                            what.join(" "),
                            p[0],
                            p[1],
                            p[2]
                        )),
                    }
                }
                _ => {}
            }
        }
        println!(
            "named spots: {} of {all} walked to from the arrival point ({} blocks of {} are)",
            all - missed.len(),
            seen.iter().filter(|s| **s).count(),
            seen.len()
        );
        for line in &missed {
            println!("  {line}");
        }
    }

    // `--path x0,z0,x1,z1`: the blocks a walk from one spot on the ground to
    // another goes through, fewest blocks first, for looking at where a way
    // leads.
    for ((x0, z0), (x1, z1)) in paths {
        let spot = |x: f32, z: f32| {
            let y = ground.ground(x, z);
            map.locate(&ground, make::spot(x, y, z))
        };
        let (Some(from), Some(to)) = (spot(x0, z0), spot(x1, z1)) else {
            println!(
                "path ({x0}, {z0}) to ({x1}, {z1}): in the map: {} and {}",
                spot(x0, z0).is_some(),
                spot(x1, z1).is_some()
            );
            continue;
        };
        const UNSEEN: u32 = u32::MAX;
        let mut before = vec![UNSEEN; map.block_count()];
        let mut queue = std::collections::VecDeque::from([from]);
        before[from as usize] = from;
        while let Some(i) = queue.pop_front() {
            if i == to {
                break;
            }
            for way in map.ways_out(i) {
                if before[way.to as usize] == UNSEEN {
                    before[way.to as usize] = i;
                    queue.push_back(way.to);
                }
            }
        }
        if before[to as usize] == UNSEEN {
            println!("path ({x0}, {z0}) to ({x1}, {z1}): no way");
            continue;
        }
        let mut chain = vec![to];
        let mut at = to;
        while before[at as usize] != at {
            at = before[at as usize];
            chain.push(at);
        }
        chain.reverse();
        println!("path ({x0}, {z0}) to ({x1}, {z1}): {} blocks", chain.len());
        let mut last_tile = None;
        for (k, i) in chain.iter().enumerate() {
            let Some(b) = map.block(*i) else { continue };
            if last_tile == Some(b.tile) && k + 1 != chain.len() {
                continue;
            }
            last_tile = Some(b.tile);
            let p = map.place_at(&ground, b, b.x0, b.z0);
            let (x, y, z) = make::xyz(p);
            println!(
                "  {k:>6}: block {i} tile {:?} at ({x:.1}, {y:.1}, {z:.1}) {}x{} {}",
                b.tile,
                b.size().0,
                b.size().1,
                if b.ground { "ground" } else { "top" }
            );
        }
    }
    Ok(())
}
