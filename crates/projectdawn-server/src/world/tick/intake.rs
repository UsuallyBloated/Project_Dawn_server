//! The message drain (step 3): every client's packets decoded and handed to
//! `handlers::handle_message`, whose outcomes fill this tick's `Intents` for the steps
//! after it.

use super::*;
use crate::world::budgets::{IntentClass, BOOKS_PER_TICK};
use protocol::world::ClientWorldMsg;
use std::collections::VecDeque;

pub(super) fn drain_messages(world: &mut WorldState, q: &mut Intents, now: Instant) {
    let WorldState {
        server,
        connections,
        turned_away,
        terrain,
        ..
    } = world;
    // 3. Drain incoming application messages on each channel for each client.
    let client_ids: Vec<ClientId> = server.clients_id_iter().collect();
    for client_id in client_ids {
        // A login that was refused has nothing to say. It may be the player of
        // a body still lingering in the world, under the same id: until
        // 2026-12-31 what it sent reached that body, so somebody whose link had
        // been cut, or who had just been banned, could still hand things on.
        if turned_away.contains_key(&client_id) {
            continue;
        }
        let Some(conn) = connections.get_mut(&client_id) else {
            continue;
        };
        // Every line logged while this client's messages are handled (and
        // their outcomes queued) names who sent them.
        let _span = tracing::info_span!(
            "client",
            char_id = conn.char_id,
            account_id = conn.account_id
        )
        .entered();
        // A client's batch is all or nothing (`handle_batch`): if any of its
        // messages panics, the connection is put back as it was before the
        // batch and the outcomes are discarded, then `session::drop_panicked`
        // drops the client as a cut connection (the body lingers and is saved
        // at the reap, as for any unclean drop).
        let msgs = receive_batch(&mut *server, conn, client_id, now);
        let Some(outcomes) = handle_batch(conn, client_id, msgs, |conn, msg| {
            handlers::handle_message(&mut *server, conn, client_id, msg, now)
        }) else {
            q.panicked.push(client_id);
            continue;
        };
        for outcome in outcomes {
            route_outcome(&mut *server, connections, q, client_id, outcome, terrain);
        }
    }
}

/// The most Moves of one client read in a tick, the newest of those waiting:
/// most of a second of them, so that nothing pressed in a stutter is lost. A
/// Move says which way the body is going, and only the last is acted on.
const MOVES_PER_TICK: usize = 16;

/// What of a client's waiting messages is carried out in this tick, decoded,
/// in the order the drain has always taken them (the system channel, then
/// positions).
///
/// As many as `budgets::Allowance` has due. The rest stay where they are, in
/// the network library's keeping, and nothing is lost or out of its place.
/// The library keeps 64 KiB for each client and disconnects one that sends
/// past that, so a flood ends with the one who sends it.
///
/// Of what is written in the database, `BOOKS_PER_TICK`. The next one has to be
/// read to be known for one, so it is kept with the connection
/// (`PerConnection::waiting`) and is the first of the next tick, and nothing
/// behind it is read before it.
///
/// Moves come on a channel of their own that loses what it has no room for,
/// so all of them are taken off it, and nothing else is: a client that puts
/// anything but a Move there is not the game, and would have found a way
/// round the limit.
fn receive_batch(
    server: &mut RenetServer,
    conn: &mut PerConnection,
    client_id: ClientId,
    now: Instant,
) -> Vec<ClientWorldMsg> {
    let mut msgs = Vec::new();
    let mut books = 0;
    for _ in 0..conn.allowance.due(now) {
        let msg = match conn.waiting.take() {
            Some(msg) => msg,
            None => {
                let Some(bytes) = server.receive_message(client_id, CHANNEL_SYSTEM) else {
                    break;
                };
                conn.allowance.read_one();
                let Some(msg) = handlers::decode_client(&bytes, client_id) else {
                    continue;
                };
                msg
            }
        };
        if handlers::intent_class(&msg) == Some(IntentClass::Books) {
            if books == BOOKS_PER_TICK {
                conn.waiting = Some(msg);
                break;
            }
            books += 1;
        }
        msgs.push(msg);
    }
    let mut moves = VecDeque::with_capacity(MOVES_PER_TICK);
    while let Some(bytes) = server.receive_message(client_id, CHANNEL_POSITION) {
        if moves.len() == MOVES_PER_TICK {
            moves.pop_front();
        }
        moves.push_back(bytes);
    }
    msgs.extend(
        moves
            .iter()
            .filter_map(|bytes| handlers::decode_client(bytes, client_id))
            .filter(|msg| matches!(msg, ClientWorldMsg::Move { .. })),
    );
    msgs
}

/// Handle one client's batch of messages, all or nothing. The connection is
/// copied before the first message; if any message panics (a bug, never a
/// rule), the copy is put back and `None` is returned, so the tick is as if
/// none of this client's messages had arrived. Nothing else can need undoing:
/// `handle_message` touches the sender's own connection and sends only to the
/// sender, and every move of an item or coin between players happens in the
/// steps after the drain, from the outcomes the caller discards. A handler
/// that reached any other state would break this.
fn handle_batch<F>(
    conn: &mut PerConnection,
    client_id: ClientId,
    msgs: Vec<ClientWorldMsg>,
    mut handle: F,
) -> Option<Vec<Outcome>>
where
    F: FnMut(&mut PerConnection, ClientWorldMsg) -> Outcome,
{
    if msgs.is_empty() {
        return Some(Vec::new());
    }
    let before = conn.clone();
    let mut outcomes = Vec::with_capacity(msgs.len());
    for msg in msgs {
        match contain_panic(conn, client_id, |conn| handle(conn, msg)) {
            Some(outcome) => outcomes.push(outcome),
            None => {
                *conn = before;
                return None;
            }
        }
    }
    Some(outcomes)
}

/// Run one handler call with a panic caught. The log line carries no message
/// name: the panic's own report, just above it in the journal, names the
/// file and line.
fn contain_panic<F>(conn: &mut PerConnection, client_id: ClientId, handle: F) -> Option<Outcome>
where
    F: FnOnce(&mut PerConnection) -> Outcome,
{
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(&mut *conn))) {
        Ok(outcome) => Some(outcome),
        Err(payload) => {
            let reason = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "a panic with no message".to_string());
            tracing::error!(
                %client_id,
                char_id = conn.char_id,
                %reason,
                "handling a message panicked: the player's tick is undone and they drop as if cut off, the world carries on"
            );
            None
        }
    }
}

/// Put one handled message's outcome on this tick's queues.
fn route_outcome(
    server: &mut RenetServer,
    connections: &mut HashMap<ClientId, PerConnection>,
    q: &mut Intents,
    client_id: ClientId,
    outcome: Outcome,
    terrain: &crate::world::terrain::Terrain,
) {
    let Intents {
        to_disconnect,
        newly_in_world,
        cast_fanouts,
        combat_fanouts,
        death_fanouts,
        player_target_fanouts,
        chat_fanouts,
        inspect_intents,
        attack_intents,
        use_skill_intents,
        cast_spell_intents,
        cast_overflow_told,
        group_invite_intents,
        group_accept_intents,
        group_leave_intents,
        group_kick_intents,
        group_loot_mode_intents,
        group_pass_leadership_intents,
        autosplit_notice_intents,
        loot_intents,
        loot_to_cursor_intents,
        resurrect_accept_intents,
        bind_intents,
        dev_spawn_intents,
        dev_despawn_intents,
        fly_takeoffs,
        vehicle_requests,
        spell_gem_saves,
        complete_quest_intents,
        quest_lifecycle_intents,
        consider_intents,
        pet_command_intents,
        move_item_intents,
        trade_intents,
        split_stack_intents,
        drop_item_intents,
        destroy_item_intents,
        use_consumable_intents,
        gm_give_intents,
        equip_item_intents,
        unequip_item_intents,
        buy_item_intents,
        sell_item_intents,
        bank_deposit_intents,
        bank_withdraw_intents,
        bank_exchange_intents,
        bank_store_item_intents,
        bank_withdraw_item_intents,
        bank_move_item_intents,
        use_door_intents,
        ..
    } = q;
    match outcome {
        Outcome::Disconnect => {
            if !to_disconnect.contains(&client_id) {
                to_disconnect.push(client_id);
            }
        }
        Outcome::JustEnteredWorld => newly_in_world.push(client_id),
        Outcome::CastStartFanOut {
            spell_name,
            duration,
        } => {
            cast_fanouts.push((
                client_id,
                CastEvent::Start {
                    spell_name,
                    duration,
                },
            ));
        }
        Outcome::CastCompleteFanOut { spell_name } => {
            cast_fanouts.push((client_id, CastEvent::Complete { spell_name }));
        }
        Outcome::CastFailFanOut { reason } => {
            cast_fanouts.push((client_id, CastEvent::Fail { reason }));
        }
        Outcome::HitFanOut {
            target,
            amount,
            crit,
            dmg_type,
        } => {
            combat_fanouts.push((
                client_id,
                CombatEvent::Hit {
                    target,
                    amount,
                    crit,
                    dmg_type,
                },
            ));
        }
        Outcome::MissFanOut { target } => {
            combat_fanouts.push((client_id, CombatEvent::Miss { target }));
        }
        Outcome::EvadeFanOut { target } => {
            combat_fanouts.push((client_id, CombatEvent::Evade { target }));
        }
        Outcome::DeathFanOut => {
            if !death_fanouts.contains(&client_id) {
                death_fanouts.push(client_id);
            }
        }
        Outcome::PlayerTargetFanOut { target } => {
            // Track 22.H — queue for the post-dispatch
            // sweep where in_world_recipients_now is
            // computed. Drain happens alongside the
            // other fan-outs.
            player_target_fanouts.push((client_id, target));
        }
        Outcome::ChatFanOut {
            channel,
            text,
            speaker,
            target_name,
        } => {
            chat_fanouts.push((client_id, channel, text, speaker, target_name));
        }
        Outcome::InspectIntent { target_char_id } => {
            inspect_intents.push((client_id, target_char_id));
        }
        Outcome::AttackIntent {
            attacker,
            target_id,
            is_offhand,
            dmg_type,
        } => {
            attack_intents.push(AttackIntent {
                attacker,
                target_id,
                is_offhand,
                dmg_type,
                skill: None,
            });
        }
        Outcome::UseSkillIntent {
            user,
            skill_name,
            target_id,
        } => {
            // One UseSkill per user per tick (the CastSpell
            // rule): the handler stamps no cooldown, so every
            // copy in a forged datagram would pass it and be
            // answered, a reply amplifier. An honest client
            // never sends two in one tick; extras are dropped.
            if use_skill_intents.iter().any(|i| i.user == user) {
                tracing::debug!(user, skill = %skill_name, "UseSkill dropped — one per tick");
            } else {
                use_skill_intents.push(UseSkillIntent {
                    user,
                    skill_name,
                    target_id,
                });
            }
        }
        Outcome::CastSpellIntent {
            caster,
            spell_name,
            target_id,
            cast_name_at_dispatch,
            cast_set_at_at_dispatch,
            cast_start_pos_at_dispatch,
        } => {
            // One CastSpell per caster per tick. Every CastSpell
            // in a batch reads the same CastStart cache (it is
            // cleared only when a cast resolves), so one cast
            // bar used to authorise any number of them in a
            // single datagram, and a refused cast is free, so
            // nothing else metered them. An honest client
            // cannot finish two casts inside 50 ms. The first
            // extra is answered (the client spent its mana
            // optimistically and needs the correction); the
            // rest of a flood are dropped in silence.
            if cast_spell_intents.iter().any(|i| i.caster == caster) {
                if !cast_overflow_told.contains(&client_id) {
                    cast_overflow_told.push(client_id);
                    handlers::fan_out_cast_fail(
                        &mut *server,
                        &[client_id],
                        caster,
                        "One spell at a time.".to_string(),
                    );
                    if let Some(c) = connections.get(&client_id) {
                        handlers::fan_out_mana_update(
                            &mut *server,
                            &[client_id],
                            caster,
                            c.mp,
                            c.max_mp,
                        );
                    }
                }
            } else {
                cast_spell_intents.push(CastSpellIntent {
                    caster,
                    spell_name,
                    target_id,
                    cast_name_at_dispatch,
                    cast_set_at_at_dispatch,
                    cast_start_pos_at_dispatch,
                });
            }
        }
        Outcome::PetCommandIntent {
            owner,
            command,
            target_id,
        } => {
            pet_command_intents.push(PetCommandI {
                owner,
                command,
                target_id,
            });
        }
        Outcome::MoveItemIntent {
            owner,
            src_location,
            src_slot,
            dst_location,
            dst_slot,
        } => {
            move_item_intents.push(MoveItemI {
                owner,
                src_location,
                src_slot,
                dst_location,
                dst_slot,
            });
        }
        Outcome::TradeRequestIntent { requester, target } => {
            trade_intents.push(TradeI::Request { requester, target });
        }
        Outcome::TradeOfferItemIntent {
            owner,
            window_slot,
            from_location,
            from_slot,
        } => {
            trade_intents.push(TradeI::OfferItem {
                owner,
                window_slot,
                from_location,
                from_slot,
            });
        }
        Outcome::TradeRetrieveItemIntent { owner, window_slot } => {
            trade_intents.push(TradeI::RetrieveItem { owner, window_slot });
        }
        Outcome::TradeOfferCoinsIntent { owner, coins } => {
            trade_intents.push(TradeI::OfferCoins { owner, coins });
        }
        Outcome::TradeAcceptIntent { owner } => {
            trade_intents.push(TradeI::Accept { owner });
        }
        Outcome::TradeCancelIntent { owner } => {
            trade_intents.push(TradeI::Cancel { owner });
        }
        Outcome::SplitStackIntent {
            owner,
            src_location,
            src_slot,
            dst_location,
            dst_slot,
            count,
        } => {
            split_stack_intents.push(SplitStackI {
                owner,
                src_location,
                src_slot,
                dst_location,
                dst_slot,
                count,
            });
        }
        Outcome::DropItemIntent {
            owner,
            location,
            slot,
            count,
        } => {
            drop_item_intents.push(DropItemI {
                owner,
                location,
                slot,
                count,
            });
        }
        Outcome::DestroyItemIntent {
            owner,
            location,
            slot,
            count,
        } => {
            destroy_item_intents.push(DestroyItemI {
                owner,
                location,
                slot,
                count,
            });
        }
        Outcome::UseConsumableIntent {
            owner,
            location,
            slot,
        } => {
            use_consumable_intents.push(UseConsumableI {
                owner,
                location,
                slot,
            });
        }
        Outcome::GmGiveIntent {
            owner,
            item_name,
            qty,
        } => {
            gm_give_intents.push(GmGiveI {
                owner,
                item_name,
                qty,
            });
        }
        Outcome::EquipItemIntent {
            owner,
            src_location,
            src_slot,
            equip_slot,
        } => {
            equip_item_intents.push(EquipItemI {
                owner,
                src_location,
                src_slot,
                equip_slot,
            });
        }
        Outcome::UnequipItemIntent {
            owner,
            equip_slot,
            dst_location,
            dst_slot,
        } => {
            unequip_item_intents.push(UnequipItemI {
                owner,
                equip_slot,
                dst_location,
                dst_slot,
            });
        }
        Outcome::BuyItemIntent {
            owner,
            vendor_id,
            item_name,
            qty,
        } => {
            buy_item_intents.push(BuyItemI {
                owner,
                vendor_id,
                item_name,
                qty,
            });
        }
        Outcome::SellItemIntent { owner, slot, qty } => {
            sell_item_intents.push(SellItemI { owner, slot, qty });
        }
        Outcome::BankDepositIntent { owner, coins } => {
            bank_deposit_intents.push(BankDepositI { owner, coins });
        }
        Outcome::BankWithdrawIntent { owner, coins } => {
            bank_withdraw_intents.push(BankWithdrawI { owner, coins });
        }
        Outcome::BankExchangeIntent {
            owner,
            from_tier,
            to_tier,
            qty,
        } => {
            bank_exchange_intents.push(BankExchangeI {
                owner,
                from_tier,
                to_tier,
                qty,
            });
        }
        Outcome::BankStoreItemIntent {
            owner,
            src_location,
            src_slot,
            shared,
        } => {
            bank_store_item_intents.push(BankStoreItemI {
                owner,
                src_location,
                src_slot,
                shared,
            });
        }
        Outcome::BankWithdrawItemIntent {
            owner,
            shared,
            vault_slot,
            inner_slot,
        } => {
            bank_withdraw_item_intents.push(BankWithdrawItemI {
                owner,
                shared,
                vault_slot,
                inner_slot,
            });
        }
        Outcome::BankMoveItemIntent {
            owner,
            shared,
            vault_slot,
            inner_slot,
            to_cursor,
        } => {
            bank_move_item_intents.push(BankMoveItemI {
                owner,
                shared,
                vault_slot,
                inner_slot,
                to_cursor,
            });
        }
        Outcome::UseDoorIntent { user, door, open } => {
            use_door_intents.push((user, door, open));
        }
        Outcome::GroupInviteIntent {
            inviter,
            target_name,
        } => {
            group_invite_intents.push(GroupInviteI {
                inviter,
                target_name,
            });
        }
        Outcome::GroupAcceptIntent { invitee, from } => {
            group_accept_intents.push(GroupAcceptI { invitee, from });
        }
        Outcome::GroupLeaveIntent { member } => {
            group_leave_intents.push(GroupLeaveI { member });
        }
        Outcome::GroupKickIntent {
            leader,
            target_name,
        } => {
            group_kick_intents.push(GroupKickI {
                leader,
                target_name,
            });
        }
        Outcome::SetGroupLootModeIntent { leader, mode } => {
            group_loot_mode_intents.push(GroupLootModeI { leader, mode });
        }
        Outcome::PassLeadershipIntent { leader, new_leader } => {
            group_pass_leadership_intents.push(GroupPassLeadershipI { leader, new_leader });
        }
        Outcome::AutosplitNoticeIntent { char_id, on } => {
            autosplit_notice_intents.push(AutosplitNoticeI { char_id, on });
        }
        Outcome::LootItemIntent {
            looter,
            bag_id,
            slot,
        } => {
            loot_intents.push(LootIntent {
                looter,
                bag_id,
                slot: Some(slot),
            });
        }
        Outcome::LootAllIntent { looter, bag_id } => {
            loot_intents.push(LootIntent {
                looter,
                bag_id,
                slot: None,
            });
        }
        Outcome::LootToCursorIntent { looter, bag_id } => {
            loot_to_cursor_intents.push((looter, bag_id));
        }
        Outcome::ResurrectAcceptIntent {
            responder,
            corpse_id,
            accept,
        } => {
            resurrect_accept_intents.push((responder, corpse_id, accept));
        }
        Outcome::BindIntent { char_id, zone, pos } => {
            bind_intents.insert(char_id, (zone, pos));
        }
        Outcome::RespawnTeleport { pos } => {
            // Snap the client to the bind point. Without this the
            // client keeps rendering the death site until the next
            // Position broadcast drags it back — the teleport IS
            // the respawn from the player's point of view. The bind is
            // re-pinned to the ground at use: the handler set `conn.pos`
            // to the bind as saved (the handler has no terrain), so the
            // server's copy is grounded here too, standing. Left as saved,
            // a bind whose ground was since lowered would read to the
            // movement step as a walk-off, and the respawn would fall. And
            // clear of whatever stands there now (world/obstacles.rs).
            let dest = terrain.obstacles().place_player(terrain, pos);
            if let Some(conn) = connections.get_mut(&client_id) {
                conn.teleport_to(dest);
            }
            handlers::send_teleport(&mut *server, client_id, dest);
        }
        Outcome::DevSpawnMobIntent { pos, mob } => {
            dev_spawn_intents.push((pos, mob));
        }
        Outcome::DevDespawnEnemiesIntent { requester, pos } => {
            dev_despawn_intents.push((requester, pos));
        }
        Outcome::DevFlingIntent { requester, height } => {
            if let Some(conn) = connections.get_mut(&requester) {
                apply_fling(&mut *server, requester, conn, terrain, height);
            }
        }
        Outcome::BoardIntent {
            requester,
            vehicle,
            seat,
        } => {
            vehicle_requests.push(VehicleRequest::Board {
                cid: requester,
                vehicle,
                seat,
            });
        }
        Outcome::DisembarkIntent { requester } => {
            vehicle_requests.push(VehicleRequest::Disembark { cid: requester });
        }
        Outcome::FlyIntent { requester, speed } => {
            if let Some(conn) = connections.get_mut(&requester) {
                if apply_fly(&mut *server, requester, conn, terrain, speed) {
                    fly_takeoffs.push(requester);
                }
            }
        }
        Outcome::ConsiderIntent {
            requester,
            target_id,
        } => {
            consider_intents.push((requester, target_id));
        }
        Outcome::SpellGemsChanged {
            char_id,
            gems,
            seeded,
        } => {
            spell_gem_saves.insert(char_id, (gems, seeded));
        }
        Outcome::CompleteQuestIntent {
            responder,
            quest_id,
        } => {
            complete_quest_intents.push((responder, quest_id));
        }
        Outcome::AcceptQuestIntent {
            responder,
            quest_id,
        } => {
            quest_lifecycle_intents.push((responder, QuestLifecycle::Accept, quest_id));
        }
        Outcome::AbandonQuestIntent {
            responder,
            quest_id,
        } => {
            quest_lifecycle_intents.push((responder, QuestLifecycle::Abandon, quest_id));
        }
        Outcome::Continue => {}
    }
}

/// The fling (`DevFling`) applied to the GM who asked for it; the handler
/// already checked the gate and the height.
///
/// Straight up from where the GM is, then the ordinary fall: the
/// movement step runs every ready connection each tick, Move or
/// none, so the body falls from the next tick and `land` charges
/// the landing. The Teleport puts the client's own body in the air,
/// where its own gravity takes it down as the server's does. A GM
/// already falling keeps the height it left the ground at, if higher.
/// Under a ceiling the fling goes as high as there is room, as a jump does:
/// a GM in a house is not put in the floor above.
pub(in crate::world) fn apply_fling(
    server: &mut RenetServer,
    requester: ClientId,
    conn: &mut PerConnection,
    terrain: &crate::world::terrain::Terrain,
    height: f32,
) {
    if conn.hp > 0.0 && !conn.death_processed {
        // A GM flinging from flight stops flying: the fling's fall
        // is the real test of a fall and costs what it costs.
        conn.end_flight();
        conn.pos.y = terrain.rise_to(conn.pos, conn.pos.y + height);
        let from_y = if conn.vertical.airborne {
            conn.vertical.from_y.max(conn.pos.y)
        } else {
            conn.pos.y
        };
        conn.vertical = crate::world::fall::Vertical {
            airborne: true,
            vy: 0.0,
            from_y,
            harmless: false,
        };
        handlers::send_teleport(&mut *server, requester, conn.pos);
    }
}

/// A `fly` command applied to the GM who gave it: a new speed for a flier,
/// a takeoff, or `fly off` (`speed` is `None`). GM flight
/// (docs/design/handoff_gm_flight.md); the handler already checked the
/// gate, the speed and that the GM is alive. Returns whether the GM took
/// off, which the caller queues for the spawning step.
pub(in crate::world) fn apply_fly(
    server: &mut RenetServer,
    requester: ClientId,
    conn: &mut PerConnection,
    terrain: &crate::world::terrain::Terrain,
    speed: Option<f32>,
) -> bool {
    let mut took_off = false;
    match (speed, conn.flight.as_mut()) {
        (Some(speed), Some(flight)) => {
            flight.speed = speed;
            handlers::send_system_line(
                &mut *server,
                requester,
                &format!("You fly at {speed:.0} m/s."),
            );
        }
        (Some(speed), None) => {
            // Takeoff catches a fall already in progress (a GM
            // power, invariant D1). The mobs forget the flier, the
            // flier's pets stand down and their song stops in the
            // spawning step, where the enemies map is; the fight
            // is over for them here as for a port, so the pet
            // pre-pass cannot hand their pet the old target back.
            conn.vertical = crate::world::fall::Vertical::default();
            conn.flight = Some(crate::world::connection::Flight {
                speed,
                ground_y: terrain.ground(conn.pos.x, conn.pos.z),
            });
            conn.last_attacked_enemy = None;
            conn.last_attacked_at = None;
            took_off = true;
            tracing::info!(
                char_id = conn.char_id,
                speed,
                x = conn.pos.x,
                y = conn.pos.y,
                z = conn.pos.z,
                "fly on"
            );
            handlers::send_system_line(
                &mut *server,
                requester,
                &format!("You take to the air ({speed:.0} m/s). /fly off to land."),
            );
        }
        (None, _) => {
            // Let go where the body is: it falls as any body
            // does and lands for nothing (the user's call 4).
            conn.end_flight();
            conn.vertical = crate::world::fall::harmless_drop(conn.pos.y);
            tracing::info!(
                char_id = conn.char_id,
                x = conn.pos.x,
                y = conn.pos.y,
                z = conn.pos.z,
                "fly off"
            );
            handlers::send_system_line(&mut *server, requester, "You stop flying.");
        }
    }
    took_off
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::budgets::MESSAGES_PER_TICK;
    use crate::world::obstacles::BODY_HEIGHT;
    use protocol::world::ChatChannel;

    const CLIENT: ClientId = 7;

    fn say(text: &str) -> ClientWorldMsg {
        ClientWorldMsg::Chat {
            channel: ChatChannel::Say,
            text: text.into(),
            target_name: None,
        }
    }

    /// A handler that changes the connection, as a real one does, and panics
    /// on the line "boom".
    fn handler(conn: &mut PerConnection, msg: ClientWorldMsg) -> Outcome {
        conn.hp -= 10.0;
        conn.gm_cmd_refused += 1;
        if let ClientWorldMsg::Chat { text, .. } = msg {
            if text == "boom" {
                panic!("a planted bug");
            }
        }
        Outcome::Continue
    }

    /// More than a tick carries out waits its turn, in its place. Of the Moves
    /// only the newest are read, and nothing else is taken from their channel,
    /// which would be a way round the limit.
    #[test]
    fn what_is_over_waits_and_only_moves_come_with_the_moves() {
        const SAID: usize = MESSAGES_PER_TICK * 2 + 3;
        const MOVED: u32 = MOVES_PER_TICK as u32 + 5;
        let now = Instant::now();
        let mut server = RenetServer::new(crate::world::connection_config());
        let mut client = server.new_local_client(CLIENT);
        let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), now);
        conn.allowance = crate::world::budgets::Allowance::new(now);
        let encode = |msg: &ClientWorldMsg| {
            bincode::serde::encode_to_vec(msg, bincode::config::standard()).expect("encode")
        };
        for i in 0..SAID {
            client.send_message(CHANNEL_SYSTEM, encode(&say(&i.to_string())));
        }
        for sequence in 0..MOVED {
            let step = ClientWorldMsg::Move {
                sequence,
                direction: protocol::world::Vec3 {
                    x: 1.0,
                    y: 0.0,
                    z: 0.0,
                },
                jumping: false,
                yaw: 0.0,
                crouching: false,
                frame: Default::default(),
            };
            client.send_message(CHANNEL_POSITION, encode(&step));
        }
        // Last, or the newest Moves would push it out by themselves.
        client.send_message(CHANNEL_POSITION, encode(&say("by the other door")));
        server
            .process_local_client(CLIENT, &mut client)
            .expect("the client");
        let (mut said, mut moved) = (Vec::new(), Vec::new());
        for tick in 0..3 {
            for msg in receive_batch(&mut server, &mut conn, CLIENT, now) {
                match msg {
                    ClientWorldMsg::Chat { text, .. } => said.push(text),
                    ClientWorldMsg::Move { sequence, .. } => moved.push(sequence),
                    other => panic!("{other:?}"),
                }
            }
            assert_eq!(said.len(), SAID.min((tick + 1) * MESSAGES_PER_TICK));
        }
        let in_order: Vec<String> = (0..SAID).map(|i| i.to_string()).collect();
        assert_eq!(said, in_order);
        assert_eq!(
            moved,
            (6..MOVED).collect::<Vec<_>>(),
            "the newest, and the line in place of one"
        );
    }

    /// What is written down goes a few at a time, whatever comes between, and
    /// everything sent stays in the order it was sent in.
    #[test]
    fn what_is_written_down_is_spread_over_the_ticks_in_its_order() {
        let now = Instant::now();
        let mut server = RenetServer::new(crate::world::connection_config());
        let mut client = server.new_local_client(CLIENT);
        let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), now);
        conn.allowance = crate::world::budgets::Allowance::new(now);
        let drop_one = |slot: u32| ClientWorldMsg::DropItem {
            location: "base".into(),
            slot,
            count: 1,
        };
        let sent: Vec<ClientWorldMsg> = (0..7)
            .flat_map(|slot| [say(&format!("after {slot}")), drop_one(slot)])
            .chain([say("the last")])
            .collect();
        for msg in &sent {
            let bytes = bincode::serde::encode_to_vec(msg, bincode::config::standard());
            client.send_message(CHANNEL_SYSTEM, bytes.expect("encode"));
        }
        server
            .process_local_client(CLIENT, &mut client)
            .expect("the client");
        let mut read = Vec::new();
        for _ in 0..4 {
            let batch = receive_batch(&mut server, &mut conn, CLIENT, now);
            let written = |m: &&ClientWorldMsg| matches!(m, ClientWorldMsg::DropItem { .. });
            assert!(batch.iter().filter(written).count() <= BOOKS_PER_TICK);
            read.extend(batch);
        }
        assert_eq!(format!("{read:?}"), format!("{sent:?}"), "in four ticks");
        assert!(conn.waiting.is_none());
        // Each was counted once, waiting or not.
        let mut left = 0;
        while conn.allowance.due(now) > 0 && left < 1000 {
            conn.allowance.read_one();
            left += 1;
        }
        assert_eq!(left, 160 - sent.len());
    }

    #[test]
    fn a_batch_without_a_panic_keeps_every_change() {
        let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), Instant::now());
        let hp = conn.hp;
        let outcomes = handle_batch(&mut conn, CLIENT, vec![say("a"), say("b")], handler)
            .expect("no panic, so the outcomes come back");
        assert_eq!(outcomes.len(), 2);
        assert_eq!(conn.hp, hp - 20.0);
    }

    /// The whole batch is undone, the messages handled before the panic
    /// included: a dead player who panics stays dead, a GM's audit entries
    /// for commands that never took effect go with them.
    #[test]
    fn a_panic_puts_the_connection_back_as_it_was_before_the_batch() {
        let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), Instant::now());
        conn.hp = 0.0;
        conn.death_processed = true;
        let before = format!("{conn:?}");
        let result = handle_batch(
            &mut conn,
            CLIENT,
            vec![say("a"), say("boom"), say("c")],
            handler,
        );
        assert!(result.is_none(), "a panic discards the batch");
        assert_eq!(
            format!("{conn:?}"),
            before,
            "every field is as it was before the batch"
        );
    }

    /// However often it changed in the tick, a spell bar or a bind is written
    /// once, as it was left.
    #[test]
    fn a_bar_and_a_bind_are_written_as_the_tick_left_them() {
        let terrain = crate::world::terrain::Terrain::flat(8, 10.0, 0.0);
        let mut server = RenetServer::new(crate::world::connection_config());
        let mut nobody = HashMap::new();
        let mut q = Intents::default();
        for (gem, x) in [(1, 4.0), (2, 5.0)] {
            for char_id in [CLIENT as i64, 8] {
                for outcome in [
                    Outcome::SpellGemsChanged {
                        char_id,
                        gems: vec![(gem, "Smite".to_string())],
                        seeded: true,
                    },
                    Outcome::BindIntent {
                        char_id,
                        zone: None,
                        pos: (x, 0.0, 0.0),
                    },
                ] {
                    route_outcome(&mut server, &mut nobody, &mut q, CLIENT, outcome, &terrain);
                }
            }
        }
        assert_eq!((q.spell_gem_saves.len(), q.bind_intents.len()), (2, 2));
        for bar in q.spell_gem_saves.values() {
            assert_eq!(*bar, (vec![(2, "Smite".to_string())], true));
        }
        for bind in q.bind_intents.values() {
            assert_eq!(*bind, (None, (5.0, 0.0, 0.0)));
        }
    }

    /// A GM who flings in a house goes as high as the room does, not into the
    /// floor above; under the open sky, as high as was asked.
    #[test]
    fn a_fling_goes_no_higher_than_what_hangs_over_the_body() {
        use crate::world::obstacles::{Obstacles, Prism};
        let slab = Prism::rect(-4.0, -4.0, 4.0, 4.0, 2.6, 2.9);
        let terrain = crate::world::terrain::Terrain::flat(8, 10.0, 0.0).with_obstacles(
            std::sync::Arc::new(Obstacles::from_prisms(&[slab]).unwrap()),
        );
        let mut server = RenetServer::new(crate::world::connection_config());
        server.add_connection(CLIENT);
        for (x, up_to) in [(0.0, 2.6 - BODY_HEIGHT), (20.0, 5.0)] {
            let mut conn =
                PerConnection::from_spawn(crate::world::fuzzing::spawn(), Instant::now());
            conn.pos = Vec3f { x, y: 0.0, z: 0.0 };
            apply_fling(&mut server, CLIENT, &mut conn, &terrain, 5.0);
            assert_eq!(conn.pos.y, up_to, "flung from x {x}");
            assert!(conn.vertical.airborne && conn.vertical.from_y == up_to);
        }
    }
}
