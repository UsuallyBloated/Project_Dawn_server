//! Binds and resurrection (steps 4k-bind and 4k-res): bind points written the moment
//! they are set, and accepted resurrection offers (the owner moved to the corpse, the XP
//! refund, the sickness).

use super::*;

pub(super) async fn persist_binds(world: &mut WorldState, q: &mut Intents, _now: Instant) {
    let WorldState { pool, .. } = world;
    let Intents { bind_intents, .. } = q;
    // 4k-bind. Persist bind points immediately rather than waiting for the
    //      60 s checkpoint. Binding is deliberate and rare, and losing it to
    //      a crash (a clean stop saves everyone, but a crash does not) would
    //      respawn the player somewhere they explicitly chose not to be —
    //      the exact failure this feature exists to prevent.
    for (char_id, (zone, pos)) in bind_intents.drain() {
        if let Err(e) = db::set_bind_point(pool, char_id, zone.as_deref(), pos).await {
            tracing::warn!(char_id, error = %e, "set_bind_point failed; bind is live in memory but not persisted");
        }
    }
}

/// What somebody is told who would be resurrected out of a fight with another
/// player.
const STILL_FIGHTING: &str = "You cannot go to your body while you, your pet or a spell of yours \
     is fighting another player. Accept again ten seconds after the last blow.";

/// What the dead are told.
const STILL_DEAD: &str = "You are still dead. Accept again when you are back on your feet.";

/// An accept that did not go through this time: its player is told why, and
/// the offer is made again, since the window they answered it in is gone.
fn offer_again(server: &mut RenetServer, to: ClientId, offer: &ResOffer, why: &str) {
    handlers::send_refusal(server, to, why);
    handlers::send_resurrect_offer(server, to, offer);
}

pub(super) async fn apply_res_accepts(world: &mut WorldState, q: &mut Intents, now: Instant) {
    let WorldState {
        pool,
        server,
        connections,
        corpses,
        enemies,
        terrain,
        ..
    } = world;
    let Intents {
        resurrect_accept_intents,
        ..
    } = q;
    // 4k-res. Corpse / resurrection Slice 3 — apply accepted res offers.
    //      Re-validate against the owner's recorded pending offer (so the
    //      refund % can't be forged), summon the living player to their corpse,
    //      refund a % of that death's lost xp, and mark the corpse resurrected
    //      (persisted) so it can't be re-rezzed for free xp.
    for (responder, corpse_id, accept) in resurrect_accept_intents.drain(..) {
        let responder_cid = responder as ClientId;
        // Read the pending offer, but do NOT consume it yet. It used to be
        // cleared unconditionally right here, before any validation, so a
        // stale or mismatched accept burned a perfectly good offer and a
        // transient DB failure below ate an accepted resurrection outright —
        // the old comment conceded as much ("the offer was already consumed
        // above"). Consume it only once the outcome is decided.
        let Some(offer) = connections
            .get(&responder_cid)
            .and_then(|c| c.pending_res_offer.clone())
        else {
            continue; // nothing pending; nothing to lose
        };
        let (offered_corpse, xp_percent) = (offer.corpse_id, offer.xp_percent);
        if !accept {
            // A decline is decisive: clear it.
            if let Some(c) = connections.get_mut(&responder_cid) {
                c.pending_res_offer = None;
            }
            continue;
        }
        if offered_corpse != corpse_id {
            // Doesn't match what was offered. Leave the real offer standing
            // so the player can still accept it.
            tracing::info!(
                char_id = responder,
                corpse_id,
                offered_corpse,
                "resurrection accept ignored — corpse does not match the offer"
            );
            continue;
        }
        // Re-validate the corpse: still exists, owned by the responder, unrezzed.
        let (corpse_pos, lost_xp) = match corpses.get(&corpse_id) {
            Some(c) if c.owner_char == responder as i64 && !c.resurrected => (c.pos, c.lost_xp),
            _ => {
                // Corpse gone, not theirs, or already rezzed: decisive, so
                // the offer is spent and the player is told why.
                if let Some(c) = connections.get_mut(&responder_cid) {
                    c.pending_res_offer = None;
                }
                tracing::info!(
                    char_id = responder,
                    corpse_id,
                    "resurrection failed — corpse missing, not owned, or already resurrected"
                );
                handlers::send_refusal(
                    &mut *server,
                    responder_cid,
                    "That corpse can't be resurrected.",
                );
                continue;
            }
        };
        // It raises nobody who still lies dead. The offer comes up over the
        // death view, and accepted there it was spent: they woke at the bind
        // point all the same, with the body where it was and not to be raised
        // again (a review, 2026-12-31).
        //
        // Nor is it a way out of a fight with another player: accepted in the
        // tick of a blow, it left nobody there to be struck back (the same).
        let why_not = connections.get(&responder_cid).and_then(|c| {
            if c.hp <= 0.0 || c.death_processed {
                Some(STILL_DEAD)
            } else {
                pvp::in_a_fight(c, now).then_some(STILL_FIGHTING)
            }
        });
        if let Some(why) = why_not {
            offer_again(&mut *server, responder_cid, &offer, why);
            continue;
        }
        // A responder still in mid-air lands where they are first (fall.rs;
        // the fall design's ledger, row 6: a summon is no way out of a fall).
        // One the landing kills is not summoned, and is offered it again as
        // after any accept that did not go through.
        if let Some(c) = connections.get_mut(&responder_cid) {
            let ground_here = terrain.support(c.pos.x, c.pos.z, c.pos.y, 0.0);
            if let Some(landing) = crate::world::fall::settle(&mut c.vertical, ground_here) {
                super::movement::land(&mut *server, responder_cid, c, landing, now);
                if c.hp <= 0.0 {
                    offer_again(&mut *server, responder_cid, &offer, STILL_DEAD);
                    continue;
                }
            }
        }
        // Persist the rezzed flag FIRST — only grant the res once it's durable,
        // so a write failure can't hand out a refund that a restart would let
        // the player claim a second time. The refunded XP is written in the
        // same transaction, so a crash cannot spend the resurrection and lose
        // the refund. On failure, skip the grant (a fresh cast can retry).
        let refund = ((lost_xp as f32) * (xp_percent as f32 / 100.0)).round() as i32;
        let Some(after_refund) = connections
            .get(&responder_cid)
            .map(|c| crate::world::progression::progress_after(c, refund.max(0)))
        else {
            continue;
        };
        if let Err(e) =
            db::set_corpse_resurrected(pool, corpse_id as i64, responder as i64, after_refund).await
        {
            tracing::error!(corpse_id, error = %e, "set_corpse_resurrected failed — res not granted");
            // Transient, and NOT decisive: the offer stays live so the player
            // can simply accept again, rather than needing the cleric to
            // notice and re-cast. Previously this ate the resurrection.
            let why = "The resurrection failed. Try accepting again.";
            offer_again(&mut *server, responder_cid, &offer, why);
            continue;
        }
        // Durable now, so the offer is finally spent.
        if let Some(c) = connections.get_mut(&responder_cid) {
            c.pending_res_offer = None;
        }
        if let Some(c) = corpses.get_mut(&corpse_id) {
            c.resurrected = true;
        }
        // Summon the living player to their corpse + refund the xp (award_xp
        // re-levels + fans XpGained/LevelUp, landing on `after_refund`).
        if let Some(conn) = connections.get_mut(&responder_cid) {
            // Beside the corpse, on the ground, standing (fall.rs), clear of
            // whatever stands there (a corpse lies where a body stood, so
            // this only matters if the scenery changed since).
            let corpse_pos = terrain.obstacles().place_player(terrain, corpse_pos);
            conn.teleport_to(corpse_pos);
            // (A pet sent at another player, and not there yet, struck them
            // with its owner out of their reach, and went on.)
            call_pets_off(conn, enemies);
            handlers::send_teleport(&mut *server, responder_cid, corpse_pos);
            if refund > 0 {
                crate::world::progression::award_xp(&mut *server, conn, refund);
            }
            // Resurrection sickness (the corpse plan's slice 3, the P99
            // design): the stat cut rides the stat-buff path, so the
            // buff tick expires it and undoes its deltas like any other
            // stat buff; the cut is over the INTRINSIC stats so the
            // client can compute the same from race, class and level.
            // Then the landing itself: a quarter of max HP and no mana,
            // one-shot, however the player arrived. Not damage, so no
            // stand and no camp cancel ride on it.
            let level = conn.level;
            let intrinsic = crate::char_data::compute(&conn.race, &conn.class, level).stats;
            apply_stat_buff(conn, buffs::res_sickness_buff(level, &intrinsic, now));
            conn.hp = conn
                .hp
                .min((conn.max_hp * buffs::RES_SICKNESS_ARRIVAL_HP_FRACTION).max(1.0));
            conn.mp = 0.0;
            regen::mark_dirty(conn);
        }
        let recipients: Vec<ClientId> = connections
            .iter()
            .filter(|(_, c)| c.in_world)
            .map(|(id, _)| *id)
            .collect();
        if let Some(conn) = connections.get(&responder_cid) {
            handlers::fan_out_buff_snapshot(&mut *server, &recipients, conn);
            handlers::fan_out_health_update(
                &mut *server,
                &recipients,
                responder,
                conn.hp,
                conn.max_hp,
            );
            handlers::fan_out_mana_update(
                &mut *server,
                &recipients,
                responder,
                conn.mp,
                conn.max_mp,
            );
        }
        handlers::fan_out_chat_message(
            &mut *server,
            &[responder_cid],
            "",
            protocol::world::ChatChannel::System,
            "You are exhausted.",
        );
        tracing::info!(
            char_id = responder,
            corpse_id,
            xp_percent,
            refund,
            "resurrection accepted"
        );
    }
}
