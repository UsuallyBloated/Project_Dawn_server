//! The other half of the evade rule, held on the real zone: a mob that can get
//! to somebody is open to them on the way.
//!
//! The keep-away soak (`keep_away.rs`) says what a place out of a mob's reach is
//! worth. A rule that made every mob evade would pass it. Here a mob is set
//! down anywhere on the zone's own walkable ground, among its own rocks, trees
//! and walls, on somebody ten to twenty-eight metres off who stands (an archer,
//! a caster) or runs and then stands, and what is counted is how often it gets
//! there and how much of the way it cannot be hit.
use super::mobs::template;
use super::*;
use crate::world::entity::{EnemyState, Entity};
use rand::{Rng, SeedableRng};

#[derive(Default, Debug)]
struct Sum {
    chases: u32,
    reached: u32,
    gave_up: u32,
    /// Ticks the two could see each other, of the chases in which it got
    /// there, and those of them it spent evading.
    in_sight: u64,
    evading: u64,
    /// The time those took, all told.
    ticks: u64,
    /// The same two of the chases it gave up or ran out of time in, which a
    /// share of the others alone says nothing about.
    lost_in_sight: u64,
    lost_evading: u64,
}

impl Sum {
    fn reached_share(&self) -> f64 {
        f64::from(self.reached) / f64::from(self.chases.max(1))
    }

    fn evading_share(&self) -> f64 {
        self.evading as f64 / self.in_sight.max(1) as f64
    }

    fn lost_evading_share(&self) -> f64 {
        self.lost_evading as f64 / self.lost_in_sight.max(1) as f64
    }
}

/// A mob that can walk to somebody gets there, and is open nearly all the way.
/// (On the same 3,000 pairs the rule before 2026-12-22's and this one ended
/// every chase alike. What changed is the share of the way a mob evades among
/// solids: one tick in 100 after somebody standing, one in 150 after somebody
/// running, where it was one in 240 and one in 280; in the open next to none,
/// before and after.) More on request:
/// `PD_ZONE_CHASES=4000 cargo test --release a_mob_that_can_walk -- --nocapture`.
#[test]
fn a_mob_that_can_walk_to_somebody_is_open_on_the_way() {
    let terrain = crate::world::terrain::compiled()
        .clone()
        .with_obstacles(crate::world::obstacles::compiled().clone());
    let map =
        crate::world::roam_map::RoamMap::build_from(&terrain, &crate::world::roam::SETTLEMENTS);
    let mut rng = rand::rngs::StdRng::seed_from_u64(20261222);
    let start = Instant::now();
    let on = |x: f32, z: f32| Vec3f {
        x,
        y: terrain.ground(x, z),
        z,
    };
    let ok = |x: f32, z: f32| {
        map.roamable(x, z)
            && terrain.float_height(x, z).is_none()
            && terrain.obstacles().is_free_at(
                P2::new(x, z),
                BODY_RADIUS,
                Span::on_foot(terrain.ground(x, z)),
            )
    };
    let pairs = std::env::var("PD_ZONE_CHASES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(400, |asked| asked.max(400));
    // Somebody standing, in the open and among solids; somebody running, the
    // same.
    let mut sums: [Sum; 4] = Default::default();
    let mut done = 0;
    while done < pairs {
        let (x, z) = (
            rng.gen_range(-1900.0..1900.0f32),
            rng.gen_range(-1900.0..1900.0f32),
        );
        // The zone's own mobs run at 1.8 to 4.5 m/s.
        let speed = [1.8f32, 2.4, 3.2, 3.6, 4.2, 4.5][rng.gen_range(0..6)];
        let far = rng.gen_range(10.0..28.0f32);
        let toward = rng.gen_range(0.0..std::f32::consts::TAU);
        let (px, pz) = (x + toward.cos() * far, z + toward.sin() * far);
        let seed: u64 = rng.gen();
        if !ok(x, z) || !ok(px, pz) {
            continue;
        }
        done += 1;
        let among = among_solids(&terrain, (x + px) * 0.5, (z + pz) * 0.5);
        for runs in [false, true] {
            let mut dice = rand::rngs::StdRng::seed_from_u64(seed);
            let mut her = on(px, pz);
            let mut mob = Entity::from_spawn(0, on(x, z), template(speed, 10.0), start);
            mob.threat.insert(1, 10.0);
            mob.target = Some(1);
            mob.transition(EnemyState::Chase, start);
            let sum = &mut sums[usize::from(runs) * 2 + usize::from(among)];
            sum.chases += 1;
            let (mut in_sight, mut evading, mut there) = (0u64, 0u64, false);
            let mut heading = toward;
            for tick in 0..1_200u32 {
                let now = start + TICK_DT * (tick + 1);
                // A runner goes for twenty seconds, a second at a time, more
                // or less away from it, and then stands.
                if runs && tick < 400 {
                    if tick % 20 == 0 {
                        let away = (her.z - mob.pos.z).atan2(her.x - mob.pos.x);
                        heading = away + dice.gen_range(-1.2..1.2f32);
                    }
                    let (nx, nz) = (her.x + heading.cos() * 0.25, her.z + heading.sin() * 0.25);
                    if ok(nx, nz) {
                        her = on(nx, nz);
                    } else {
                        heading += dice.gen_range(0.8..2.4f32);
                    }
                }
                let _ = mob.tick_ai(&[(1, her)], &[], &[], TICK_DT.as_secs_f32(), now, &terrain);
                match mob.state {
                    EnemyState::Attack => {
                        there = true;
                        sum.reached += 1;
                        sum.ticks += u64::from(tick);
                        break;
                    }
                    EnemyState::Chase => {}
                    _ => {
                        sum.gave_up += 1;
                        break;
                    }
                }
                if terrain.can_see(mob.pos, her) {
                    in_sight += 1;
                    evading += u64::from(mob.is_evading(now));
                }
            }
            if there {
                sum.in_sight += in_sight;
                sum.evading += evading;
            } else {
                sum.lost_in_sight += in_sight;
                sum.lost_evading += evading;
            }
        }
    }
    for (who, s) in [
        "standing, in the open",
        "standing, among solids",
        "running, in the open",
        "running, among solids",
    ]
    .iter()
    .zip(&sums)
    {
        println!(
            "{who}: {} chases, it got there in {:.1}%, gave up {:.1}%; evading {:.2}% of the ticks \
             in sight of those ({:.2}% of the others), {:.1} s on the way",
            s.chases,
            100.0 * s.reached_share(),
            100.0 * f64::from(s.gave_up) / f64::from(s.chases.max(1)),
            100.0 * s.evading_share(),
            100.0 * s.lost_evading_share(),
            s.ticks as f64 * 0.05 / f64::from(s.reached.max(1)),
        );
    }
    let [open, among, open_running, among_running] = &sums;
    assert!(
        open.chases > 150 && among.chases > 60,
        "{} pairs in the open and {} among solids",
        open.chases,
        among.chases
    );
    // Somebody standing: it gets there, and a blow lands nearly all the way.
    assert!(open.reached_share() > 0.95, "{open:?}");
    assert!(among.reached_share() > 0.85, "{among:?}");
    assert!(open.evading_share() < 0.005, "{open:?}");
    assert!(among.evading_share() < 0.02, "{among:?}");
    // Somebody running draws it round things, and it is held more; and one it
    // loses is one it may be struck by all the same, on the way.
    assert!(open_running.reached_share() > 0.5, "{open_running:?}");
    assert!(among_running.reached_share() > 0.4, "{among_running:?}");
    assert!(open_running.evading_share() < 0.01, "{open_running:?}");
    assert!(among_running.evading_share() < 0.03, "{among_running:?}");
    assert!(open_running.lost_evading_share() < 0.03, "{open_running:?}");
    assert!(
        among_running.lost_evading_share() < 0.10,
        "{among_running:?}"
    );
}

/// Whether there are solids to go round within twelve metres of a point: six
/// or more of the spots a metre and a half apart there have no room to stand.
fn among_solids(terrain: &Terrain, x: f32, z: f32) -> bool {
    let mut blocked = 0;
    for i in -8..=8 {
        for k in -8..=8 {
            let (qx, qz) = (x + i as f32 * 1.5, z + k as f32 * 1.5);
            let feet = Span::on_foot(terrain.ground(qx, qz));
            blocked += usize::from(!terrain.obstacles().is_free_at(
                P2::new(qx, qz),
                BODY_RADIUS,
                feet,
            ));
        }
    }
    blocked >= 6
}
