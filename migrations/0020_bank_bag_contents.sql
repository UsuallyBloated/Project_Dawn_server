-- The vault in the cursor grammar (PD_W0032; user, 2026-11-09: full bags in
-- the bank, a banked bag's slots being the vault's extra room, EQ's model).
--
-- A bag rests in a vault slot WITH its contents, so a vault row needs to say
-- which of the two it is. Both vault tables gain `bag_slot`:
--   -1      one of the vault's own slots; `slot` is the vault slot (every row
--           that exists today)
--   k >= 0  an inner slot of the bag resting in vault slot k; `slot` is the
--           inner slot of that bag
-- the vault's analogue of `character_items.location` ('base' vs 'bag_<i>').
-- Keeping a bag's contents in the SAME table as the bag means the one
-- transaction that writes a vault (db::save_stores_atomic) writes both, and
-- the ledger's conservation query (db::ledger_mismatches) counts them with no
-- change.
--
-- `bag_slot` has to be part of the primary key (two bags' inner slot 0 would
-- collide), and SQLite cannot alter a primary key, so each table is rebuilt:
-- renamed aside, recreated, its rows copied across with bag_slot = -1, and the
-- old one dropped. sqlx runs the whole file in one transaction, and SQLite's
-- DDL is transactional, so a failure leaves the tables as they were.
--
-- Forward-only: a server binary older than this file refuses to boot on a
-- database it has been applied to (sqlx: an applied migration missing from
-- the source), which is the safe failure here. An old binary would not know
-- a bag's rows belong to it and would drop them on its first save.

ALTER TABLE bank_items RENAME TO bank_items_pre_0020;
CREATE TABLE bank_items (
    char_id   INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
    bag_slot  INTEGER NOT NULL DEFAULT -1,
    slot      INTEGER NOT NULL,
    item_path TEXT    NOT NULL,
    count     INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (char_id, bag_slot, slot)
);
INSERT INTO bank_items (char_id, bag_slot, slot, item_path, count)
    SELECT char_id, -1, slot, item_path, count FROM bank_items_pre_0020;
DROP TABLE bank_items_pre_0020;
CREATE INDEX IF NOT EXISTS idx_bank_items_char ON bank_items(char_id);

ALTER TABLE account_bank_items RENAME TO account_bank_items_pre_0020;
CREATE TABLE account_bank_items (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    bag_slot   INTEGER NOT NULL DEFAULT -1,
    slot       INTEGER NOT NULL,
    item_path  TEXT    NOT NULL,
    count      INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (account_id, bag_slot, slot)
);
INSERT INTO account_bank_items (account_id, bag_slot, slot, item_path, count)
    SELECT account_id, -1, slot, item_path, count FROM account_bank_items_pre_0020;
DROP TABLE account_bank_items_pre_0020;
CREATE INDEX IF NOT EXISTS idx_account_bank_items_acct ON account_bank_items(account_id);
