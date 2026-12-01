//! A walk built from the fuzzer's bytes: a small ground (shelves, hills,
//! cliffs, solids on it and at its edge), a GM stood on it, then ticks of the
//! real movement step under Moves of any direction, silences, flight, flings,
//! deaths and dropped links (`world::fuzzing::walk`). After every tick the body
//! must be on the plate it stood on, on or above the ground, out of every
//! solid, no faster than a run, up no face and down none unhurt, and a fall
//! must cost what its height costs. A panic is a way off the map, through a
//! wall, up a cliff or out of a fall that any client could find.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    projectdawn_server::world::fuzzing::walk(data);
});
