# Flaky integration tests — `tests/world_two_clients.rs` (since 2026-11-01, `tests/world/`)

**Status: RESOLVED 2026-09-16 (commits `ebb161f` + `96c6036`), with the one
remaining varier root-caused 2026-10-01 (`3523bd1` + `30f0474`). The suite runs
fully green, 59/59, four consecutive times.** The sections below are kept as the
record of how the understanding evolved; the newest update describes the current
state.

---

## Update 2026-12-30: a sixth sign-up, and pauses counted from the answer

`feign_death_is_rolled_told_and_held_until_a_move` failed once in a full run. It signs up a fresh
monk for each try at the 80% roll, up to six, and one address may sign up five times a minute: five
failed rolls in a row, one run in three thousand, and the sixth monk was refused. The sixth waits
for its minute now. A test that needs many characters makes them on one account
(`db::create_character`, then `request_world_token`), which no limiter counts.

And for a test that swings: count the pause to the next swing from the ANSWER to the last one, not
from when it was sent. A swing the server reads 150 ms late, followed by one read on time, is a
swing too soon, and the rate limiter drops it without a word.

## Update 2026-10-01 — the last varier had a cause too

`charm_converts_enemy_to_pet` was the one test still seen varying under load
after the 09-16 fix (09-29, 09-30, twice on 10-01), always passing alone. It was
mechanism 2 below again, missed on 09-16: the test waited for a skeleton's hit,
then cast the 2.0 s Charm while that skeleton kept swinging every 2.5 s, so the
cast completed about 0.2 s before the next swing and any stretch of the test
loop landed a hit mid-cast and rolled the ~70% interrupt. It now charms a
dev-spawned mob that never swings, and a second test,
`charm_converts_a_camp_mob_that_is_fighting_someone_else`, keeps the in-play
case (a spawner-owned mob mid-fight) with the mob fighting a SECOND client, so
nothing swings at the caster.

A third lesson from the same day, for anyone writing a harness test: **do not
let distance depend on wall-clock time.** The server integrates movement in
real time, so a loop of N `send_move` calls covers more ground when the loop
runs slow. A test that walked 41 m in a quiet run walked far enough to stray
into a camp in a loaded one and was interrupted by a mob. Seed positions through
the `characters` table (`set_char_pos`) instead of walking, and when a walk is
the point, make the outcome insensitive to how far it went.

**There is no known-flaky test.** Any failure is a real failure.

---

## Update 2026-09-16 — the residue was never load sensitivity

The phase 4 camp-layout replacement broke seven tests at once, and the triage
that followed found the real mechanisms behind the long-standing "flaky
residue". Three, none of them CPU contention:

1. **One hardcoded walk, shared by eight tests.** Every camp-walking test aimed
   at the old camp 0's `[20, 0, 5]` spawn, so any layout or AI drift moved all
   of them at once. They now aim at a spawn the camp data *designates* for the
   harness: the Bonepile's `[-16, -14]`, the one ring 1 spawn whose aggro circle
   overlaps no other (exactly ONE slow skeleton pulls), and ring 1 placement
   keeps clear of the harness's +X/-X walking corridors (rule recorded in
   `zone_camps.toml`).
2. **Casting under fire is a coin flip by construction.** Track 19A rolls ~70%
   interrupt per hit taken at channeling 0. The 2026-06-15 notes below had
   *already identified this* for `pet_command…` (and it got a summon-first
   reorder), but `pet_attacks…` and `pet_pulls…` still summoned while a skeleton
   swung at them, and the AOE test stood through a 2.5 s cast in melee. Fixes:
   the two remaining summon-first reorders, and the AOE test now **dev-spawns
   its victim after the cast bar has already run** (new `send_dev_spawn` helper
   + the `is_gm` DB-grant flow from `is_gm_gates_dev_commands`), so an interrupt
   is impossible rather than unlikely.
3. **Bare multi-second sleeps starved the client socket.** During a
   `tokio::time::sleep(3100)` the harness client services nothing while the
   world fans 20 Hz enemy positions at it; the OS buffer overflows and datagrams
   carrying RELIABLE channel slices drop faster than renet's 150 ms resend can
   land between 50 ms ticks. The server log proved a `PetSpawn` was sent that
   the client never saw inside a 3 s wait. All eleven cast-bar sleeps are now
   `pump_for` (sleep while ticking the transport), and `wait_for` loudly reports
   a mid-wait renet disconnect instead of presenting it as a silent timeout.

Also fixed in the same pass, *production* code: `spawn_points.rs` backdated
`now - respawn_secs` to make first spawns immediately due, which underflows the
Instant epoch on a freshly booted machine and silently delayed a camp's FIRST
spawn by its full timer (a 600 s named den = ten minutes after every boot-time
systemd start). The spawner stores the due time directly now.

**Practical rule, final form: there is no known-flaky list anymore.** Any
failure is a real failure. The harness has opt-in server tracing for triage:
`RUST_LOG=info cargo test ... -- --nocapture` (a `try_init` subscriber in
`start_both`).

---

## Update 2026-08-11 — most of this was NOT flakiness

Between roughly 2026-07-20 and 2026-08-11 this suite sat at a **stable**
`29 passed; 13 failed`. The *same* 13 failed in parallel, with `--test-threads=1`,
and on a stashed tree — which is the opposite of the varying set described below.
That stability was the tell: it was **stale test fixtures**, not timing.

The file was last edited 2026-07-19 and three server changes landed after it:

| Cause | Tests | What the test assumed |
|---|---|---|
| CastSpell class/level gate (`a96826d`) | 11 | that a **level 1** character could cast Healing Wave (min 4), Summon Skeleton (6), Inferno (12), Charm (20). Three also cast a **Shaman-only** spell as a Cleric. |
| Melee swing-rate limit (`335b5b1`) | 1 | that 10 Attacks in one frame all land. The limiter correctly drops 9 as forgery. |
| `meditate` casting skill (`d97031a`) | 1 | that there are 6 casting keys. There are 7. |

**The server was correct in every case.** The tests were asserting pre-gate
behavior. Fixed by teaching the fixtures about the gates: a `set_char_level`
helper (which also tops up mana, since the loader recomputes `max_mp` from level
but carries current `mp` over), Shaman casters for the Shaman-only spell, paced
swings, and an updated key count.

Two timing weaknesses surfaced while fixing those and were also corrected: a test
that started a 3 s summon **while being hit** (Track 19A's on-hit interrupt made
that unwinnable — the chance never drops below 10% even at max channeling), and a
2 s approach walk that only clipped camp 0's aggro radius.

### What "green" looks like now
39 to 42 of 42, and a **fully green run is reachable** (previously the ceiling was
29). The residue is three enemy-AI-aggro tests that are genuinely load-sensitive
and vary run to run, all of which pass in isolation:

- `aoe_spell_damages_nearby_enemies`
- `pet_attacks_owners_target`
- `pet_pulls_aggro_via_threat_reaggro`

**Practical rule: a failure OUTSIDE those three is a real regression.** That is
the property the suite lost for three weeks and has now got back. Re-run, or run
the named test in isolation, before blaming a change.

> **SUPERSEDED — do not use the rule in the paragraph above.** It was already
> corrected on 2026-08-23, when FIVE distinct tests were seen failing under load
> in one sitting (the three named here plus `charm_converts_enemy_to_pet` and
> `player_attack_kills_enemy_and_corpse_despawns`), each passing alone; an A/B
> proved it was not a regression because the clean tree failed too, with a
> different subset each run. Naming a fixed list cuts both ways: it sends you
> chasing a phantom when an unlisted test fails, and it invites waving away a
> genuine regression as "probably flake". **The live rule is: a failure that
> reproduces IN ISOLATION is real; a failure that passes alone is
> load-sensitivity, whichever test it is.** After the 2026-09-16 fix the suite
> runs green and the only test still observed varying under load is
> `charm_converts_enemy_to_pet` (2026-09-29, 2026-09-30 — passes alone both
> times).

The original 2026-06-15 analysis below still describes that residue accurately.

---

## Original notes (2026-06-15)

**Status: known tech debt, deferred.** Not a gameplay bug; the
features under test work. This is test-harness fragility. Recorded so a failing
`world_two_clients` run isn't mistaken for a regression.

## Symptom
Running the full `world_two_clients` suite, a small, **varying** subset of the
pet/AOE tests fails each run:

| Run | Failures |
|---|---|
| clean HEAD | `pet_command_attack_locks_onto_target`, `pet_attacks_owners_target` |
| run A | `pet_pulls_aggro_via_threat_reaggro`, `aoe_spell_damages_nearby_enemies`, `pet_command…` |
| run B | `pet_pulls_aggro…`, `pet_command…`, `pet_attacks_owners_target` |

A *changing* failure set on identical code = non-determinism, not a logic bug.

## Verification (run each in isolation, own process)
- `pet_pulls_aggro_via_threat_reaggro` → **passes** solo
- `aoe_spell_damages_nearby_enemies` → **passes** solo
- `pet_attacks_owners_target` → **passes** solo
- `pet_command_attack_locks_onto_target` → **~1 in 5** solo (4 fail / 1 pass over 5 runs);
  the one pass completed the whole chain (summon → PetSpawn → ATTACK command → pet hits
  the enemy for 8), proving the **feature works**.

## Root causes (test-side, not gameplay)
1. **Runtime contention.** ~40 integration tests run concurrently on one tokio
   runtime. The harness polls with `wait_for(channel, timeout, pred)` — tick the
   client every 50 ms, drain messages, check predicate, give up after a fixed
   window (usually 3 s). Under CPU/scheduler saturation the server tick + UDP
   delivery drift past the deadline → `wait_for` returns `None` → `.expect()` panics.
   This explains the 3 tests that pass cleanly solo.
2. **`pet_command_attack_locks_onto_target` is extra-flaky for a real reason:** it
   waits for the enemy to *hit the player*, then casts the 3 s Summon Skeleton
   **while being attacked**. The incoming-damage cast-interrupt (`skills.rs` Track
   19A — 70 % interrupt at casting skill 0, and the fresh test Necromancer has ~0)
   cancels the summon most of the time → no `PetSpawn` → the `wait_for` at
   `world_two_clients.rs:1555` times out. The mechanic is *correct*; the test just
   doesn't control for it.

## Recommended fixes (when we return)
- Run this suite **serially** (`-- --test-threads=1`) — removes the contention that
  causes most of the flakes.
- Replace fixed timeouts with poll-until-with-backoff, or widen the windows.
- For `pet_command…`: remove combat pressure before summoning (move the player out of
  aggro range, or full-heal, or use a trained caster), or retry the summon on
  `CastFail`. This is the only one with a content-level cause.
- Longer term: drive a simulated clock instead of `tokio::sleep` wall-clock waits so
  timing is deterministic.

## Not in scope of
The 2026-06-15 loot-rights/coin work (`groups`/`loot`/`coin` paths) — those changes
don't touch aggro/pet/AOE code, and the deterministic lib tests (incl. the new
loot-auth + coin-roll tests) pass every run.

## 2026-08-12 — `player_attack_kills_enemy_and_corpse_despawns` rejoined the flaky set

It was among the 13 fixed on 08-11, but resurfaced. Investigated during the
respawn/bind sprint and **ruled out as a regression**: a full-suite A/B with the
sprint's server change stashed failed identically, and the same commit had passed
42/42 hours earlier, so it is non-determinism, not a code fault.

Partial cause found and fixed: the test paced swings at **700 ms** against the
bare-hand swing-rate floor of **0.65 s**, leaving only 50 ms of margin. Timing
jitter pushed swings under the floor, where the rate limiter silently drops them,
and the 25 HP skeleton survived the 8-swing budget. Widening the pace to 1000 ms
took it from 0/3 to 2/3 in isolation.

Residual flakiness remains and is the same root as the other three: the test
depends on an enemy wandering into aggro range, locking on, and STAYING in melee
for the duration. Until the harness waits on AI state rather than wall-clock, the
failing test varies run to run.

**Practical rule, updated:** the suite sits at 41-42 of 42. A failure drawn from
{`aoe_spell_damages_nearby_enemies`, `pet_attacks_owners_target`,
`pet_pulls_aggro_via_threat_reaggro`, `player_attack_kills_enemy_and_corpse_despawns`}
is the known flakiness. A failure OUTSIDE that set is a real regression.
