//! Loot (steps 4ka, 4jc, 4k and 4k-bis): taking from loot bags and corpses, ground
//! pickups to the cursor, and bags and corpses expiring.

use super::*;

/// Corpse / resurrection — a corpse despawns ONLY when a loot action emptied it:
/// it held something before and is empty now. A corpse that was ALREADY empty (a
/// naked-death res anchor) is NOT removed by a Take-All — it lingers for a Cleric
/// resurrection. A named predicate so this linger rule is testable and hard to
/// flip by accident (see the corpse-loot branch above).
pub(super) fn corpse_emptied_by_loot(had_content: bool, empty_now: bool) -> bool {
    had_content && empty_now
}

/// What somebody is told who reaches for a bag or a body that is not there, or
/// is too far away: one answer for both, so that asking by id says from
/// nowhere what lies where.
const OUT_OF_REACH: &str = "That is gone, or out of your reach.";

/// Whose turn it is to take from `bag`, where it is anybody's: the first reach
/// into a Round Robin group's kill gives it to the next of them who could take
/// it now, and moves the group's turn on. `None`: anyone with rights to it.
///
/// The group is the one that made the kill, wherever the killer has gone since.
/// A turn stays with whoever has it while they are in the world, whoever leaves
/// the group, but for one thing: a leader who sets the group to Free-for-all
/// sets free what lies there as well. Somebody whose link has dropped cannot
/// take it, and until 2026-12-31 nobody else could either: it lay there, coin
/// and all, until it was gone.
fn whose_turn(
    bag: &mut LootBag,
    connections: &HashMap<ClientId, PerConnection>,
    group_manager: &mut GroupManager,
) -> Option<ClientId> {
    let group = bag.group?;
    let here = |id: &ClientId| {
        connections
            .get(id)
            .is_some_and(|c| c.in_world && c.linkdead_since.is_none() && !c.clean_disconnect)
    };
    if let Some(turn) = bag.assigned_looter.filter(here) {
        return (!group_manager.free_for_all(group, turn)).then_some(turn);
    }
    let next = group_manager.next_loot_turn(group, |id| {
        // Never the dead, nor someone who cannot loot (in flight, or aboard a
        // vehicle): the turn would be wasted.
        bag.can_loot(id)
            && here(&id)
            && connections.get(&id).is_some_and(|c| {
                !c.untouchable()
                    && !c.death_processed
                    && c.hp > 0.0
                    && c.pos.distance_to(bag.pos) <= GROUP_SHARE_RANGE
            })
    });
    bag.assigned_looter = next;
    next
}

/// Somebody is about to leave their group, or to be put out of it: the group's
/// kills that nobody has reached into yet, or whose turn was somebody's who has
/// gone, are given out in turn first, the oldest to whoever is next.
///
/// The turns are the group's, and go with it. Without this a killer had only to
/// leave, or a leader to put out whoever was next, to take what was another's.
pub(super) fn settle_turns(
    loot_bags: &mut HashMap<EntityId, LootBag>,
    connections: &HashMap<ClientId, PerConnection>,
    group_manager: &mut GroupManager,
    leaver: ClientId,
) {
    let Some(group) = group_manager.group_of(leaver).map(|g| g.id) else {
        return;
    };
    let mut unclaimed: Vec<&mut LootBag> = loot_bags
        .values_mut()
        .filter(|bag| bag.group == Some(group))
        .collect();
    unclaimed.sort_unstable_by_key(|bag| bag.id);
    for bag in unclaimed {
        whose_turn(bag, connections, group_manager);
    }
}

pub(super) async fn apply_loot_intents(
    world: &mut WorldState,
    q: &mut Intents,
    _now: Instant,
    in_world_recipients_now: &[ClientId],
) {
    let WorldState {
        pool,
        server,
        connections,
        aoi,
        loot_bags,
        group_manager,
        corpses,
        ..
    } = world;
    let Intents {
        loot_intents,
        loot_to_cursor_intents,
        ..
    } = q;
    // 4ka. Apply loot pickup intents. For each: validate bag, slot
    //      bounds, and looter range. On success drain the relevant
    //      stack(s), send LootGranted privately to the looter, and
    //      either show what is left (LootBagSpawn) to whoever is
    //      in view and has room, and to the looter always, or take
    //      the empty bag out of their view (EntityDespawn).
    //      Every refusal is answered: a loot window stays open when
    //      its player walks off or somebody else empties the bag.
    //
    //      Everyone who took an item out of a loot bag this tick (here or
    //      by the ground pickup in 4jc) is saved once after both phases.
    //      A dropped stack left its dropper's saved inventory the moment
    //      it hit the ground; left unsaved in the picker's hands until the
    //      checkpoint, a crash would lose it, the dropper's own regrab
    //      included.
    let mut bag_looters: Vec<ClientId> = Vec::new();
    // The bags something was taken from, and who took it.
    let mut changed_bags: Vec<(EntityId, Vec<ClientId>)> = Vec::new();
    if !loot_intents.is_empty() {
        for intent in loot_intents.drain(..) {
            let Some(looter_conn) = connections.get(&(intent.looter as ClientId)) else {
                continue;
            };
            // Asked again here: loot let through with the body on foot is not
            // taken from the seat a `Board` of the same tick gave it
            // (`handlers::untouchable_refusal`).
            if let Some(refusal) = handlers::untouchable_refusal(looter_conn) {
                handlers::send_refusal(&mut *server, intent.looter as ClientId, refusal);
                continue;
            }
            let looter_pos = looter_conn.pos;

            // Corpse / resurrection Slice 2 — corpse loot. Corpses share the
            // loot-bag id partition, so a LootItem/LootAll keyed by a
            // corpse_id lands here; resolve corpses FIRST, then fall through
            // to loot bags. Owner-only, no group/round-robin/coin-split (you
            // take your own gear back to your own bags), and unlike a
            // transient bag the corpse is DB-backed so the take is persisted
            // atomically (db::apply_corpse_loot). A corpse LOOTED empty
            // despawns; a corpse that was BORN empty (naked death) lingers as
            // a res anchor — the despawn here only fires from a loot action.
            if corpses.contains_key(&intent.bag_id) {
                let corpse_id = intent.bag_id;
                let looter_cid = intent.looter as ClientId;
                // Range + owner gate (read-only).
                {
                    let Some(corpse) = corpses.get(&corpse_id) else {
                        continue;
                    };
                    if !(corpse.pos.distance_to(looter_pos) <= LOOT_PICKUP_RANGE) {
                        handlers::send_loot_rejected(
                            &mut *server,
                            looter_cid,
                            OUT_OF_REACH.to_string(),
                        );
                        continue;
                    }
                    if corpse.owner_char != intent.looter as i64 {
                        handlers::send_loot_rejected(
                            &mut *server,
                            looter_cid,
                            "That is not your corpse.".to_string(),
                        );
                        continue;
                    }
                }
                // Flush the looter's other dirty stores FIRST. The corpse
                // transaction below rewrites the inventory and wallet but
                // not the vaults, so an unsaved bank withdrawal would ride
                // into the DB inventory while the vault row still held the
                // item: a crash then leaves it in both. Flushed beforehand,
                // each commit records a state that was whole in memory.
                if let Some(c) = connections.get_mut(&looter_cid) {
                    if let Err(e) = persistence::persist_dirty_stores(pool, c).await {
                        tracing::error!(corpse_id, error = %e, "pre-loot store flush failed; corpse loot refused");
                        handlers::send_loot_rejected(
                            &mut *server,
                            looter_cid,
                            "You can't loot that right now. Try again.".to_string(),
                        );
                        continue;
                    }
                }
                // Nothing below removes the corpse from the map before the
                // persist, so one borrow serves the whole take.
                let Some(corpse) = corpses.get_mut(&corpse_id) else {
                    continue;
                };
                // Pre-loot snapshot. The take mutates in-memory BEFORE it is
                // persisted; if the atomic persist fails we roll the in-memory
                // side back to exactly this so it matches the rolled-back DB
                // (no dupe, no loss). Every client message is also DEFERRED
                // until the persist commits, so a rollback has nothing to
                // un-send. `had_content` decides linger-vs-despawn: only a
                // corpse that HELD something and is now empty is "looted clean";
                // a born-empty corpse (naked-death res anchor) lingers.
                let corpse_items_before: Vec<(String, u32, Option<u8>)> = corpse
                    .items
                    .iter()
                    .map(|s| (s.item_path.clone(), s.count, s.equip_slot))
                    .collect();
                let corpse_coins_before = corpse.coins;
                let had_content = !corpse_items_before.is_empty()
                    || corpse_coins_before != protocol::world::Coins::ZERO;
                let (inv_before, coins_before, ledger_before) = match connections.get(&looter_cid) {
                    Some(c) => (c.inventory.clone(), c.coins, c.ledger_mark()),
                    None => continue,
                };

                // Coins: credited WHOLE to the owner (their own carried wallet
                // returning — no group split), then the corpse's coin is zeroed.
                let mut coin_update: Option<protocol::world::Coins> = None;
                // Returned TIER BY TIER, not as a copper total.
                //
                // This used to flatten the corpse to `total_copper()` and add
                // it back with `add_payout`, which re-normalises: a player who
                // died holding 312 copper got back 3 silver 12 copper. The
                // value matched, but coin weight is charged flat PER COIN, so
                // 312 coins became 15 and they rose lighter than they fell.
                // Dying was a way to compress your purse. The four tiers are
                // deliberately independent stacks, so what went onto the corpse
                // is what comes back off it.
                let corpse_coins = {
                    let c = corpse.coins;
                    corpse.coins = protocol::world::Coins::ZERO;
                    c
                };
                if corpse_coins != protocol::world::Coins::ZERO {
                    if let Some(c) = connections.get_mut(&looter_cid) {
                        c.coins = c.coins.add_each(corpse_coins);
                        c.coins_dirty = true;
                        c.ledger(ledger::coin_event(
                            ItemAction::CorpseCoins,
                            corpse_coins.total_copper(),
                            Some(format!("corpse:{corpse_id}")),
                        ));
                        coin_update = Some(c.coins);
                    }
                }
                // Items: take one (slot) or all (None) off the corpse.
                let mut granted: Vec<(String, u32, Option<u8>)> = Vec::new();
                {
                    match intent.slot {
                        Some(idx) => {
                            let i = idx as usize;
                            if i < corpse.items.len() {
                                let stack = corpse.items.remove(i);
                                granted.push((stack.item_path, stack.count, stack.equip_slot));
                            }
                        }
                        None => {
                            for stack in corpse.items.drain(..) {
                                granted.push((stack.item_path, stack.count, stack.equip_slot));
                            }
                        }
                    }
                }
                // Worn gear first, so it goes back on before the carried
                // stacks fill the bags (a stable sort keeps each group in
                // corpse order).
                granted.sort_by_key(|(_, _, worn)| worn.is_none());
                // Corpse auto-re-equip, then the bags. Gear worn at death goes
                // back on the slot it was worn in when that slot is empty and
                // still takes it (`restore_worn`); anything else goes to the
                // bags by the same add_item_locating path the bag loot uses,
                // and a full inventory refunds the unplaced portion to the
                // corpse, keeping its worn slot for a later loot. Collect the
                // client deltas: nothing is sent until the persist commits.
                let mut inv_deltas: Vec<(String, u32, String, u32)> = Vec::new();
                let mut granted_lines: Vec<(String, u32)> = Vec::new();
                let mut reequipped: u32 = 0;
                let mut left_on_corpse: u32 = 0;
                for (path, count, worn) in granted {
                    if let Some(slot) = worn {
                        if let Some(conn) = connections.get_mut(&looter_cid) {
                            if conn.inventory.restore_worn(&path, count, slot) {
                                conn.inventory_dirty = true;
                                conn.ledger(ledger::item_event(
                                    ItemAction::CorpseLoot,
                                    &path,
                                    count,
                                    i64::from(count),
                                    Some(format!("corpse:{corpse_id}")),
                                ));
                                reequipped += 1;
                                inv_deltas.push((
                                    "equip".to_string(),
                                    slot as u32,
                                    path.clone(),
                                    count,
                                ));
                                granted_lines.push((path, count));
                                continue;
                            }
                        }
                    }
                    let mut placed_count: u32 = 0;
                    let mut leftover_count: u32 = count;
                    if let Some(conn) = connections.get_mut(&looter_cid) {
                        if let Ok((touched, leftover)) =
                            conn.inventory.add_item_locating(&path, count)
                        {
                            for (loc, slot) in &touched {
                                if let Some((p, c)) = conn.inventory.peek_at(loc, *slot) {
                                    inv_deltas.push((loc.clone(), *slot, p, c));
                                }
                            }
                            placed_count = count - leftover;
                            leftover_count = leftover;
                            conn.inventory_dirty = true;
                            if placed_count > 0 {
                                conn.ledger(ledger::item_event(
                                    ItemAction::CorpseLoot,
                                    &path,
                                    placed_count,
                                    i64::from(placed_count),
                                    Some(format!("corpse:{corpse_id}")),
                                ));
                            }
                        }
                    }
                    if placed_count > 0 {
                        granted_lines.push((path.clone(), placed_count));
                    }
                    if leftover_count > 0 {
                        left_on_corpse += 1;
                        corpse.items.push(loot::LootItemStack {
                            item_path: path,
                            count: leftover_count,
                            equip_slot: worn,
                        });
                    }
                }
                // Gear went back on: the gear bonuses and max resources change
                // with it (fanned after the persist commits, below).
                let mut resources_changed = false;
                if reequipped > 0 {
                    if let Some(conn) = connections.get_mut(&looter_cid) {
                        resources_changed =
                            inventory::recompute_equipped_stats(conn).any_resource_max_changed();
                    }
                    tracing::info!(
                        corpse_id,
                        char_id = intent.looter,
                        reequipped,
                        "corpse loot put worn gear back on"
                    );
                }
                // Post-drain corpse state for the atomic persist + the despawn
                // decision; this is the take's last use of the corpse borrow,
                // so nothing holds it across the await below.
                let (corpse_items_now, corpse_coins_now, corpse_pos, corpse_empty) = (
                    corpse
                        .items
                        .iter()
                        .map(|s| (s.item_path.clone(), s.count, s.equip_slot))
                        .collect::<Vec<(String, u32, Option<u8>)>>(),
                    corpse.coins,
                    corpse.pos,
                    corpse.items.is_empty() && corpse.coins == protocol::world::Coins::ZERO,
                );
                let delete_now = corpse_emptied_by_loot(had_content, corpse_empty);
                // Persist ATOMICALLY: looter inventory + wallet AND the corpse
                // (rewritten, or DELETED when looted empty) in ONE tx, so a
                // crash can't dupe/lose. Extract the owned rows + wallet FIRST
                // so no `connections` borrow is held across the await.
                let persist_data = connections
                    .get(&looter_cid)
                    .map(|c| (c.inventory.to_rows(), c.coins, c.item_events.clone()));
                let persist_ok = if let Some((inv_rows, looter_coins, events)) = persist_data {
                    match db::apply_corpse_loot(
                        pool,
                        intent.looter as i64,
                        &inv_rows,
                        looter_coins,
                        corpse_id as i64,
                        &corpse_items_now,
                        corpse_coins_now,
                        delete_now,
                        &events,
                    )
                    .await
                    {
                        Ok(()) => true,
                        Err(e) => {
                            tracing::error!(corpse_id, error = %e, "apply_corpse_loot persist failed");
                            false
                        }
                    }
                } else {
                    false
                };

                if persist_ok {
                    // Durable — clear the dirty flags and NOW push the deferred
                    // client updates, then despawn / refresh the window.
                    if let Some(c) = connections.get_mut(&looter_cid) {
                        c.inventory_dirty = false;
                        c.coins_dirty = false;
                        // apply_corpse_loot wrote the whole queue.
                        c.item_events.clear();
                    }
                    if let Some(coins) = coin_update {
                        handlers::send_coins_update(&mut *server, looter_cid, coins);
                    }
                    for (loc, slot, item_path, total_count) in inv_deltas {
                        handlers::send_inventory_delta(
                            &mut *server,
                            looter_cid,
                            loc,
                            slot,
                            Some(item_path),
                            total_count,
                        );
                    }
                    for (path, n) in granted_lines {
                        handlers::send_loot_granted(&mut *server, looter_cid, path, n);
                    }
                    if resources_changed {
                        if let Some(conn) = connections.get(&looter_cid) {
                            handlers::fan_out_resources(
                                &mut *server,
                                in_world_recipients_now,
                                conn,
                            );
                        }
                    }
                    // Say why anything is still on the body, instead of
                    // leaving the player to work out that the bags filled.
                    if left_on_corpse > 0 {
                        let line = if left_on_corpse == 1 {
                            "Your bags are full: one item stays on your corpse.".to_string()
                        } else {
                            format!(
                                "Your bags are full: {left_on_corpse} items stay on your corpse."
                            )
                        };
                        handlers::send_refusal(&mut *server, looter_cid, &line);
                    }
                    if delete_now {
                        // Looted clean -> the body vanishes (the DB rows were
                        // already deleted inside apply_corpse_loot's tx).
                        corpses.remove(&corpse_id);
                        let cell = aoi::cell_for(corpse_pos.x, corpse_pos.z);
                        aoi.remove(corpse_id, cell);
                        let visible = aoi.entities_visible_from(cell);
                        for &recipient in in_world_recipients_now.iter() {
                            if visible.contains(&recipient) {
                                handlers::send_entity_despawn(&mut *server, recipient, corpse_id);
                            }
                        }
                        tracing::info!(
                            corpse_id,
                            char_id = intent.looter,
                            "corpse looted empty — despawned"
                        );
                    } else if let Some(corpse) = corpses.get(&corpse_id) {
                        handlers::send_corpse_contents(&mut *server, looter_cid, corpse);
                    }
                } else {
                    // Persist failed — roll the in-memory side back to the
                    // pre-loot snapshot so it matches the rolled-back DB (no
                    // dupe, no loss), and tell the owner the loot didn't take.
                    // No optimistic messages were sent, so there's nothing to
                    // correct on the client beyond the refreshed window.
                    if let Some(corpse) = corpses.get_mut(&corpse_id) {
                        corpse.items = corpse_items_before
                            .into_iter()
                            .map(|(item_path, count, equip_slot)| loot::LootItemStack {
                                item_path,
                                count,
                                equip_slot,
                            })
                            .collect();
                        corpse.coins = corpse_coins_before;
                    }
                    if let Some(conn) = connections.get_mut(&looter_cid) {
                        conn.inventory = inv_before;
                        conn.coins = coins_before;
                        conn.ledger_rollback(ledger_before);
                        // Undo the gear bonuses of anything put back on.
                        if reequipped > 0 {
                            inventory::recompute_equipped_stats(conn);
                        }
                    }
                    handlers::send_loot_rejected(
                        &mut *server,
                        looter_cid,
                        "Couldn't loot the corpse — try again.".to_string(),
                    );
                    if let Some(corpse) = corpses.get(&corpse_id) {
                        handlers::send_corpse_contents(&mut *server, looter_cid, corpse);
                    }
                }
                continue;
            }

            let within = |b: &&mut LootBag| b.pos.distance_to(looter_pos) <= LOOT_PICKUP_RANGE;
            let Some(bag) = loot_bags.get_mut(&intent.bag_id).filter(within) else {
                handlers::send_loot_rejected(
                    &mut *server,
                    intent.looter as ClientId,
                    OUT_OF_REACH.to_string(),
                );
                continue;
            };
            // Loot rights: only the kill-creditor and their group may
            // take an owned corpse. Public bags (dropped items) are
            // open to anyone in range.
            if !bag.can_loot(intent.looter as ClientId) {
                tracing::info!(
                    char_id = intent.looter,
                    bag_id = intent.bag_id,
                    "loot rejected: not the owner or owner's group"
                );
                handlers::send_loot_rejected(
                    &mut *server,
                    intent.looter as ClientId,
                    "That isn't your loot.".to_string(),
                );
                continue;
            }
            // Round Robin (`whose_turn`): only they may take its items. The
            // coin block below ignores the turn, but a rejected click
            // `continue`s before it — so coin is only ever paid out to
            // the rightful looter, not whoever clicks first.
            if let Some(turn) = whose_turn(bag, connections, group_manager) {
                if (intent.looter as ClientId) != turn {
                    tracing::info!(
                        char_id = intent.looter,
                        bag_id = intent.bag_id,
                        assigned = turn,
                        "loot rejected: not your turn (round robin)"
                    );
                    handlers::send_loot_rejected(
                        &mut *server,
                        intent.looter as ClientId,
                        "Not your turn to loot.".to_string(),
                    );
                    continue;
                }
            }
            // Validate the slot BEFORE paying any coin. This check used to
            // sit after the payout, so a bad slot index still zeroed the
            // bag's coin and credited it, then bailed with nothing said: the
            // player saw coin arrive and no item. Not a dupe (the coin is
            // credited once either way), but mutate-then-validate is the
            // opposite of the rule the store transactions follow.
            if let Some(idx) = intent.slot {
                if idx as usize >= bag.items.len() {
                    tracing::info!(
                        char_id = intent.looter,
                        bag_id = intent.bag_id,
                        slot = idx,
                        "loot rejected: no such slot in the bag"
                    );
                    handlers::send_loot_rejected(
                        &mut *server,
                        intent.looter as ClientId,
                        "That isn't there any more.".to_string(),
                    );
                    continue;
                }
            }
            // Coin: credited on the first loot action against the bag,
            // then zeroed. Unified rule (group_loot_and_coin.md): the
            // looter alone gets it if they have /autosplit off; otherwise it
            // splits evenly among those whose kill it was (`bag.rights`) who
            // are within GROUP_SHARE_RANGE of the corpse, remainder copper to
            // the looter.
            let mut taken = false;
            let mut bags_full = false;
            if bag.coins != protocol::world::Coins::ZERO {
                taken = true;
                let pot = bag.coins.total_copper();
                bag.coins = protocol::world::Coins::ZERO;
                let bag_pos = bag.pos;
                let looter_cid = intent.looter as ClientId;
                let looter_autosplit = connections
                    .get(&looter_cid)
                    .map(|c| c.autosplit)
                    .unwrap_or(false);
                // Coin distribution follows the looter's /autosplit
                // flag regardless of loot mode (RR vs FFA only governs
                // item turns): autosplit on → split among the group that made
                // the kill, whoever has left it or joined it since (until
                // 2026-12-31 it went by the group of the moment, and whoever
                // left it first had all there was); off → the looter keeps it
                // (master-looter case is FFA + autosplit off).
                let mut recipients: Vec<ClientId> = Vec::new();
                if looter_autosplit {
                    // No share for someone nothing can touch (in flight, or
                    // aboard a vehicle): coin is earned where a mob could
                    // answer.
                    let near = |c: &PerConnection| {
                        c.in_world
                            && !c.untouchable()
                            && c.pos.distance_to(bag_pos) <= GROUP_SHARE_RANGE
                    };
                    let shares = bag.rights.iter().copied();
                    recipients.extend(shares.filter(|id| connections.get(id).is_some_and(near)));
                }
                // Autosplit off, or nobody eligible nearby → the
                // looter takes it all (coin is never destroyed).
                if recipients.is_empty() {
                    recipients.push(looter_cid);
                }
                let n = recipients.len() as i64;
                let base_share = pot / n;
                let remainder = pot - base_share * n;
                for &r in &recipients {
                    let mut amount = base_share;
                    if r == looter_cid {
                        amount += remainder;
                    }
                    if amount <= 0 {
                        continue;
                    }
                    if let Some(c) = connections.get_mut(&r) {
                        c.coins.add_payout(amount);
                        c.coins_dirty = true;
                        c.ledger(ledger::coin_event(
                            ItemAction::LootCoins,
                            amount,
                            Some(format!("bag:{}", intent.bag_id)),
                        ));
                        let coins_after = c.coins;
                        handlers::send_coins_update(&mut *server, r, coins_after);
                    }
                }
                tracing::info!(
                    char_id = intent.looter,
                    bag_id = intent.bag_id,
                    pot,
                    recipients = recipients.len(),
                    split = looter_autosplit,
                    "coin looted"
                );
            }
            // The ledger: a creature's bag is loot, a player's drop a
            // pickup, named by the bag and what it was.
            let loot_kind = if bag.creature_name.is_empty() {
                ItemAction::Pickup
            } else {
                ItemAction::Loot
            };
            let loot_detail = if bag.creature_name.is_empty() {
                format!("bag:{}", intent.bag_id)
            } else {
                format!("bag:{} {}", intent.bag_id, bag.creature_name)
            };
            let mut granted: Vec<(String, u32)> = Vec::new();
            match intent.slot {
                Some(idx) => {
                    let i = idx as usize;
                    if i >= bag.items.len() {
                        continue;
                    }
                    let stack = bag.items.remove(i);
                    granted.push((stack.item_path, stack.count));
                }
                None => {
                    let drained: Vec<_> = bag.items.drain(..).collect();
                    for stack in drained {
                        granted.push((stack.item_path, stack.count));
                    }
                }
            }
            for (path, count) in granted {
                // Track 13.2 / 14.1 — server-side inventory mutation
                // + authoritative slot pick. add_item_locating may
                // touch multiple slots (stack-top-up + spill into
                // new slots, each capped at the registry's
                // max_stack); we fan one InventoryDelta per
                // touched slot. Anything that doesn't fit becomes
                // `leftover`, which we refund to the loot bag so
                // the player can pick it up later.
                let looter_cid = intent.looter as ClientId;
                let mut touched_deltas: Vec<(String, u32, String, u32)> = Vec::new();
                let mut placed_count: u32 = 0;
                let mut leftover_count: u32 = 0;
                if let Some(conn) = connections.get_mut(&looter_cid) {
                    match conn.inventory.add_item_locating(&path, count) {
                        Ok((touched, leftover)) => {
                            if !touched.is_empty() {
                                conn.inventory_dirty = true;
                            }
                            for (loc, slot) in &touched {
                                if let Some((p, c)) = conn.inventory.peek_at(loc, *slot) {
                                    touched_deltas.push((loc.clone(), *slot, p, c));
                                }
                            }
                            placed_count = count - leftover;
                            leftover_count = leftover;
                            if placed_count > 0 {
                                conn.ledger(ledger::item_event(
                                    loot_kind,
                                    &path,
                                    placed_count,
                                    i64::from(placed_count),
                                    Some(loot_detail.clone()),
                                ));
                            }
                        }
                        Err(e) => {
                            tracing::info!(
                                char_id = intent.looter,
                                item_path = %path,
                                count,
                                error = %e,
                                "server inventory add_item rejected; loot stack refunded to bag",
                            );
                            leftover_count = count;
                        }
                    }
                }
                for (loc, slot, item_path, total_count) in touched_deltas {
                    handlers::send_inventory_delta(
                        &mut *server,
                        looter_cid,
                        loc,
                        slot,
                        Some(item_path),
                        total_count,
                    );
                }
                if placed_count > 0 {
                    taken = true;
                    handlers::send_loot_granted(
                        &mut *server,
                        looter_cid,
                        path.clone(),
                        placed_count,
                    );
                    if !bag_looters.contains(&looter_cid) {
                        bag_looters.push(looter_cid);
                    }
                }
                if leftover_count > 0 {
                    bags_full = true;
                    let left = loot::LootItemStack {
                        item_path: path,
                        count: leftover_count,
                        equip_slot: None,
                    };
                    bag.put_back(left, intent.slot.map(|i| i as usize));
                    tracing::info!(
                        char_id = intent.looter,
                        bag_id = bag.id,
                        leftover = leftover_count,
                        "loot partially placed; remainder refunded to bag"
                    );
                }
            }
            // Whatever else came with it: a body's coin goes to the purse, and
            // the window showed the coin gone and the item still there, with
            // no word of why.
            if bags_full {
                handlers::send_loot_rejected(
                    &mut *server,
                    intent.looter as ClientId,
                    "Your bags are full.".to_string(),
                );
            }
            // Track 7: capture position before potentially removing the bag.
            let bag_id = bag.id;
            let bag_pos = bag.pos;
            let bag_cell = aoi::cell_for(bag_pos.x, bag_pos.z);
            let bag_visible = aoi.entities_visible_from(bag_cell);
            if bag.is_empty() {
                loot_bags.remove(&bag_id);
                aoi.remove(bag_id, bag_cell);
                for &recipient in in_world_recipients_now.iter() {
                    if bag_visible.contains(&recipient) {
                        handlers::send_entity_despawn(&mut *server, recipient, bag_id);
                    }
                }
            } else if taken {
                let looter_cid = intent.looter as ClientId;
                match changed_bags.iter_mut().find(|(id, _)| *id == bag_id) {
                    Some((_, takers)) => takers.push(looter_cid),
                    None => changed_bags.push((bag_id, vec![looter_cid])),
                }
            }
        }
        // What is left in the bags something was taken from, once each however
        // many hands were in them. (Sent for every message until 2026-12-31,
        // the whole bag to everybody in view, with something taken or not.)
        for (bag_id, takers) in changed_bags {
            let Some(bag) = loot_bags.get(&bag_id) else {
                continue;
            };
            let visible = aoi.entities_visible_from(aoi::cell_for(bag.pos.x, bag.pos.z));
            let to: Vec<ClientId> = in_world_recipients_now
                .iter()
                .copied()
                .filter(|id| visible.contains(id))
                .collect();
            show_what_is_left(&mut *server, connections, &to, &takers, bag);
        }
    }

    // 4jc. PD_W0027 — ground pickup to the cursor. Same gates as the
    //      loot window (range, loot rights, round-robin turn), plus the
    //      cursor rules: only a bag holding exactly one item stack and
    //      zero coin qualifies, and the hand must be empty. The take is
    //      atomic within this block — stack out, cursor in, bag gone,
    //      deltas fanned — so no error path leaves a half-state.
    if !loot_to_cursor_intents.is_empty() {
        for (looter, bag_id) in loot_to_cursor_intents.drain(..) {
            let looter_cid = looter as ClientId;
            let Some(looter_conn) = connections.get(&looter_cid) else {
                continue;
            };
            if let Some(refusal) = handlers::untouchable_refusal(looter_conn) {
                handlers::send_refusal(&mut *server, looter_cid, refusal);
                continue;
            }
            let looter_pos = looter_conn.pos;
            let (stack, dropped_by_a_player) = {
                let within = |b: &&mut LootBag| b.pos.distance_to(looter_pos) <= LOOT_PICKUP_RANGE;
                let Some(bag) = loot_bags.get_mut(&bag_id).filter(within) else {
                    handlers::send_refusal(&mut *server, looter_cid, OUT_OF_REACH);
                    continue;
                };
                if !bag.can_loot(looter_cid) {
                    tracing::info!(
                        looter,
                        bag_id,
                        "pickup rejected: not the owner or owner's group"
                    );
                    handlers::send_loot_rejected(
                        &mut *server,
                        looter_cid,
                        "That isn't your loot.".to_string(),
                    );
                    continue;
                }
                // Round Robin claims the turn exactly as the loot-window
                // path does — a left-click pickup must not dodge the
                // group's rotation.
                if let Some(turn) = whose_turn(bag, connections, group_manager) {
                    if looter_cid != turn {
                        tracing::info!(
                            looter,
                            bag_id,
                            assigned = turn,
                            "pickup rejected: not your turn (round robin)"
                        );
                        handlers::send_loot_rejected(
                            &mut *server,
                            looter_cid,
                            "Not your turn to loot.".to_string(),
                        );
                        continue;
                    }
                }
                if bag.items.len() != 1 || bag.coins != protocol::world::Coins::ZERO {
                    handlers::send_refusal(
                        &mut *server,
                        looter_cid,
                        "There's more than one thing there. Right-click to loot.",
                    );
                    continue;
                }
                (bag.items[0].clone(), bag.creature_name.is_empty())
            };
            let Some(conn) = connections.get_mut(&looter_cid) else {
                continue;
            };
            if conn.inventory.cursor.is_some() {
                handlers::send_refusal(
                    &mut *server,
                    looter_cid,
                    "You're already holding something.",
                );
                continue;
            }
            // Commit: bag out, cursor in, world told. All in this tick. The
            // bag leaves the map first, so a bag that is somehow gone moves
            // nothing.
            let Some(bag) = loot_bags.remove(&bag_id) else {
                continue;
            };
            conn.inventory.cursor = Some(crate::world::inventory::InventoryEntry {
                item_path: stack.item_path.clone(),
                count: stack.count,
            });
            conn.inventory_dirty = true;
            conn.ledger(ledger::item_event(
                if dropped_by_a_player {
                    ItemAction::Pickup
                } else {
                    ItemAction::Loot
                },
                &stack.item_path,
                stack.count,
                i64::from(stack.count),
                Some(format!("bag:{bag_id}")),
            ));
            handlers::send_inventory_delta(
                &mut *server,
                looter_cid,
                "cursor".to_string(),
                0,
                Some(stack.item_path.clone()),
                stack.count,
            );
            let item_name = items::lookup(&stack.item_path)
                .map(|i| i.name.clone())
                .unwrap_or_else(|| "the item".to_string());
            handlers::send_system_line(
                &mut *server,
                looter_cid,
                &format!("You pick up {}.", item_name),
            );
            let bag_cell = aoi::cell_for(bag.pos.x, bag.pos.z);
            let bag_visible = aoi.entities_visible_from(bag_cell);
            aoi.remove(bag_id, bag_cell);
            for &recipient in in_world_recipients_now.iter() {
                if bag_visible.contains(&recipient) {
                    handlers::send_entity_despawn(&mut *server, recipient, bag_id);
                }
            }
            tracing::info!(
                looter,
                bag_id,
                item = %stack.item_path,
                count = stack.count,
                "ground item picked up to cursor"
            );
            if !bag_looters.contains(&looter_cid) {
                bag_looters.push(looter_cid);
            }
        }
    }
    // One save per looter for everything taken from bags this tick (see 4ka).
    // A failure leaves the stores dirty for the checkpoint to retry.
    for looter_cid in bag_looters {
        if let Some(conn) = connections.get_mut(&looter_cid) {
            if let Err(e) = persistence::persist_dirty_stores(pool, conn).await {
                tracing::warn!(looter = looter_cid, error = %e, "post-loot store save failed; the checkpoint will retry");
            }
        }
    }
}

pub(super) async fn expire_bags_and_corpses(
    world: &mut WorldState,
    _q: &mut Intents,
    now: Instant,
    in_world_recipients_now: &[ClientId],
) {
    let WorldState {
        pool,
        server,
        aoi,
        loot_bags,
        corpses,
        ..
    } = world;
    // 4k. Loot bag expiry. Bags linger LOOT_BAG_LINGER_SECS so
    //     players have time to walk over and click; afterwards we
    //     fan out EntityDespawn and drop the bag. Bags emptied
    //     mid-life by the apply phase above already despawned via
    //     EntityDespawn there — this loop only catches bags that
    //     ran out the clock without being looted.
    let bag_linger = Duration::from_secs_f32(LOOT_BAG_LINGER_SECS);
    let mut expired_bags: Vec<EntityId> = Vec::new();
    for bag in loot_bags.values() {
        if now.duration_since(bag.spawned_at) >= bag_linger {
            expired_bags.push(bag.id);
        }
    }
    for id in expired_bags {
        if let Some(bag) = loot_bags.remove(&id) {
            // Track 7: remove from AOI; fan EntityDespawn only to visible players.
            let bag_cell = aoi::cell_for(bag.pos.x, bag.pos.z);
            aoi.remove(id, bag_cell);
            let visible = aoi.entities_visible_from(bag_cell);
            for &recipient in in_world_recipients_now.iter() {
                if visible.contains(&recipient) {
                    handlers::send_entity_despawn(&mut *server, recipient, id);
                }
            }
        }
    }

    // 4k-bis. Corpse / resurrection Slice 1 — corpse decay. Corpses linger
    //     much longer than loot bags (CORPSE_LINGER_SECS); on expiry the
    //     corpse + its gear are gone for good: despawn to visible peers,
    //     remove from AOI + map, AND delete the DB rows so a restart can't
    //     bring it back.
    let corpse_linger = Duration::from_secs_f32(crate::world::corpses::CORPSE_LINGER_SECS);
    let mut expired_corpses: Vec<EntityId> = Vec::new();
    for corpse in corpses.values() {
        if now.duration_since(corpse.spawned_at) >= corpse_linger {
            expired_corpses.push(corpse.id);
        }
    }
    for id in expired_corpses {
        if let Some(corpse) =
            remove_corpse(pool, server, aoi, corpses, in_world_recipients_now, id).await
        {
            tracing::info!(
                corpse_id = id,
                char_id = corpse.owner_char,
                "corpse decayed — gear lost"
            );
        }
    }
}

/// Takes a corpse out of the world for good, with whatever is still on it: out
/// of the map and the grid, off the screens of everybody who can see it, and
/// out of the database, so a restart cannot bring it back. For one that has
/// decayed, and for one body more than its owner may leave
/// (`corpses::one_too_many`).
pub(super) async fn remove_corpse(
    pool: &SqlitePool,
    server: &mut RenetServer,
    aoi: &mut AoiGrid,
    corpses: &mut HashMap<EntityId, crate::world::corpses::Corpse>,
    in_world_recipients_now: &[ClientId],
    id: EntityId,
) -> Option<crate::world::corpses::Corpse> {
    let corpse = corpses.remove(&id)?;
    let cell = aoi::cell_for(corpse.pos.x, corpse.pos.z);
    aoi.remove(id, cell);
    let visible = aoi.entities_visible_from(cell);
    for &recipient in in_world_recipients_now.iter() {
        if visible.contains(&recipient) {
            handlers::send_entity_despawn(&mut *server, recipient, id);
        }
    }
    if let Err(e) = db::delete_corpse(pool, id as i64).await {
        tracing::error!(corpse_id = id, error = %e, "delete_corpse failed; its rows stay until it is removed again");
    }
    Some(corpse)
}

#[cfg(test)]
mod tests {
    use super::*;
    use groups::LootMode;

    /// A turn stays with whoever has it while they are there to take it: with
    /// their link gone, or out of the group, it goes on to the next; and it is
    /// never given to the dead or the far away. Until 2026-12-31 it stayed with
    /// somebody who had gone, and what lay there was nobody's until it was
    /// gone too, the coin with it.
    #[test]
    fn a_turn_is_somebodys_who_can_take_it_whoever_leaves_the_group() {
        const KILLER: ClientId = 1;
        let now = Instant::now();
        let mut connections: HashMap<ClientId, PerConnection> = HashMap::new();
        let mut group = GroupManager::new();
        for id in 1..=4 {
            let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), now);
            conn.in_world = true;
            conn.pos = Vec3f::ZERO;
            connections.insert(id, conn);
            if id != KILLER {
                group.record_invite(KILLER, id);
                assert!(group.accept(id, KILLER).is_some());
            }
        }
        let kill = |group: &GroupManager| {
            let (name, coins) = ("Gnoll".to_string(), Default::default());
            LootBag::new(Vec3f::ZERO, Vec::new(), coins, name, Some(KILLER), now)
                .shared_with_the_group(group)
        };
        let turn = |bag: &mut LootBag, conns: &_, group: &mut _| whose_turn(bag, conns, group);
        let mut bag = kill(&group);
        assert_eq!(turn(&mut bag, &connections, &mut group), Some(1));
        assert_eq!(turn(&mut bag, &connections, &mut group), Some(1), "still");
        let mut bag = kill(&group);
        assert_eq!(
            turn(&mut bag, &connections, &mut group),
            Some(2),
            "the next"
        );

        // Its link drops; the one after is dead, and the last a long way off,
        // so it is the killer's.
        connections.get_mut(&2).expect("two").linkdead_since = Some(now);
        connections.get_mut(&3).expect("three").hp = 0.0;
        connections.get_mut(&4).expect("four").pos.x = GROUP_SHARE_RANGE + 1.0;
        assert_eq!(turn(&mut bag, &connections, &mut group), Some(1));
        // Dead or far away with the turn already theirs, they may come back.
        connections.get_mut(&1).expect("one").hp = 0.0;
        assert_eq!(turn(&mut bag, &connections, &mut group), Some(1));

        // Four comes near, has a turn, and the killer leaves the group: what
        // was four's still is.
        connections.get_mut(&4).expect("four").pos.x = 0.0;
        let mut bag = kill(&group);
        assert_eq!(turn(&mut bag, &connections, &mut group), Some(4));
        group.leave(KILLER);
        connections.get_mut(&1).expect("one").hp = 1.0;
        assert_eq!(turn(&mut bag, &connections, &mut group), Some(4));
        assert!(bag.can_loot(4) && bag.can_loot(3) && bag.can_loot(KILLER));
        // Unless they quit the game.
        connections.get_mut(&4).expect("four").clean_disconnect = true;
        assert_eq!(turn(&mut bag, &connections, &mut group), None);
        connections.get_mut(&4).expect("four").clean_disconnect = false;

        // A leader who sets their group to Free-for-all sets what lies there
        // free, and it is whose it was when they think better of it. A killer
        // who has left can do no such thing with a group of their own.
        let mut group = GroupManager::new();
        for (from, id) in [(KILLER, 2), (KILLER, 3), (5, 6)] {
            group.record_invite(from, id);
            assert!(group.accept(id, from).is_some());
        }
        let set = |group: &mut GroupManager, leader, mode| {
            let gid = group.group_of(leader).expect("their group").id;
            group.groups.get_mut(&gid).expect("it").loot_mode = mode;
        };
        connections.get_mut(&2).expect("two").linkdead_since = None;
        let mut bag = kill(&group);
        assert_eq!(turn(&mut bag, &connections, &mut group), Some(1));
        let mut bag = kill(&group);
        assert_eq!(turn(&mut bag, &connections, &mut group), Some(2));
        set(&mut group, KILLER, LootMode::FreeForAll);
        assert_eq!(turn(&mut bag, &connections, &mut group), None);
        set(&mut group, KILLER, LootMode::RoundRobin);
        assert_eq!(turn(&mut bag, &connections, &mut group), Some(2));
        group.leave(KILLER);
        set(&mut group, 5, LootMode::FreeForAll);
        group.record_invite(5, KILLER);
        assert!(group.accept(KILLER, 5).is_some());
        assert_eq!(turn(&mut bag, &connections, &mut group), Some(2));
        // Nor is it theirs when whoever's turn it was has gone: the turn goes
        // on among those they left. (It was looked for in the killer's new
        // group, where nobody else had rights to it.)
        connections.get_mut(&3).expect("three").hp = 1.0;
        connections.get_mut(&2).expect("two").clean_disconnect = true;
        assert_eq!(turn(&mut bag, &connections, &mut group), Some(3));
        connections.get_mut(&2).expect("two").clean_disconnect = false;

        // But whoever has left a group keeps what was theirs, whatever those
        // they left set it to: or a leader had only to put them out first.
        let mut group = GroupManager::new();
        for id in 2..=4 {
            group.record_invite(KILLER, id);
            assert!(group.accept(id, KILLER).is_some());
        }
        let mut bag = kill(&group);
        assert_eq!(turn(&mut bag, &connections, &mut group), Some(1));
        let mut bag = kill(&group);
        assert_eq!(turn(&mut bag, &connections, &mut group), Some(2));
        group.leave(2);
        set(&mut group, KILLER, LootMode::FreeForAll);
        assert_eq!(turn(&mut bag, &connections, &mut group), Some(2));

        // Nobody's kill is nobody's turn.
        let (name, coins) = ("Sack".to_string(), Default::default());
        let mut dropped = LootBag::new(Vec3f::ZERO, Vec::new(), coins, name, None, now);
        assert_eq!(turn(&mut dropped, &connections, &mut group), None);
        assert!(dropped.can_loot(99));
    }

    /// A kill is the group's that made it. Leaving the group, or putting
    /// somebody out of it, gains nobody what was another's, and who joins it
    /// afterwards has no part in it.
    #[test]
    fn leaving_the_group_takes_nobodys_share() {
        let now = Instant::now();
        let mut connections: HashMap<ClientId, PerConnection> = HashMap::new();
        for id in 1..=4 {
            let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), now);
            conn.in_world = true;
            conn.pos = Vec3f::ZERO;
            connections.insert(id, conn);
        }
        let join = |group: &mut GroupManager, id| {
            group.record_invite(1, id);
            assert!(group.accept(id, 1).is_some());
        };
        for leaver in [1, 2] {
            let mut group = GroupManager::new();
            join(&mut group, 2);
            // Four bodies nobody has reached into: one's, two's, one's, two's.
            let mut bags = HashMap::new();
            for _ in 0..4 {
                let (name, coins) = ("Gnoll".to_string(), Default::default());
                let bag = LootBag::new(Vec3f::ZERO, Vec::new(), coins, name, Some(1), now)
                    .shared_with_the_group(&group);
                bags.insert(bag.id, bag);
            }
            join(&mut group, 3);
            group.record_invite(5, 4);
            assert!(group.accept(4, 5).is_some());
            settle_turns(&mut bags, &connections, &mut group, 4);
            assert!(
                bags.values().all(|b| b.assigned_looter.is_none()),
                "somebody else's leaving is nothing to them"
            );
            settle_turns(&mut bags, &connections, &mut group, leaver);
            group.leave(leaver);
            let mut ids: Vec<EntityId> = bags.keys().copied().collect();
            ids.sort_unstable();
            let turns = ids.iter().map(|id| {
                let bag = bags.get_mut(id).expect("there");
                assert!(!bag.can_loot(3) && !bag.can_loot(4));
                assert!(bag.can_loot(1) && bag.can_loot(2));
                whose_turn(bag, &connections, &mut group)
            });
            let turns: Vec<_> = turns.collect();
            let by_turns = [Some(1), Some(2), Some(1), Some(2)];
            assert_eq!(turns, by_turns, "{leaver} left");
        }
    }

    /// What lies there in the name of somebody who has gone is given to the
    /// next before anybody leaves, as what nobody has reached into is: a
    /// leader had only to put the next of them out to have it.
    #[test]
    fn a_turn_whose_holder_has_gone_is_settled_as_well() {
        let now = Instant::now();
        let mut connections: HashMap<ClientId, PerConnection> = HashMap::new();
        let mut group = GroupManager::new();
        for id in 1..=3 {
            let mut conn = PerConnection::from_spawn(crate::world::fuzzing::spawn(), now);
            conn.in_world = true;
            conn.pos = Vec3f::ZERO;
            connections.insert(id, conn);
            if id > 1 {
                group.record_invite(1, id);
                assert!(group.accept(id, 1).is_some());
            }
        }
        let mut turns_taken = Vec::new();
        for turn in [1, 2, 3, 1] {
            let (name, coins) = ("Gnoll".to_string(), Default::default());
            let mut bag = LootBag::new(Vec3f::ZERO, Vec::new(), coins, name, Some(1), now)
                .shared_with_the_group(&group);
            assert_eq!(whose_turn(&mut bag, &connections, &mut group), Some(turn));
            turns_taken.push(bag);
        }
        // The third's link drops, and the second is next. The first, whose
        // group it is, puts them out.
        let threes = turns_taken.remove(2);
        let id = threes.id;
        let mut bags = HashMap::from([(id, threes)]);
        connections.get_mut(&3).expect("three").linkdead_since = Some(now);
        settle_turns(&mut bags, &connections, &mut group, 2);
        group.leave(2);
        let bag = bags.get_mut(&id).expect("there");
        assert_eq!(whose_turn(bag, &connections, &mut group), Some(2));
    }

    #[test]
    fn corpse_lingers_unless_a_loot_emptied_it() {
        // Held gear, now empty -> looted clean -> the body despawns.
        assert!(corpse_emptied_by_loot(true, true));
        // Born empty (naked death), Take-All'd -> nothing was taken -> it LINGERS
        // as a res anchor. This is the edge the 2026-06-23 playtest didn't cover.
        assert!(!corpse_emptied_by_loot(false, true));
        // Partial loot -> still has items -> stays.
        assert!(!corpse_emptied_by_loot(true, false));
        // Empty and nothing taken -> lingers.
        assert!(!corpse_emptied_by_loot(false, false));
    }
}
