//! The 20 Hz world loop. `run` owns every connection, mob, bag and corpse
//! exclusively (no locking) and drives the renet transport. Each tick it builds an
//! `Intents`, drains the clients' messages into it, and runs the steps below in a fixed
//! order, one function each, every one reading and writing the `WorldState` (state.rs).
//! The step numbers in the comments (3, 4a, 4h, 5b ...) are the order they were added,
//! not the order they run; the calls in `run` are the order.

use super::{
    active_skills,
    aoi::{self, AoiGrid},
    buffs::{self, ActiveBuff},
    clock, combat,
    connection::{PerConnection, ResOffer, Vec3f},
    entity::{self, ActiveCc, EnemyState, Entity, HitIntent},
    groups::{self, GroupManager},
    handlers::{self, fan_out_pet_buff_snapshot, Outcome},
    hunger, inventory, items,
    ledger::{self, ItemAction},
    loot::{self, LootBag},
    persistence, pet_templates, regen, roam, skills,
    spawn_points::Spawner,
    spells,
    transport::WorldTransport,
    ATTACK_RANGE_TOLERANCE, BAN_SWEEP_INTERVAL, CAMP_SECS, CHANNEL_POSITION, CHANNEL_SYSTEM,
    CHECKPOINT_INTERVAL, ENEMY_DESPAWN_LINGER_SECS, ENEMY_FAN_REPORT_INTERVAL, GROUP_SHARE_RANGE,
    INSPECT_RANGE, KICK_FLUSH_GRACE, LINKDEAD_SECS, LOGINS_APART, LOOT_BAG_LINGER_SECS,
    LOOT_PICKUP_RANGE, RANGED_ATTACK_RANGE, RUN_SPEED, STALE_MOVE_THRESHOLD, TICK_DT,
};
use crate::{db, Config};
use protocol::world::{DamageType, EntityId, IdKind, KickCode};
use rand::Rng;
use renet::{ClientId, RenetServer, ServerEvent};
use sqlx::SqlitePool;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

// The world's state and one tick's queues.
mod state;
use state::*;

// The steps, in the order `run` calls them.
mod account_ledger;
mod banking;
mod binds_and_res;
mod breath;
mod buff_tick;
mod camp;
mod casting;
mod cooldown_ledger;
mod death_sweep;
mod doors;
mod enemy_ai;
mod fanout;
mod grouping;
mod intake;
mod inventory_ops;
mod looting;
mod melee;
mod movement;
mod pet_commands;
mod pose_relay;
mod position_fan;
mod pvp;
mod quest_steps;
mod regen_tick;
mod session;
mod spawning;
mod trading;
mod upkeep;
mod vehicles;
mod vendors;

// The rules several steps share.
mod cast_rules;
mod kills;
mod pet_life;
mod spell_buffs;
mod swing;

// The shared rules by their bare names: every step does `use super::*`.
use cast_rules::{
    cast_resolution_lost, cast_target_refusal, refund_spell_cost, refuse_cast, roll_cast_interrupt,
    song_pulse, stop_song, tell_interrupt_charge, InterruptOutcome, ResolvedTarget,
};
use fanout::{fan_entity_cell_crossing, say_recipients, seen_by, show_bag, show_what_is_left};
use kills::{
    apply_spell_damage_to_enemy, award_kill, clear_player_dots_from, credited, kill_enemy,
    kill_pays, wipe_hate, FactionKill,
};
use pet_life::{
    call_pets_off, charm_mob, despawn_owned_pets, pet_owner_cid, return_charmed_mob,
    summon_scaled_pet,
};
pub(in crate::world) use pvp::{goes_off_at, PVP_OFF_AFTER};
use session::{shut_down_world, PENDING_SAVE_GIVE_UP, PENDING_SAVE_RETRY};
use spell_buffs::{
    apply_buff, apply_mp_regen_exclusive, apply_pet_spell_buffs, apply_player_spell_buffs,
    apply_stat_buff,
};
use swing::{
    carried_haste, honest_swing_pace, min_swing_interval_secs, skill_swing, stamp_swing_haste,
    swing_too_fast, train_swing_skills, FIST_WEAPON_DELAY,
};
use trading::trade_locked;

// The item-vault step on its own, for the bank soak (world/fuzzing.rs).
#[cfg(any(test, feature = "fuzzing"))]
pub(in crate::world) use banking::{run_item_bank_ops, BankOp};
// One body's movement step and the two GM commands that put a body in the
// air, for the walk soak (world/fuzzing.rs).
#[cfg(any(test, feature = "fuzzing"))]
pub(in crate::world) use intake::{apply_fling, apply_fly};
#[cfg(any(test, feature = "fuzzing"))]
pub(in crate::world) use movement::run_body_step;
// The vehicle steps, for the vehicle soak (world/fuzzing/vehicles.rs).
#[cfg(any(test, feature = "fuzzing"))]
pub(in crate::world) use state::VehicleRequest;
#[cfg(any(test, feature = "fuzzing"))]
pub(in crate::world) use vehicles::{
    apply_vehicle_requests, relay_vehicles, set_down_the_dying, step_vehicles, summon_kind,
    VehicleParts,
};
// One body's breath for one tick, for the same soak.
#[cfg(any(test, feature = "fuzzing"))]
pub(in crate::world) use breath::breathe;

/// Wall-clock unix seconds (the logout stamp for NO RENT items; the ledger's
/// rows are stamped by the same clock).
fn unix_now_secs() -> i64 {
    ledger::unix_now_secs()
}

/// The world's clock: a tick every `TICK_DT`, on a grid laid down at the start.
/// A tick that comes late (a wake-up the operating system rounded up, a slow
/// checkpoint) leaves the next one where the grid has it, and the ticks a long
/// stall ran past are dropped, never run in a burst. Counted from the late
/// tick instead (tokio's `Delay`), every late wake-up pushes all the ticks
/// after it back: Windows wakes up to 16 ms late, and a server run there ticked
/// 16 times a second, a fifth slower than every client walks, flies and rides
/// ahead of it.
fn world_clock() -> tokio::time::Interval {
    let mut clock = tokio::time::interval(TICK_DT);
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    clock
}

/// The ground a world stands on: `terrain` with a copy of `obstacles` (not
/// the shared ones: which doors stand open is the world's own, `obstacles.rs`,
/// `DoorSwitches`, and every door is shut when a world starts), and with the
/// route map of it (world/routes.rs: where a land creature's feet walk, made
/// by the `make_routes` tool and compiled in). The world is handed the map
/// only when it is a map of this very ground, what stands on it and its
/// waters; otherwise it runs without one, as every world did before there
/// was a map, and the second answer says why. No creature reads it yet.
///
/// What comes back is the world's ground from here on: nothing after this
/// changes what stands on it or its waters, which would drop the map
/// (`Terrain::with_obstacles`); a door opening or shutting does not.
pub(crate) fn world_ground(
    terrain: &super::terrain::Terrain,
    obstacles: &super::obstacles::Obstacles,
) -> (Arc<super::terrain::Terrain>, Result<String, String>) {
    let ground = terrain.clone().with_obstacles(Arc::new(obstacles.clone()));
    let (ground, routes) = super::routes::file::handed(ground);
    (Arc::new(ground), routes)
}

pub async fn run(
    cfg: Arc<Config>,
    pool: SqlitePool,
    server: RenetServer,
    mut transport: WorldTransport,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<()> {
    // Track 18.1 — build the spell discipline lookup once at startup
    // so casting-skill advance dispatch is a HashMap hit per cast.
    skills::init_discipline_map();

    let connections: HashMap<ClientId, PerConnection> = HashMap::new();
    // Track 7 — AOI spatial index. Tracks which grid cell each in_world
    // entity (player, enemy, loot bag) occupies so position broadcasts
    // and EntitySpawn/Despawn can be filtered to the 3×3 neighbourhood
    // instead of broadcasting to every in_world client.
    let mut aoi = AoiGrid::new();
    let mut interval = world_clock();

    let last_checkpoint = Instant::now();
    // Characters whose logout save did not fully land (see reap_connection):
    // retried every PENDING_SAVE_RETRY, their accounts' relogins refused
    // until the save lands, and flushed again at shutdown.
    let pending_saves: Vec<PendingSave> = Vec::new();
    let last_pending_retry = Instant::now();
    // Bandwidth counter for the enemy Position stream (step 6b): sends in the
    // current report window, logged every ENEMY_FAN_REPORT_INTERVAL.
    let enemy_pos_sent: u64 = 0;
    let last_fan_report = Instant::now();
    // The loop's own timings (world/health.rs): each tick's work, each
    // checkpoint and the steps the slope rule refused, reported as the
    // `world health` line.
    let tick_health = super::health::TickHealth::default();
    let mut tick_started: Option<Instant> = None;
    let last_health_report = Instant::now();
    let last_ban_sweep = Instant::now();
    // The item ledger's daily sweep (world/ledger.rs): None until it has run
    // once, so the first tick runs it at boot.
    let last_ledger_sweep: Option<Instant> = None;
    let last_time_broadcast = Instant::now();
    // The ban sweep's query runs on its own task and reports back here, so
    // the world loop never waits on the database for it.
    let (ban_tx, ban_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<i64>>();
    let ban_sweep_in_flight = false;

    // Track 5 sub-task 1B — server-authoritative enemies. The spawner owns
    // respawn timers per authored spawn point; `enemies` holds the live
    // instances. AI ticking + position/HP fan-out land in 1C; this commit
    // wires spawn lifecycle + EnemySpawn fan-out only (mobs stand idle).
    let enemies: HashMap<EntityId, Entity> = HashMap::new();
    // Track 5 sub-task 4 — server-owned loot bags. Rolled and spawned
    // in step 4h's on-death branch; expire after LOOT_BAG_LINGER_SECS
    // in step 4k. 4B will add the LootItem / LootAll handlers that
    // remove items mid-life.
    let loot_bags: HashMap<EntityId, LootBag> = HashMap::new();
    // Track 6 sub-task 5 — server-authoritative group state.
    // Ephemeral; lives only for the tick loop's lifetime. Disconnect
    // removes the member; one-member-left groups dissolve.
    let group_manager = GroupManager::new();
    // PD_W0028 — server-owned trade sessions (escrow by locking; see
    // world/trade.rs). Ephemeral like groups: a crash or restart drops every
    // session and every item is exactly where it always was.
    let trade_manager = super::trade::TradeManager::new();
    // The ground (the height model, world/terrain.rs): the compiled terrain,
    // or the ramp or ridge the integration harness hands in through the
    // config. Everything that stands or moves is pinned to it from here on.
    let terrain: Arc<super::terrain::Terrain> = cfg
        .terrain
        .clone()
        .unwrap_or_else(|| Arc::new(super::terrain::compiled().clone()));
    // What stands on that ground (world/obstacles.rs): the compiled
    // obstacles, or the ones the integration harness hands in. The ground
    // carries them from here on (`Terrain::obstacles`), the one handle every
    // step, placement and sight line reads.
    let obstacles: Arc<super::obstacles::Obstacles> = cfg
        .obstacles
        .clone()
        .unwrap_or_else(|| Arc::clone(super::obstacles::compiled()));
    tracing::info!(obstacles = %obstacles.describe(), "what stands on the ground");
    tracing::info!(
        waters = %terrain.waters().describe(),
        rivers = %terrain.waters().describe_rivers(),
        seas = %terrain.waters().describe_seas(),
        "water"
    );
    let (terrain, routes) = world_ground(&terrain, &obstacles);
    // A ground the harness hands in may come with a map the harness made
    // for it (`Config::routes`); a running server has none to hand.
    let (terrain, routes) = match &cfg.routes {
        Some(map) => (
            Arc::new(terrain.as_ref().clone().with_routes(Arc::clone(map))),
            Ok(map.describe()),
        ),
        None => (terrain, routes),
    };
    match routes {
        Ok(routes) => tracing::info!(%routes, "route map"),
        // A world on a ground of its own (a test's) is owed no map.
        Err(why) if cfg.terrain.is_none() && cfg.obstacles.is_none() => {
            tracing::warn!(%why, "no route map: creatures find their way without one");
        }
        Err(_) => {}
    }
    // Wandering wildlife (world/roam.rs): the roam map is the ground an
    // animal may stand on, flooded once from the settlements over this
    // server's own terrain. With `Config::roamers`
    // off (`PD_NO_ROAMERS=1`) only the camps spawn.
    let roam_map = Arc::new(super::roam_map::RoamMap::build_from(
        &terrain,
        &super::roam::SETTLEMENTS,
    ));
    let spawner = Spawner::at_boot(
        cfg.roamers,
        cfg.roam_table.as_deref(),
        &roam_map,
        Instant::now(),
    );
    tracing::info!(
        roamers = %if cfg.roamers { "on" } else { "off" },
        slots = spawner.roams.len(),
        animals = spawner.roam_heads(),
        roam_map_share = %format_args!("{:.1}%", roam_map.share() * 100.0),
        "wandering wildlife"
    );
    // Player flight (world/flight_map.rs): built here, at boot, so the first
    // rider of the day does not stall a tick for everyone while the flood
    // runs (a review finding, 2026-12-12).
    tracing::info!(
        flyable_share = %format_args!("{:.1}%", terrain.flight_map().flyable_share() * 100.0),
        "flight map"
    );
    // The vehicle table (data/vehicles.toml) is read here, at boot: a table
    // that breaks a rule stops the server now, where an operator sees it, and
    // not inside the tick of the first player to use a deed (a review
    // finding, 2026-12-15).
    tracing::info!(kinds = super::vehicles::kinds().len(), "vehicle table");

    // Corpse / resurrection Slice 1 — server-owned player corpses (persisted
    // LootBags). Load every persisted corpse BEFORE the loop (so before any login
    // is accepted, no first-player race), seed the AOI, and advance the bag-id
    // minter past the highest loaded id so a fresh bag/corpse can't reuse a
    // loaded corpse's id after this restart.
    let mut corpses: HashMap<EntityId, super::corpses::Corpse> = HashMap::new();
    match db::load_corpses(&pool).await {
        Ok(rows) => {
            let boot = Instant::now();
            let mut max_id: EntityId = 0;
            for r in rows {
                let id = r.corpse_id as EntityId;
                // Re-placed at load: the ground and the scenery may have
                // changed since the corpse was saved, and a corpse in the air,
                // underground or inside a wall would be out of every reach.
                let pos = terrain
                    .obstacles()
                    .place(&terrain, super::connection::Vec3f::from_tuple(r.pos));
                let items: Vec<super::loot::LootItemStack> = r
                    .items
                    .into_iter()
                    .map(
                        |(item_path, count, equip_slot)| super::loot::LootItemStack {
                            item_path,
                            count,
                            equip_slot,
                        },
                    )
                    .collect();
                aoi.insert(id, aoi::cell_for(pos.x, pos.z));
                max_id = max_id.max(id);
                corpses.insert(
                    id,
                    super::corpses::Corpse::new(
                        id,
                        r.char_id,
                        r.account_id,
                        r.owner_name,
                        r.zone,
                        pos,
                        items,
                        r.coins,
                        r.lost_xp,
                        r.resurrected,
                        boot,
                    ),
                );
            }
            if IdKind::of(max_id) == IdKind::Bag {
                super::loot::reserve_bag_ids_through(max_id);
            }
            tracing::info!(count = corpses.len(), "loaded persisted corpses");
        }
        Err(e) => tracing::error!(error = %e, "load_corpses failed; starting with no corpses"),
    }

    let mut world = WorldState {
        cfg,
        pool,
        server,
        connections,
        turned_away: HashMap::new(),
        logins: HashMap::new(),
        aoi,
        last_checkpoint,
        pending_saves,
        last_pending_retry,
        enemy_pos_sent,
        last_fan_report,
        tick_health,
        last_health_report,
        last_ban_sweep,
        last_ledger_sweep,
        last_time_broadcast,
        ban_tx,
        ban_rx,
        ban_sweep_in_flight,
        spawner,
        enemies,
        loot_bags,
        group_manager,
        trade_manager,
        corpses,
        terrain,
        roam_map,
        air_ledger: breath::AirLedger::new(),
        vehicles: HashMap::new(),
        open_since: HashMap::new(),
        cooldown_ledger: cooldown_ledger::CooldownLedger::new(),
        account_ledger: account_ledger::AccountLedger::new(),
    };

    loop {
        // The previous tick's work ends here, before the wait for the next:
        // measured at the top so every path out of the body (a `continue`
        // included) is counted.
        if let Some(started) = tick_started {
            let took = started.elapsed();
            world.tick_health.record_tick(took);
            if let Some(Ok(mut times)) = world.cfg.tick_times.as_ref().map(|t| t.lock()) {
                times.push(super::health::micros(took));
            }
        }
        interval.tick().await;
        let now = Instant::now();
        let mut q = Intents::default();
        tick_started = Some(now);
        let dt = TICK_DT.as_secs_f32();

        // 0. A stop signal (SIGTERM from systemd, or Ctrl-C) ends the world
        //    cleanly: everyone is told, everyone is saved, then the loop
        //    returns. Checked at the top of a tick, so the state saved is
        //    whole, never half a tick.
        if *shutdown.borrow() {
            let unsaved = shut_down_world(
                &mut world.server,
                &mut transport,
                &mut world.connections,
                &mut world.pending_saves,
                &world.pool,
            )
            .await;
            if unsaved > 0 {
                // A non-zero exit, so the journal and systemd both show it.
                anyhow::bail!("{unsaved} character(s) could not be saved at shutdown");
            }
            return Ok(());
        }

        // 1. Advance renet's per-connection clocks, then the transport (UDP
        //    packets in, netcode handshakes, the clients' acks handed to renet).
        //    That is renet's documented order, and the one its RTT needs: an
        //    ack is timed against the connection's clock as the transport hands
        //    it over, and that clock moves nowhere but in `server.update`. With
        //    the transport first (until 2026-10-30), an ack read in the tick
        //    after its packet went out measured zero, so the `player link`
        //    line read rtt_ms=0.0 for everyone. An RTT now reads in whole
        //    ticks, rounded up: 50 ms is the floor. The same clock drives the
        //    reliable resends: a lost packet is resent only when the clock
        //    passes its resend time, and this call was missing until
        //    2026-10-12, so a lost reliable packet (an inventory delta, a chat
        //    line, a kick) was never resent; invisible on a lossless tailnet,
        //    not on the internet.
        world.server.update(TICK_DT);
        if let Err(e) = transport.update(&mut world.server) {
            tracing::warn!(error = %e, "transport update error");
        }

        session::handle_transport_events(&mut world, &mut q, now, &transport).await;

        intake::drain_messages(&mut world, &mut q, now);
        session::drop_panicked(&mut world, &mut q, now);

        pvp::turn_pvp_off(&mut world, now);

        session::flush_gm_audit(&mut world, &mut q, now).await;

        session::reap_timed_out(&mut world, &mut q, now);

        session::see_out_the_turned_away(
            &mut world.server,
            &mut world.turned_away,
            now,
            &transport,
        );

        session::reap_linkdead(&mut world, &mut q, now).await;

        // The players in the world, listed once: nothing after the session
        // steps above adds a connection, removes one or puts one in the
        // world, so the list holds for every fan-out in the rest of the tick.
        let in_world_recipients_now = session::in_world_ids(&world.connections);

        fanout::seed_joiners(&mut world, &mut q, now);

        fanout::fan_out_events(&mut world, &mut q, now, &in_world_recipients_now);

        spawning::run_spawning(&mut world, &mut q, now, &in_world_recipients_now);

        melee::apply_active_skills(&mut world, &mut q, now, &in_world_recipients_now);

        melee::apply_attacks(&mut world, &mut q, now, &in_world_recipients_now);

        casting::apply_casts(&mut world, &mut q, now, &in_world_recipients_now);

        grouping::apply_group_intents(&mut world, &mut q, now);

        pet_commands::apply_pet_commands(&mut world, &mut q, now);

        inventory_ops::apply_moves(&mut world, &mut q, now);

        trading::apply_trade_intents(&mut world, &mut q, now).await;

        trading::sweep_trades(&mut world, &mut q, now);

        inventory_ops::apply_splits(&mut world, &mut q, now);

        inventory_ops::apply_drops(&mut world, &mut q, now, &in_world_recipients_now).await;

        inventory_ops::apply_equips(&mut world, &mut q, now, &in_world_recipients_now);

        inventory_ops::apply_unequips(&mut world, &mut q, now, &in_world_recipients_now);

        inventory_ops::apply_destroys(&mut world, &mut q, now);

        inventory_ops::apply_consumables(&mut world, &mut q, now, &in_world_recipients_now);

        vehicles::apply_requests(&mut world, &mut q, now, &in_world_recipients_now);

        inventory_ops::apply_gm_gives(&mut world, &mut q, now);

        vendors::apply_buys(&mut world, &mut q, now);

        vendors::apply_sells(&mut world, &mut q, now);

        banking::apply_coin_bank(&mut world, &mut q, now);

        banking::apply_item_bank(&mut world, &mut q, now);

        enemy_ai::run_enemy_ai(&mut world, &mut q, now, dt, &in_world_recipients_now);

        enemy_ai::clean_up_enemy_corpses(&mut world, &mut q, now, &in_world_recipients_now).await;

        binds_and_res::persist_binds(&mut world, &mut q, now).await;

        binds_and_res::apply_res_accepts(&mut world, &mut q, now).await;

        quest_steps::apply_quest_turn_ins(&mut world, &mut q, now).await;

        quest_steps::apply_quest_lifecycle(&mut world, &mut q, now);

        looting::apply_loot_intents(&mut world, &mut q, now, &in_world_recipients_now).await;

        looting::expire_bags_and_corpses(&mut world, &mut q, now, &in_world_recipients_now).await;

        doors::run_doors(&mut world, &mut q, now, &in_world_recipients_now);

        vehicles::run_vehicles(&mut world, now, dt, &in_world_recipients_now);

        movement::run_movement(&mut world, &mut q, now, dt, &in_world_recipients_now);

        breath::run_breath(&mut world, now, dt);

        buff_tick::run_buff_tick(&mut world, &mut q, now, dt, &in_world_recipients_now);

        camp::camp_sweep(&mut world, &mut q, now);

        death_sweep::run_death_sweep(&mut world, &mut q, now, &in_world_recipients_now).await;

        grouping::refan_stale_rosters(&mut world);

        regen_tick::run_regen(&mut world, &mut q, now, dt);

        pose_relay::fan_out_poses(&mut world, now, &in_world_recipients_now);

        vehicles::fan_out_vehicles(&mut world, now, &in_world_recipients_now);

        position_fan::fan_out_positions(&mut world, &mut q, now, &in_world_recipients_now);

        upkeep::run_upkeep(&mut world, &mut q, now, &in_world_recipients_now).await;

        fanout::show_again(&mut world, now);

        // 8. Push outbound packets to the network.
        transport.send_packets(&mut world.server);
    }
}

#[cfg(test)]
mod clock_tests {
    use super::*;

    /// Twenty ticks a second, whatever the machine's timers round to: forty
    /// ticks take two seconds. (Counted from each late wake-up, they took two
    /// and a half on Windows.) Timed while no test works every core
    /// (`world::every_core`): the clock skips the ticks a late wake-up ran
    /// past, as it should, and a test starved of its core is woken late.
    #[tokio::test]
    #[allow(
        clippy::await_holding_lock,
        reason = "the lock keeps other tests' threads off the cores; nothing else runs on this test's runtime"
    )]
    async fn the_world_ticks_twenty_times_a_second() {
        let _quiet = crate::world::every_core();
        let mut clock = world_clock();
        clock.tick().await;
        let started = std::time::Instant::now();
        for _ in 0..40 {
            clock.tick().await;
        }
        let took = started.elapsed().as_secs_f32();
        assert!((1.9..2.3).contains(&took), "forty ticks took {took:.2} s");
    }
}
