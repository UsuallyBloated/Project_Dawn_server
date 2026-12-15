//! A voyage built from the fuzzer's bytes: a small basin round a town
//! (fields, hills, crags, pits under a lake, columns, crates, thin walls,
//! decks), four players with a vehicle's deed each, then ticks of the real
//! vehicle steps, the real message handler and the real body step
//! (`world::fuzzing::vehicle_voyage`) while they summon, board, steer into
//! and over things, change seats, get off, are hurt, die, quit, lose their
//! deeds and are ported. After every tick each vehicle must be where a
//! vehicle may be (inside the zone, out of every solid, between its floor and
//! its ceiling), having gone no further than its kind allows through nothing
//! solid; seats and bodies must agree; a seat must have been taken only by
//! someone who might; and whoever left one must be on the ground at a spot a
//! body may be set down on, unhurt unless they let their own deed go in the
//! air. A panic is a way through a wall or out of the zone on a vehicle, a
//! seat taken out of a fight, or a body left where no foot reaches.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    projectdawn_server::world::fuzzing::vehicle_voyage(data);
});
