//! A fight built from the fuzzer's bytes with a mob that can never get to the
//! people it is after: a small ground (shelves, hills, cliffs, solids, water, a
//! tall perch or two, a wide deck to walk under), one or two players kept to
//! places out of its reach, standing, walking, running, swimming and hopping as
//! the bytes say and striking whenever a blow would land
//! (`world::fuzzing::mob_keep_away`). A panic is a place somebody can kill a mob
//! from at no risk: one worth more than the evade rule's one second.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    projectdawn_server::world::fuzzing::mob_keep_away(data);
});
