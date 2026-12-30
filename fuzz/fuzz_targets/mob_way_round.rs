//! A fight round something, built from the fuzzer's bytes: one of sixteen small
//! grounds with a route map (a fence a body's hop high, a deck up a stair, a
//! house with a door or two, a pond, a ledge), one to nine creatures and one or
//! two players who go from place to place by the ways the creatures' own walk
//! does not follow, with whatever holds a creature now and then; then ticks of
//! every creature's real AI step and of the tick's answers to those that ask
//! for a route (`world::fuzzing::mob_way_round`). In every tick a creature must
//! be where one may be; open for no more than a second of a hold to people its
//! own walk does not get it to; on a route only in a chase, within its leash of
//! whoever it leads to, and whole again after so long on one; and a chase of
//! somebody who stands still must end. A panic is a place to kill from.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = projectdawn_server::world::fuzzing::mob_way_round(data);
});
