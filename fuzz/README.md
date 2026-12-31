# Fuzz targets

`cargo fuzz` runs a target for as long as you let it, feeding it millions of
generated inputs and keeping the ones that reach new code. Here each input is
a client message handled by the server's real message handler, the code the
2026-10-23 chat crash lived in. A panic is the finding: it is a bug any client
could trigger (the server drops that player since 2026-11-02; before that it
went down for everyone).

| Target | Input |
|---|---|
| `handle_arbitrary` | A well-formed message of any type, built from the bytes. The useful one. |
| `decode_and_handle` | Raw bytes as they arrive on the wire, decoded first. Mostly exercises the decoder. |
| `wire` | Datagrams and packets, whole, torn and made up, through the world's real socket over the loopback: from a stranger, from somebody half way through logging in, and from a logged-in client with the network library taken off it. An honest player stands by. |
| `bank_sitting` | A character at the banker (bags, hand, both vaults) and a run of moves, destroys and bank intents, through the real item-vault step. |
| `walk` | A small ground with solids on it, half the time partly under water, and a GM stood there, then ticks of the real movement step and the breath step under Moves, silences, flight, flings, deaths and dropped links. |
| `mob_chase` | A small ground with solids, water and a tall perch or two, a wounded mob set on a player who stands on the ground or on a top, then ticks of the mob's real AI step. |
| `mob_keep_away` | The same grounds with a wide deck to walk under, and one or two players kept to places the mob can never reach them in: on the move, striking whenever a blow would land, and using what else a player has (a taunt, a step within its reach and out again, a moment in the open, a stun, a mez, a root, a snare). |
| `mob_ring` | The mob soak's grounds, or an open plate, with two to ten mobs set on one player or two, then ticks of every mob's real AI step and of the making of room, while the players step aside, shuffle, step back from a mob on its walk, go elsewhere and hop, and the mobs are held, snared and taunted. |
| `mob_way_round` | One of sixteen small grounds with a route map of its own (fences to hop, a deck up a stair, houses with doors, a pond, a ledge), one to nine mobs set on one or two players who go from place to place by the ways a mob's own walk does not follow, shut doors behind them, draw the mobs off each other and hold them; then ticks of every mob's real AI step and of the tick's answers to those that ask for a route. |
| `vehicle_voyage` | A basin round a town with solids and sometimes a lake, four players with a vehicle's deed each, then ticks of the real vehicle steps while they summon, board, steer into and over things, change seats, walk and jump about a deck, get off, are hurt, die, quit, lose their deeds and are ported. |

The first two look for panics in the message handler, which only queues most
intents, and send every message from a client still in the lobby too, where
nothing but entering the world may come of it. `bank_sitting` goes where a
bank intent is applied (`tick/banking.rs`) and holds every step to rules of
its own: no item made or lost, every changed store marked for saving, the
ledger rows exactly what crossed into and out of each vault, and each vault
what a save and a load of it give back. A failure there is a dupe or a loss,
not only a crash.

`wire` goes underneath the messages (`transport.rs`): whatever is let
through to the network libraries must not panic one, and the honest player who
was there all along is still heard at the end. A failure there is one datagram
that ends the world for everybody (three were found on 2026-12-31).

`walk` goes where a Move is taken (`tick/movement.rs`) and holds every tick
to the rules of where a body may be: on the plate it stood on, on or above
the ground, out of every solid, no faster than a run, up no face and down
none unhurt, the dead still, a flier inside its speed and under its
ceiling, and a fall costing exactly what its height costs unless water at
least two metres deep takes it. In the water: between the bed and the
floating height, no faster than its Swimming skill's share of a run, out only
onto ground a walker could step onto, its air used with its head under and
never otherwise, and the drowning 10 and doubling every two seconds. A failure
there is a way off the map, through a wall, up a cliff, out of a fall, across
the top of a lake or through a dive on one breath.

`mob_chase` goes where a mob takes its step (`entity.rs`, the chase and the
walk home) and holds every tick to the rules of where a mob may be: out of
every solid and every water it cannot wade, on a floor it stepped onto,
swinging only within reach; a chase it cannot finish ends within the stuck
clock's bound, and a walk home ends at home, healed. A failure there is a
perch to kill from: a mob that neither reaches its target nor gives up.

`mob_keep_away` holds the same step to what a place out of a mob's reach is
worth. Where the mob can ever get to is mapped first, by a flood of its own
steps; the players are kept out of reach of all of it (on tops, in the water,
over a cliff, behind a wall) and never stand still for long. From the first
tick the mob is held, or is turned aside on its way to somebody up on a thing,
or is turned off one of them onto the other, their blows land for one second in
all, whatever they do to it, until it has swung at one of them or had one in the
open to run at for a second, and it goes home. (Those signs are the soak's own:
a mob whose clock never started was passed over when it went by that alone. What
is left to a mob on its way over ground that has not stopped it yet is in the
soak's header.) A fight in which a closer look finds the mob a way to one of them
is passed over, and counted. A failure there is a place to kill from.

`mob_way_round` goes where a mob takes a route over the map
(`entity/route.rs`, `routes/search.rs`) and holds every tick to rule C5 as
`mob_keep_away` does, with players who go where only a route follows: in one
hold no more than a second of blows from people the mob's own walk does not get
it to; and to the route's own rules: on one only in a chase, every corner
within its leash of whoever it leads to, whole again when it has walked its
routes as long as it takes to give up, questions no more than twice a second,
a tick's searches within what a tick may spend.

`mob_ring` goes where mobs that strike at one target make room for one
another (`entity/spread.rs`) and holds every tick to its rules: only a mob
that is striking and not held steps aside, by steps its own feet take and
take back, a walk's pace and no faster, never out of its reach, off its
footing, off the plate, into a doorway or into the water; it gives way only
to those that were at its target before it, for a place that is none of
theirs and that it faces its target from; nothing of what holds a mob or
times its swings is touched; a hop on the spot moves nobody; no tick asks
more of the walking rule than a tick may; a ring left alone comes to rest;
and five or fewer round somebody on open, level ground all end clear of one
another. A failure there is a mob walked onto a perch or out of a fight, or
a way for a player to move mobs about.

`vehicle_voyage` goes where a vehicle is summoned, boarded, flown and ended
(`tick/vehicles.rs`, `vehicles.rs`) and holds every tick to the rules of a
vehicle: its hull inside the zone, out of every solid and between its floor
and its ceiling, moved no further than its kind's speed through nothing solid;
seats and bodies agreeing; a seat taken only by the living, on the ground, out
of a fight, within reach along a clear run; whoever walks a deck inside its
outline, on something and out of everything that stands on it, wherever the
vehicle goes; whoever leaves one set down on bare ground a foot reaches,
unhurt unless they let their own deed go in the air; and nothing done from a
seat that a seat refuses. A failure there is a way through a wall or out of
the zone, a seat taken to leave a fight, or a body left where no foot reaches.
`PD_SOAK_TRACE=1` with `PD_SOAK_VOYAGE_HEX=<bytes>` on the seeded test prints
one voyage tick by tick.

The entry points are `crates/projectdawn-server/src/world/fuzzing.rs` and the
files under `world/fuzzing/`, built only with the server's `fuzzing` feature,
so none of it reaches the deployed server. The same code runs as short seeded
soaks in every `cargo test`
(`random_client_messages_never_panic_the_handler`,
`random_bank_sittings_never_make_or_lose_an_item`,
`random_walks_never_break_the_rules_of_where_a_body_may_be`,
`random_chases_never_break_the_rules_of_a_fight_with_a_mob`,
`random_keep_aways_are_worth_one_second`,
`random_rings_never_break_the_rules_of_making_room`,
`random_voyages_never_break_the_rules_of_a_vehicle`); this folder is the
long, coverage-guided version.

## Running

Needs the nightly toolchain and `cargo-fuzz`:

```
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz --locked
```

Then, from the repository root (not this folder):

```
cargo +nightly fuzz run handle_arbitrary -- -max_total_time=600
```

`-max_total_time` is in seconds; leave it off to run until Ctrl-C. A crash
stops the run and saves its input under `fuzz/artifacts/handle_arbitrary/`;
`cargo +nightly fuzz run handle_arbitrary <that file>` replays it.

**Linux (the R720 or WSL) runs it as is.** On Windows the build needs the
64-bit AddressSanitizer runtime, which comes with Visual Studio's "C++
AddressSanitizer" component (the Visual Studio Installer, Individual
components). Without it the link fails on `clang_rt.asan_dynamic_runtime_thunk`;
`--sanitizer none` does not help on Windows (the coverage counters do not
link). The server forbids unsafe code, so the sanitizer itself finds nothing
extra here: the run is looking for panics.

`target/`, `corpus/` and `artifacts/` are not committed.
