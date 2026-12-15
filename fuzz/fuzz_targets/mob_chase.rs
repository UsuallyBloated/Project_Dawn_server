//! A chase built from the fuzzer's bytes: a small ground (shelves, hills,
//! cliffs, solids, crates, bridges, water and a tall perch or two), a wounded
//! mob set on a player who stands on the ground or on a top and moves now and
//! then, then ticks of the mob's real AI step (`world::fuzzing::mob_chase`).
//! After every tick the mob must be out of every solid it meets and every
//! water it cannot wade, on a floor it stepped onto, swinging only within
//! reach; a chase it cannot finish must end within the stuck clock's bound,
//! and a walk home at home, healed. A panic is a perch a mob cannot leave, a
//! wall it walks through or a fight it cannot win or end: a place any player
//! could kill from.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    projectdawn_server::world::fuzzing::mob_chase(data);
});
