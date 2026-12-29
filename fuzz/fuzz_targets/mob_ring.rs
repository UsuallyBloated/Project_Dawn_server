//! A ring built from the fuzzer's bytes: a small ground (shelves, hills,
//! cliffs, solids, crates, bridges, water, a tall perch or two, a wall with a
//! door), two to six mobs set on one player who stands, steps aside or goes
//! elsewhere, and now and then a mob rooted, stunned or mezzed; then ticks of
//! every mob's real AI step and of the making of room
//! (`world::fuzzing::mob_ring`). After every tick each mob must be where a mob
//! may be; the making of room must have moved only mobs that were striking,
//! left each within its reach, on its footing, out of doorways and water,
//! changed nothing of what judges whether a mob can get to its target, and a
//! ring left alone must come to rest. A panic is a way to move a mob where a
//! player wants it, or a ring that fidgets for good.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    projectdawn_server::world::fuzzing::mob_ring(data);
});
