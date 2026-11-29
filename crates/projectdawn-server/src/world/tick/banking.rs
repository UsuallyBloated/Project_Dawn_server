//! The banker (steps 4i-bank and 4i-bank2): coin deposits, withdrawals and exchanges,
//! then whole stacks into and out of the character and account vaults, each with a banker
//! in reach.

use super::*;

pub(super) fn apply_coin_bank(world: &mut WorldState, q: &mut Intents, _now: Instant) {
    let WorldState {
        server,
        connections,
        ..
    } = world;
    let Intents {
        bank_deposit_intents,
        bank_withdraw_intents,
        bank_exchange_intents,
        ..
    } = q;
    // 4i-bank. PD_W0015 — Banker, slice 1 (coins). Deposit / withdraw move
    //          per-tier amounts between the carried wallet and the
    //          zero-weight bank balance; exchange converts tiers on the
    //          wallet. All validated against minting (non-negative,
    //          affordable), then fan CoinsUpdate (wallet) + BankSnapshot
    //          (bank) to the actor; failures fan a private BankRejected.
    for intent in bank_deposit_intents.drain(..) {
        let cid = intent.owner as ClientId;
        let Some(conn) = connections.get_mut(&cid) else {
            continue;
        };
        // Proximity gate (dead-intents audit, 2026-08-24): banking requires
        // the banker. This is the arm that voided the death penalty — a
        // modified client could BankStoreItem its whole inventory from a
        // dungeon one second before dying, leaving the corpse empty.
        match conn.npc_service("banker") {
            Err(None) => {
                tracing::info!(char_id = intent.owner, pos = ?conn.pos, "bank op rejected — no banker within range");
                handlers::send_bank_rejected(
                    &mut *server,
                    cid,
                    "There is no banker near you.".to_string(),
                );
                continue;
            }
            Err(Some(npc)) => {
                tracing::info!(char_id = intent.owner, npc = %npc.id, level = conn.npc_faction_level(npc).name(), "bank op rejected — faction");
                handlers::send_bank_rejected(
                    &mut *server,
                    cid,
                    format!("{} will not deal with you.", npc.name),
                );
                continue;
            }
            Ok(_) => {}
        }
        if intent.coins == protocol::world::CoinAmount::ZERO {
            handlers::send_bank_rejected(&mut *server, cid, "Nothing to deposit.".to_string());
            continue;
        }
        let coins = intent.coins.get();
        // Pay by VALUE, not tier by tier. Depositing 5 silver from a purse
        // of 10 gold leaves 9 gold 95 silver, and depositing 1 gold from a
        // purse of 100 silver works too. Refusing either reads as a bug
        // rather than as the independent-stacks rule it actually is, and the
        // Banker already offers a free tier exchange, so refusing protected
        // nothing.
        let mut wallet_after = conn.coins;
        if !wallet_after.pay_value_of(coins) {
            handlers::send_bank_rejected(
                &mut *server,
                cid,
                "You don't have that much coin to deposit.".to_string(),
            );
            continue;
        }
        conn.coins = wallet_after;
        conn.bank_coins = conn.bank_coins.add_each(coins);
        conn.coins_dirty = true;
        conn.bank_dirty = true;
        conn.ledger(ledger::coin_event(
            ItemAction::BankCoinIn,
            0,
            Some(format!("{} copper", coins.total_copper())),
        ));
        let (wallet, bank) = (conn.coins, conn.bank_coins);
        handlers::send_coins_update(&mut *server, cid, wallet);
        handlers::send_bank_snapshot(&mut *server, cid, bank);
        tracing::info!(
            char_id = intent.owner,
            deposited = coins.total_copper(),
            bank = bank.total_copper(),
            "bank deposit"
        );
    }
    for intent in bank_withdraw_intents.drain(..) {
        let cid = intent.owner as ClientId;
        let Some(conn) = connections.get_mut(&cid) else {
            continue;
        };
        // Same banker proximity gate as the deposit loop above.
        match conn.npc_service("banker") {
            Err(None) => {
                tracing::info!(char_id = intent.owner, pos = ?conn.pos, "bank op rejected — no banker within range");
                handlers::send_bank_rejected(
                    &mut *server,
                    cid,
                    "There is no banker near you.".to_string(),
                );
                continue;
            }
            Err(Some(npc)) => {
                tracing::info!(char_id = intent.owner, npc = %npc.id, level = conn.npc_faction_level(npc).name(), "bank op rejected — faction");
                handlers::send_bank_rejected(
                    &mut *server,
                    cid,
                    format!("{} will not deal with you.", npc.name),
                );
                continue;
            }
            Ok(_) => {}
        }
        if intent.coins == protocol::world::CoinAmount::ZERO {
            handlers::send_bank_rejected(&mut *server, cid, "Nothing to withdraw.".to_string());
            continue;
        }
        let coins = intent.coins.get();
        // Same rule on the way out, so the bank is symmetric: a balance is
        // worth what it is worth, whichever coins it happens to be in.
        let mut bank_after = conn.bank_coins;
        if !bank_after.pay_value_of(coins) {
            handlers::send_bank_rejected(
                &mut *server,
                cid,
                "Your bank doesn't hold that much coin.".to_string(),
            );
            continue;
        }
        conn.bank_coins = bank_after;
        conn.coins = conn.coins.add_each(coins);
        conn.coins_dirty = true;
        conn.bank_dirty = true;
        conn.ledger(ledger::coin_event(
            ItemAction::BankCoinOut,
            0,
            Some(format!("{} copper", coins.total_copper())),
        ));
        let (wallet, bank) = (conn.coins, conn.bank_coins);
        handlers::send_coins_update(&mut *server, cid, wallet);
        handlers::send_bank_snapshot(&mut *server, cid, bank);
        tracing::info!(
            char_id = intent.owner,
            withdrew = coins.total_copper(),
            bank = bank.total_copper(),
            "bank withdraw"
        );
    }
    for intent in bank_exchange_intents.drain(..) {
        let cid = intent.owner as ClientId;
        let Some(conn) = connections.get_mut(&cid) else {
            continue;
        };
        // Same banker proximity gate as the deposit loop above.
        match conn.npc_service("banker") {
            Err(None) => {
                tracing::info!(char_id = intent.owner, pos = ?conn.pos, "bank op rejected — no banker within range");
                handlers::send_bank_rejected(
                    &mut *server,
                    cid,
                    "There is no banker near you.".to_string(),
                );
                continue;
            }
            Err(Some(npc)) => {
                tracing::info!(char_id = intent.owner, npc = %npc.id, level = conn.npc_faction_level(npc).name(), "bank op rejected — faction");
                handlers::send_bank_rejected(
                    &mut *server,
                    cid,
                    format!("{} will not deal with you.", npc.name),
                );
                continue;
            }
            Ok(_) => {}
        }
        match conn
            .coins
            .exchange(intent.from_tier, intent.to_tier, intent.qty)
        {
            Ok(()) => {
                conn.coins_dirty = true;
                conn.ledger(ledger::coin_event(
                    ItemAction::BankExchange,
                    0,
                    Some(format!(
                        "{} of tier {} to tier {}",
                        intent.qty, intent.from_tier, intent.to_tier
                    )),
                ));
                let wallet = conn.coins;
                handlers::send_coins_update(&mut *server, cid, wallet);
                tracing::info!(
                    char_id = intent.owner,
                    from = intent.from_tier,
                    to = intent.to_tier,
                    qty = intent.qty,
                    "bank exchange"
                );
            }
            Err(reason) => {
                handlers::send_bank_rejected(&mut *server, cid, reason.to_string());
            }
        }
    }
}

/// The banker gate every bank step opens with: is a banker in reach who will
/// deal with this character? Answers a refusal itself and returns false.
///
/// Reach is the death penalty's guard (dead-intents audit, 2026-08-24): with
/// no gate a modified client banked its whole inventory from the bottom of a
/// dungeon one second before dying and left an empty corpse.
fn banker_serves(
    server: &mut RenetServer,
    conn: &PerConnection,
    cid: ClientId,
    owner: u64,
) -> bool {
    match conn.npc_service("banker") {
        Ok(_) => true,
        Err(None) => {
            tracing::info!(char_id = owner, pos = ?conn.pos, "bank op rejected — no banker within range");
            handlers::send_bank_rejected(server, cid, "There is no banker near you.".to_string());
            false
        }
        Err(Some(npc)) => {
            tracing::info!(char_id = owner, npc = %npc.id, level = conn.npc_faction_level(npc).name(), "bank op rejected — faction");
            handlers::send_bank_rejected(
                server,
                cid,
                format!("{} will not deal with you.", npc.name),
            );
            false
        }
    }
}

/// Send `cid` its hand as it is: the cursor, then every inner slot of a held
/// bag, filled or empty. A cursor delta that names another bag makes the
/// client start that bag's contents afresh, and one that names the same bag
/// keeps whatever it believed was inside, so the hand alone would leave a
/// stale client wrong either way (the rule `correct_client_slots` follows
/// for a bag in a base slot).
fn resend_hand(server: &mut RenetServer, cid: ClientId, conn: &PerConnection) {
    handlers::send_slot_delta(
        server,
        cid,
        "cursor".to_string(),
        0,
        conn.inventory.peek_at("cursor", 0),
    );
    let held_bag = format!("bag_{}", inventory::CURSOR_BAG_KEY);
    let inner_slots = conn
        .inventory
        .bags
        .get(&inventory::CURSOR_BAG_KEY)
        .map_or(0, Vec::len);
    for slot in 0..inner_slots as u32 {
        handlers::send_slot_delta(
            server,
            cid,
            held_bag.clone(),
            slot,
            conn.inventory.peek_at(&held_bag, slot),
        );
    }
}

/// Remember that `cid`'s vault changed (or that its client may be looking at
/// a stale one), so the step sends it once at its end.
fn note_vault(resend: &mut Vec<(ClientId, bool)>, cid: ClientId, shared: bool) {
    if !resend.contains(&(cid, shared)) {
        resend.push((cid, shared));
    }
}

pub(super) fn apply_item_bank(world: &mut WorldState, q: &mut Intents, _now: Instant) {
    let WorldState {
        server,
        connections,
        trade_manager,
        ..
    } = world;
    let Intents {
        bank_store_item_intents,
        bank_withdraw_item_intents,
        bank_move_item_intents,
        ..
    } = q;
    item_bank_step(
        server,
        connections,
        trade_manager,
        bank_store_item_intents,
        bank_withdraw_item_intents,
        bank_move_item_intents,
    );
}

/// One item-vault intent, for the bank soak and fuzz entry (world/fuzzing.rs),
/// which cannot name the tick's own intent types.
#[cfg(any(test, feature = "fuzzing"))]
#[derive(Debug, Clone)]
pub(in crate::world) enum BankOp {
    Store {
        shared: bool,
        src_location: String,
        src_slot: u32,
    },
    Withdraw {
        shared: bool,
        vault_slot: u32,
        inner_slot: Option<u32>,
    },
    Move {
        shared: bool,
        vault_slot: u32,
        inner_slot: Option<u32>,
        to_cursor: bool,
    },
}

/// Run the item-vault step once for `owner` with `ops` as the tick's queue: the
/// real step, applied by kind as a tick applies it (every store, then every
/// withdraw, then every click), with no trade open.
#[cfg(any(test, feature = "fuzzing"))]
pub(in crate::world) fn run_item_bank_ops(
    server: &mut RenetServer,
    connections: &mut HashMap<ClientId, PerConnection>,
    owner: u64,
    ops: Vec<BankOp>,
) {
    let trade_manager = crate::world::trade::TradeManager::new();
    let (mut store, mut withdraw, mut click) = (Vec::new(), Vec::new(), Vec::new());
    for op in ops {
        match op {
            BankOp::Store {
                shared,
                src_location,
                src_slot,
            } => store.push(BankStoreItemI {
                owner,
                src_location,
                src_slot,
                shared,
            }),
            BankOp::Withdraw {
                shared,
                vault_slot,
                inner_slot,
            } => withdraw.push(BankWithdrawItemI {
                owner,
                shared,
                vault_slot,
                inner_slot,
            }),
            BankOp::Move {
                shared,
                vault_slot,
                inner_slot,
                to_cursor,
            } => click.push(BankMoveItemI {
                owner,
                shared,
                vault_slot,
                inner_slot,
                to_cursor,
            }),
        }
    }
    item_bank_step(
        server,
        connections,
        &trade_manager,
        &mut store,
        &mut withdraw,
        &mut click,
    );
}

/// The item-vault step itself, on the pieces of the world it touches (so the
/// bank soak can run it without a whole world).
fn item_bank_step(
    server: &mut RenetServer,
    connections: &mut HashMap<ClientId, PerConnection>,
    trade_manager: &crate::world::trade::TradeManager,
    bank_store_item_intents: &mut Vec<BankStoreItemI>,
    bank_withdraw_item_intents: &mut Vec<BankWithdrawItemI>,
    bank_move_item_intents: &mut Vec<BankMoveItemI>,
) {
    // 4i-bank2. The item vaults (PD_W0016, and the cursor grammar of PD_W0032).
    //
    // Three intents, each with a banker in reach:
    // * BankStoreItem, the quick deposit (a right-click): the vault's placer
    //   takes the stack, sized first so the inventory gives up exactly what
    //   fits and the rest never leaves it.
    // * BankWithdrawItem, the quick withdraw: the inventory's placer takes the
    //   stack and what it has no room for goes straight back to its cell.
    // * BankMoveItem, a click on a vault cell: the hand and the cell by the
    //   move, merge and swap law (`ItemVault::cursor_move`), a bag with its
    //   contents.
    //
    // Every one of them moves a stack between two stores of ONE character in
    // memory, marks both dirty and queues the ledger rows; the next flush
    // writes both stores and the rows in a single transaction
    // (`db::save_stores_atomic`), so a crash loses a move whole and never
    // half. The client is sent the inventory slots that changed at once, and
    // each vault that changed once, at the end of the step: the snapshot is
    // the whole vault, so a burst of clicks costs one, not one each.
    let mut resend: Vec<(ClientId, bool)> = Vec::new();
    for intent in bank_store_item_intents.drain(..) {
        let cid = intent.owner as ClientId;
        // PD_W0028 escrow: an offered slot cannot be banked (this is
        // also the death-penalty-void slot, so the lock matters twice).
        if trade_locked(
            &mut *server,
            trade_manager,
            cid,
            &intent.src_location,
            intent.src_slot,
        ) {
            continue;
        }
        let Some(conn) = connections.get_mut(&cid) else {
            continue;
        };
        if !banker_serves(&mut *server, conn, cid, intent.owner) {
            continue;
        }
        let Some((path, avail)) = conn
            .inventory
            .peek_at(&intent.src_location, intent.src_slot)
        else {
            handlers::send_bank_rejected(
                &mut *server,
                cid,
                "Nothing to deposit there.".to_string(),
            );
            continue;
        };
        // A bag goes into the vault by hand (BankMoveItem), which takes its
        // contents along; the quick deposit moves a count, not a container.
        if items::bag_num_slots(&path).is_some() {
            handlers::send_bank_rejected(
                &mut *server,
                cid,
                "Pick the bag up and place it in the vault by hand.".to_string(),
            );
            continue;
        }
        let kind = inventory::VaultKind::from_shared(intent.shared);
        let vault = if intent.shared {
            &mut conn.account_bank_items
        } else {
            &mut conn.bank_items
        };
        // The shared vault is how items pass between an account's characters;
        // NO DROP stays with its own (the character's own vault is fine).
        if vault.refuses(&path) {
            tracing::info!(
                char_id = intent.owner,
                "BankStoreItem refused — NO DROP to the shared vault"
            );
            handlers::send_bank_rejected(&mut *server, cid, items::NO_DROP_REFUSAL.to_string());
            continue;
        }
        let take = vault.room_for(&path, avail);
        if take == 0 {
            handlers::send_bank_rejected(&mut *server, cid, "Your bank vault is full.".to_string());
            continue;
        }
        // Remove from inventory FIRST and let the actual removed count drive
        // the deposit, so the inventory side is the single source of truth
        // for how much moved (the vault is never credited without debiting
        // inventory). destroy_at can't fail here today — peek_at vetted the
        // slot and bags are rejected above — but bailing on Err keeps a
        // future change from turning this into a dup.
        let removed = match conn
            .inventory
            .destroy_at(&intent.src_location, intent.src_slot, take)
        {
            Ok((_, removed)) => removed,
            Err(_) => {
                handlers::send_bank_rejected(
                    &mut *server,
                    cid,
                    "Couldn't move that item.".to_string(),
                );
                continue;
            }
        };
        if removed == 0 {
            continue;
        }
        conn.inventory_dirty = true;
        // `room_for` asked the same placer on a copy a moment ago, so all of
        // it lands. If that ever stopped being true, what did not fit goes
        // back to the inventory it just left, and the mismatch is logged.
        let (_, unplaced) = vault.deposit(&path, removed);
        if intent.shared {
            conn.account_bank_items_dirty = true;
        } else {
            conn.bank_items_dirty = true;
        }
        if unplaced > 0 {
            let lost = conn
                .inventory
                .add_item_locating(&path, unplaced)
                .map_or(unplaced, |(_, left)| left);
            tracing::error!(char_id = intent.owner, %path, unplaced, lost, "bank deposit placed less than it sized; the rest went back to the inventory");
            handlers::send_inventory_snapshot(
                &mut *server,
                cid,
                conn.inventory.to_snapshot_entries(),
            );
        }
        let banked = removed - unplaced;
        if banked > 0 {
            conn.ledger(ledger::item_event(
                ItemAction::BankIn,
                &path,
                banked,
                0,
                Some(kind.ledger_detail().to_string()),
            ));
        }
        let post = conn
            .inventory
            .peek_at(&intent.src_location, intent.src_slot);
        handlers::send_slot_delta(
            &mut *server,
            cid,
            intent.src_location.clone(),
            intent.src_slot,
            post,
        );
        note_vault(&mut resend, cid, intent.shared);
        tracing::info!(char_id = intent.owner, %path, deposited = banked, shared = intent.shared, "bank store item");
    }
    for intent in bank_withdraw_item_intents.drain(..) {
        let cid = intent.owner as ClientId;
        let Some(conn) = connections.get_mut(&cid) else {
            continue;
        };
        if !banker_serves(&mut *server, conn, cid, intent.owner) {
            continue;
        }
        let cell = inventory::VaultCell::from_wire(intent.vault_slot, intent.inner_slot);
        let kind = inventory::VaultKind::from_shared(intent.shared);
        let vault = if intent.shared {
            &mut conn.account_bank_items
        } else {
            &mut conn.bank_items
        };
        let Some(entry) = vault.peek(cell).cloned() else {
            handlers::send_bank_rejected(
                &mut *server,
                cid,
                "Nothing to withdraw there.".to_string(),
            );
            // The client asked for a cell the server finds empty: its view is
            // stale, so it gets the vault as it is.
            note_vault(&mut resend, cid, intent.shared);
            continue;
        };
        let path = entry.item_path;
        let count = entry.count;
        // A bag leaves the vault by hand, with its contents (BankMoveItem);
        // `take` refuses one too.
        if vault.take(cell).is_none() {
            handlers::send_bank_rejected(
                &mut *server,
                cid,
                "Pick the bag up to take it out of the vault.".to_string(),
            );
            continue;
        }
        let (touched, leftover) = conn
            .inventory
            .add_item_locating(&path, count)
            .unwrap_or((Vec::new(), count));
        if leftover > 0 {
            // Inventory had no room for all of it. Put the overflow straight
            // back into the cell it came from (take just emptied it), not via
            // deposit() — restore() guarantees it lands in the same cell and
            // never trips the max_stack cap, so nothing is lost even for an
            // oddly-sized stored stack.
            vault.restore(cell, &path, leftover);
            let reason = if leftover == count {
                "No room in your inventory."
            } else {
                "Only part of that fit in your inventory."
            };
            handlers::send_bank_rejected(&mut *server, cid, reason.to_string());
        }
        if count > leftover {
            if intent.shared {
                conn.account_bank_items_dirty = true;
            } else {
                conn.bank_items_dirty = true;
            }
            conn.inventory_dirty = true;
            conn.ledger(ledger::item_event(
                ItemAction::BankOut,
                &path,
                count - leftover,
                0,
                Some(kind.ledger_detail().to_string()),
            ));
        }
        for (loc, slot) in &touched {
            handlers::send_slot_delta(
                &mut *server,
                cid,
                loc.clone(),
                *slot,
                conn.inventory.peek_at(loc, *slot),
            );
        }
        note_vault(&mut resend, cid, intent.shared);
        tracing::info!(char_id = intent.owner, %path, withdrew = count - leftover, shared = intent.shared, "bank withdraw item");
    }
    for intent in bank_move_item_intents.drain(..) {
        let cid = intent.owner as ClientId;
        let Some(conn) = connections.get_mut(&cid) else {
            continue;
        };
        if !banker_serves(&mut *server, conn, cid, intent.owner) {
            continue;
        }
        let cell = inventory::VaultCell::from_wire(intent.vault_slot, intent.inner_slot);
        let kind = inventory::VaultKind::from_shared(intent.shared);
        let vault = if intent.shared {
            &mut conn.account_bank_items
        } else {
            &mut conn.bank_items
        };
        let moved = match vault.cursor_move(&mut conn.inventory, cell, intent.to_cursor) {
            Ok(moved) => moved,
            Err(e) => {
                use inventory::MoveError;
                tracing::info!(
                    char_id = intent.owner,
                    shared = intent.shared,
                    vault_slot = intent.vault_slot,
                    inner_slot = ?intent.inner_slot,
                    to_cursor = intent.to_cursor,
                    error = %e,
                    "BankMoveItem refused"
                );
                // The two rules about what may enter a vault are said. Every
                // other refusal is a click on a cell or a hand that is not as
                // the client believed (the second click of a double click
                // arrives after the first has emptied the cell), so it gets no
                // line, as a refused MoveItem gets none.
                match e {
                    MoveError::BagInsideBag => handlers::send_bank_rejected(
                        &mut *server,
                        cid,
                        "A bag cannot go inside a bag.".to_string(),
                    ),
                    MoveError::NoDrop => handlers::send_bank_rejected(
                        &mut *server,
                        cid,
                        items::NO_DROP_REFUSAL.to_string(),
                    ),
                    _ => {}
                }
                // Nothing moved. Either way the client gets the hand and the
                // vault as they are, so a wrong view corrects itself (the rule
                // a refused MoveItem follows).
                resend_hand(&mut *server, cid, conn);
                note_vault(&mut resend, cid, intent.shared);
                continue;
            }
        };
        if moved.moved() {
            conn.inventory_dirty = true;
            if intent.shared {
                conn.account_bank_items_dirty = true;
            } else {
                conn.bank_items_dirty = true;
            }
            let detail = kind.ledger_detail();
            for (action, stacks) in [
                (ItemAction::BankIn, &moved.banked),
                (ItemAction::BankOut, &moved.taken),
            ] {
                for (path, count) in stacks {
                    conn.ledger(ledger::item_event(
                        action,
                        path,
                        *count,
                        0,
                        Some(detail.to_string()),
                    ));
                }
            }
        }
        for (loc, slot) in &moved.touched {
            handlers::send_slot_delta(
                &mut *server,
                cid,
                loc.clone(),
                *slot,
                conn.inventory.peek_at(loc, *slot),
            );
        }
        note_vault(&mut resend, cid, intent.shared);
        tracing::info!(
            char_id = intent.owner,
            shared = intent.shared,
            vault_slot = intent.vault_slot,
            inner_slot = ?intent.inner_slot,
            to_cursor = intent.to_cursor,
            banked = moved.banked.len(),
            taken = moved.taken.len(),
            "bank move item"
        );
    }
    for (cid, shared) in resend {
        let Some(conn) = connections.get(&cid) else {
            continue;
        };
        let vault = if shared {
            &conn.account_bank_items
        } else {
            &conn.bank_items
        };
        handlers::send_bank_item_snapshot(&mut *server, cid, shared, vault.to_snapshot());
    }
}
