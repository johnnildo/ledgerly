//! Transactions typed by hand, and split transactions.
//!
//! A split keeps the bank's row as the parent, filed under the structural Split category (left
//! out of balances and totals), and adds one part per category in the same account, each
//! pointing at the parent through `split_of`. Imports keep matching the parent by its bank id and
//! never take over a part. Splits from older imports (the Sheet) have parts that are not linked;
//! they stay as they are.

use crate::db::{Db, SPLIT, is_built_in};
use crate::money::format_cents;
use anyhow::{Context, Result, bail, ensure};
use chrono::NaiveDate;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;

/// The source of split parts.
pub const PART_SOURCE: &str = "split";

/// One part of a split: a category and the amount filed under it (same sign as the parent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub category: String,
    pub memo: String,
    pub amount_cents: i64,
}

fn valid_date(date: &str) -> Result<()> {
    ensure!(NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok(), "\"{date}\" is not a date like 2026-11-18");
    Ok(())
}

/// Deletes the parts of `tx_id`, if it is split. A part's files and links move to the whole.
pub(crate) fn drop_parts(conn: &Connection, tx_id: &str) -> Result<usize> {
    conn.execute(
        "INSERT OR IGNORE INTO attachments (tx_id, file_id, added)
           SELECT ?1, file_id, added FROM attachments WHERE tx_id IN (SELECT id FROM transactions WHERE split_of = ?1) ORDER BY id",
        params![tx_id],
    )?;
    conn.execute("DELETE FROM attachments WHERE tx_id IN (SELECT id FROM transactions WHERE split_of = ?1)", params![tx_id])?;
    conn.execute("DELETE FROM tx_labels WHERE tx_id IN (SELECT id FROM transactions WHERE split_of = ?1)", params![tx_id])?;
    crate::links::links_to_whole(conn, tx_id)?;
    Ok(conn.execute("DELETE FROM transactions WHERE split_of = ?1", params![tx_id])?)
}

/// The parent of `tx_id` when it is a part of a split.
pub(crate) fn parent_of(conn: &Connection, tx_id: &str) -> Result<Option<String>> {
    Ok(conn.query_row("SELECT split_of FROM transactions WHERE id = ?1", params![tx_id], |r| r.get(0)).optional()?.flatten())
}

/// The payee of the rows `Db::adjust_balance` adds.
pub const ADJUSTMENT: &str = "Balance adjustment";

/// A row `Db::adjust_balance` added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adjustment {
    pub id: String,
    pub amount_cents: i64,
    /// The category it was filed under, copied from the account's last adjustment.
    pub category: Option<String>,
}

impl Db {
    /// Adds a transaction typed by hand, without a category. An import takes it over later when
    /// the bank or Splitwise shows the same amount in the account within a week. Returns its id.
    pub fn add_transaction(&mut self, account: &str, date: &str, payee: &str, memo: &str, amount_cents: i64) -> Result<String> {
        valid_date(date)?;
        ensure!(amount_cents != 0, "a transaction needs an amount");
        let account_id = self.find_account(account)?;
        let archived: bool = self.conn.query_row("SELECT archived FROM accounts WHERE id = ?1", params![account_id], |r| r.get(0))?;
        ensure!(!archived, "\"{}\" is archived", account.trim());
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
        let id = format!("{}:{nanos:x}", crate::transfers::MANUAL);
        self.conn.execute(
            "INSERT INTO transactions (id, source, account_id, date, payee, category_id, memo, amount_cents, external_id)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, '')",
            params![id, crate::transfers::MANUAL, account_id, date, payee.trim(), memo.trim(), amount_cents],
        )?;
        Ok(id)
    }

    /// Brings `account` to `target_cents` with a "Balance adjustment" row on `date` for the
    /// difference, as an investment's statement shows growth the register does not. It is filed
    /// like the account's last adjustment, or left without a category. None when the balance is
    /// already right.
    pub fn adjust_balance(&mut self, account: &str, date: &str, target_cents: i64) -> Result<Option<Adjustment>> {
        let account_id = self.find_account(account)?;
        // As `Db::accounts` counts it: a split's parts, not the split itself.
        let current: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(CASE WHEN c.name = ?2 THEN 0 ELSE t.amount_cents END), 0)
             FROM transactions t LEFT JOIN categories c ON c.id = t.category_id WHERE t.account_id = ?1",
            params![account_id, SPLIT],
            |r| r.get(0),
        )?;
        let difference = target_cents - current;
        if difference == 0 {
            return Ok(None);
        }
        let id = self.add_transaction(account, date, ADJUSTMENT, "", difference)?;
        let category: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT c.id, c.name FROM transactions t JOIN categories c ON c.id = t.category_id
                 WHERE t.account_id = ?1 AND t.id <> ?2 AND t.payee LIKE '%balance adjust%' AND t.split_of IS NULL
                 ORDER BY t.date DESC, t.rowid DESC LIMIT 1",
                params![account_id, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((category_id, _)) = &category {
            self.conn.execute("UPDATE transactions SET category_id = ?2 WHERE id = ?1", params![id, category_id])?;
        }
        Ok(Some(Adjustment { id, amount_cents: difference, category: category.map(|(_, name)| name) }))
    }

    /// Every part of a split: its id -> the parent's id.
    pub fn split_links(&self) -> Result<HashMap<String, String>> {
        let mut stmt = self.conn.prepare("SELECT id, split_of FROM transactions WHERE split_of IS NOT NULL")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    /// The parts of `tx_id` in the order they were entered; empty when it is not split.
    pub fn split_parts(&self, tx_id: &str) -> Result<Vec<Part>> {
        let mut stmt = self.conn.prepare(
            "SELECT COALESCE(c.name, ''), t.memo, t.amount_cents FROM transactions t
             LEFT JOIN categories c ON c.id = t.category_id
             WHERE t.split_of = ?1 ORDER BY t.rowid",
        )?;
        let rows = stmt.query_map(params![tx_id], |r| Ok(Part { category: r.get(0)?, memo: r.get(1)?, amount_cents: r.get(2)? }))?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    /// Splits `tx_id` into `parts`, replacing any parts it had. The parts must add up to the
    /// transaction's amount, and each needs an active category of its own.
    pub fn split_transaction(&mut self, tx_id: &str, parts: &[Part]) -> Result<()> {
        type Row = (i64, String, String, i64, String, Option<String>, Option<String>);
        let (account_id, date, payee, amount, category, transfer, split_of): Row = self
            .conn
            .query_row(
                "SELECT t.account_id, t.date, t.payee, t.amount_cents, COALESCE(c.name, ''), t.transfer_id, t.split_of
                 FROM transactions t LEFT JOIN categories c ON c.id = t.category_id WHERE t.id = ?1",
                params![tx_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .optional()?
            .with_context(|| format!("transaction {tx_id} not found"))?;
        ensure!(split_of.is_none(), "this is a part of a split; change the split of the whole transaction");
        ensure!(transfer.is_none(), "a linked transfer cannot be split; give it another category first");
        ensure!(parts.len() >= 2, "a split needs at least two parts");
        let had: i64 = self.conn.query_row("SELECT COUNT(*) FROM transactions WHERE split_of = ?1", params![tx_id], |r| r.get(0))?;
        if category.eq_ignore_ascii_case(SPLIT) && had == 0 {
            bail!("this split came from an older import and its parts are separate rows already");
        }
        let total: i64 = parts.iter().map(|p| p.amount_cents).sum();
        ensure!(total == amount, "the parts add up to ${}, not ${}", format_cents(total), format_cents(amount));
        let mut ids = Vec::with_capacity(parts.len());
        for p in parts {
            ensure!(p.amount_cents != 0, "every part needs an amount");
            let name = p.category.trim();
            ensure!(!name.is_empty(), "every part needs a category");
            ensure!(!is_built_in(name) && !name.eq_ignore_ascii_case(SPLIT), "a part cannot be filed under {name}");
            let (id, archived): (i64, bool) = self
                .conn
                .query_row("SELECT id, archived FROM categories WHERE name = ?1", params![name], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?
                .with_context(|| format!("category \"{name}\" not found"))?;
            ensure!(!archived, "\"{name}\" is archived");
            ids.push(id);
        }
        self.conn.execute(
            "INSERT OR IGNORE INTO categories (name, archived, sort_order) VALUES (?1, 1, (SELECT COALESCE(MAX(sort_order), -1) + 1 FROM categories))",
            params![SPLIT],
        )?;
        let split: i64 = self.conn.query_row("SELECT id FROM categories WHERE name = ?1", params![SPLIT], |r| r.get(0))?;
        let t = self.conn.transaction()?;
        drop_parts(&t, tx_id)?;
        for (n, (p, category_id)) in parts.iter().zip(ids).enumerate() {
            t.execute(
                "INSERT INTO transactions (id, source, account_id, date, payee, category_id, memo, amount_cents, external_id, split_of)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, '', ?9)",
                params![format!("{PART_SOURCE}:{tx_id}:{}", n + 1), PART_SOURCE, account_id, date, payee, category_id, p.memo.trim(), p.amount_cents, tx_id],
            )?;
        }
        t.execute("UPDATE transactions SET category_id = ?2 WHERE id = ?1", params![tx_id, split])?;
        t.commit()?;
        Ok(())
    }

    /// Takes a split apart: the parts go and the transaction is uncategorised again.
    pub fn unsplit_transaction(&mut self, tx_id: &str) -> Result<()> {
        let t = self.conn.transaction()?;
        let n = drop_parts(&t, tx_id)?;
        ensure!(n > 0, "this transaction is not split");
        t.execute("UPDATE transactions SET category_id = NULL WHERE id = ?1", params![tx_id])?;
        t.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewTx;

    fn row(id: &str, account: &str, date: &str, category: &str, cents: i64, external_id: &str) -> NewTx {
        NewTx {
            id: id.into(),
            source: "t".into(),
            account: account.into(),
            date: date.into(),
            payee: format!("P{id}"),
            category: category.into(),
            memo: String::new(),
            amount_cents: cents,
            external_id: external_id.into(),
        }
    }

    fn db() -> Db {
        let mut db = Db::open_in_memory().unwrap();
        db.replace_source(
            "t",
            &[
                row("card", "Visa", "2026-11-20", "Shopping", -3_126, "F1"),
                row("pay", "Chequing", "2026-11-21", "", -500, ""),
                row("seed", "Visa", "2026-01-01", "Kids:Activities", -1, ""),
            ],
        )
        .unwrap();
        db
    }

    fn part(category: &str, cents: i64) -> Part {
        Part { category: category.into(), memo: String::new(), amount_cents: cents }
    }

    fn balance(db: &Db, account: &str) -> i64 {
        db.accounts().unwrap().into_iter().find(|a| a.name == account).unwrap().balance_cents
    }

    fn get(db: &Db, id: &str) -> Option<crate::db::Tx> {
        db.all_transactions().unwrap().into_iter().find(|t| t.id == id)
    }

    fn bank(id: &str, date: &str, cents: i64) -> NewTx {
        NewTx {
            id: id.into(),
            source: "ofx".into(),
            account: "Visa".into(),
            date: date.into(),
            payee: id.to_uppercase(),
            category: String::new(),
            memo: String::new(),
            amount_cents: cents,
            external_id: format!("F-{id}"),
        }
    }

    #[test]
    fn splits_into_parts_that_carry_the_categories() {
        let mut db = db();
        let before = balance(&db, "Visa");
        db.split_transaction("card", &[part("Shopping", -1_027), part("Kids:Activities", -2_099)]).unwrap();
        assert_eq!(get(&db, "card").unwrap().category, "Split");
        let parts = db.split_parts("card").unwrap();
        assert_eq!(parts, [part("Shopping", -1_027), part("Kids:Activities", -2_099)]);
        assert_eq!(balance(&db, "Visa"), before, "the parent is left out, the parts count");
        assert_eq!(db.split_links().unwrap().len(), 2);
        // Changing it replaces the parts.
        db.split_transaction("card", &[part("Shopping", -26), part("Kids:Activities", -3_000), part("Shopping", -100)]).unwrap();
        assert_eq!(db.split_parts("card").unwrap().len(), 3);
        assert_eq!(balance(&db, "Visa"), before);
        db.unsplit_transaction("card").unwrap();
        assert_eq!(get(&db, "card").unwrap().category, "");
        assert!(db.split_links().unwrap().is_empty());
        assert_eq!(balance(&db, "Visa"), before);
    }

    #[test]
    fn refuses_parts_that_do_not_add_up_or_lack_a_category() {
        let mut db = db();
        assert!(db.split_transaction("card", &[part("Shopping", -1_000), part("Kids:Activities", -2_000)]).is_err());
        assert!(db.split_transaction("card", &[part("Shopping", -3_126)]).is_err(), "one part is no split");
        assert!(db.split_transaction("card", &[part("Shopping", -1_026), part("", -2_100)]).is_err());
        assert!(db.split_transaction("card", &[part("Shopping", -1_026), part("Transfer", -2_100)]).is_err());
        assert!(db.split_transaction("card", &[part("Shopping", -3_126), part("Kids:Activities", 0)]).is_err());
        db.split_transaction("card", &[part("Shopping", -1_026), part("Kids:Activities", -2_100)]).unwrap();
        assert!(db.split_transaction("split:card:1", &[part("Shopping", -1_000), part("Shopping", -26)]).is_err(), "a part is not split again");
    }

    #[test]
    fn edits_deletes_and_categories_keep_parts_consistent() {
        let mut db = db();
        db.split_transaction("card", &[part("Shopping", -1_026), part("Kids:Activities", -2_100)]).unwrap();
        assert!(db.update_transaction("card", "2026-11-22", "Store", "", -3_126).is_ok(), "same amount: fine");
        let p = get(&db, "split:card:1").unwrap();
        assert_eq!((p.date.as_str(), p.payee.as_str()), ("2026-11-22", "Store"), "parts follow the date and text");
        assert!(db.update_transaction("card", "2026-11-22", "Store", "", -4_000).is_err(), "a new amount needs a new split");
        assert!(db.update_transaction("split:card:1", "2026-11-22", "Store", "note", -1_026).is_ok(), "a part's memo can change");
        assert!(db.update_transaction("split:card:1", "2026-11-22", "Store", "", -1_000).is_err());
        assert!(db.update_transaction("split:card:1", "2026-11-23", "Store", "", -1_026).is_err());
        assert!(db.delete_transaction("split:card:1").is_err(), "a part goes with its split");
        // Another category on the parent takes the split apart.
        let shopping = db.categories().unwrap().into_iter().find(|c| c.name == "Shopping").unwrap().id;
        db.set_transaction_category("card", shopping).unwrap();
        assert!(db.split_parts("card").unwrap().is_empty());
        db.split_transaction("card", &[part("Shopping", -1_026), part("Kids:Activities", -2_100)]).unwrap();
        db.clear_transaction_category("card").unwrap();
        assert!(db.split_parts("card").unwrap().is_empty());
        db.split_transaction("card", &[part("Shopping", -1_026), part("Kids:Activities", -2_100)]).unwrap();
        db.delete_transaction("card").unwrap();
        assert!(get(&db, "split:card:2").is_none(), "deleting the parent deletes the parts");
    }

    #[test]
    fn a_parts_files_move_to_the_whole_when_the_split_goes() {
        let mut db = db();
        let dir = std::env::temp_dir().join(format!("ledgerly-split-att-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("receipt.txt");
        std::fs::write(&file, "x").unwrap();
        db.split_transaction("card", &[part("Shopping", -1_026), part("Kids:Activities", -2_100)]).unwrap();
        let a = db.add_attachment(&dir.join("store"), "split:card:2", &file).unwrap();
        let shopping = db.categories().unwrap().into_iter().find(|c| c.name == "Shopping").unwrap().id;
        db.set_transaction_category("card", shopping).unwrap();
        assert_eq!(db.attachment(a.id).unwrap().unwrap().tx_ids, ["card"]);
        db.split_transaction("card", &[part("Shopping", -1_026), part("Kids:Activities", -2_100)]).unwrap();
        db.link_attachment(a.id, "split:card:1").unwrap();
        assert_eq!(db.delete_transaction("card").unwrap(), 1, "the whole's own file; the part's joined it");
        assert!(db.attachment(a.id).unwrap().unwrap().tx_ids.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn typed_rows_are_taken_over_by_imports_but_parts_never() {
        let mut db = db();
        let id = db.add_transaction("Visa", "2026-11-24", "Pool", "", -2_099).unwrap();
        assert!(get(&db, &id).is_some_and(|t| t.category.is_empty() && t.source == "manual"));
        assert!(db.add_transaction("Visa", "24/11", "x", "", -1).is_err());
        assert!(db.add_transaction("Visa", "2026-11-24", "x", "", 0).is_err());
        assert!(db.add_transaction("Nowhere", "2026-11-24", "x", "", -1).is_err());
        // A part with the same amount as a new bank row stays a part.
        db.split_transaction("card", &[part("Shopping", -1_027), part("Kids:Activities", -2_099)]).unwrap();
        db.delete_transaction(&id).unwrap();
        db.import_new(&[bank("b", "2026-11-23", -2_099)]).unwrap();
        assert!(get(&db, "b").is_some(), "added as its own row");
        assert_eq!(db.split_parts("card").unwrap().len(), 2);
        // A typed and split row is taken over by its bank row; the parts follow its date.
        let typed = db.add_transaction("Visa", "2026-11-25", "Mixed", "", -5_000).unwrap();
        db.split_transaction(&typed, &[part("Shopping", -1_000), part("Kids:Activities", -4_000)]).unwrap();
        db.import_new(&[bank("c", "2026-11-26", -5_000)]).unwrap();
        assert!(get(&db, "c").is_none(), "adopted");
        assert_eq!(get(&db, &format!("split:{typed}:1")).unwrap().date, "2026-11-26");
    }

    #[test]
    fn a_balance_adjustment_adds_the_difference_filed_like_the_last_one() {
        let mut db = db();
        let balance = |db: &Db| db.accounts().unwrap().into_iter().find(|a| a.name == "Visa").unwrap().balance_cents;
        let before = balance(&db);
        let first = db.adjust_balance("Visa", "2026-12-01", before + 12_345).unwrap().unwrap();
        assert_eq!((first.amount_cents, first.category.as_deref()), (12_345, None), "no earlier adjustment to copy");
        assert_eq!(balance(&db), before + 12_345);
        assert!(db.adjust_balance("Visa", "2026-12-02", before + 12_345).unwrap().is_none(), "already right");
        let shopping = db.categories().unwrap().into_iter().find(|c| c.name == "Shopping").unwrap().id;
        db.set_transaction_category(&first.id, shopping).unwrap();
        let second = db.adjust_balance("Visa", "2026-12-14", before - 100).unwrap().unwrap();
        assert_eq!((second.amount_cents, second.category.as_deref()), (-12_445, Some("Shopping")));
        assert!(get(&db, &second.id).is_some_and(|t| t.payee == ADJUSTMENT && t.category == "Shopping" && t.date == "2026-12-14"));
        assert_eq!(balance(&db), before - 100);
        assert!(db.adjust_balance("Nowhere", "2026-12-14", 0).is_err());
    }

    #[test]
    fn hand_edits_are_marked_until_a_bank_row_takes_over() {
        let mut db = db();
        let edited = |db: &Db, id: &str| get(db, id).unwrap().edited;
        db.import_new(&[bank("b", "2026-11-23", -2_099)]).unwrap();
        let t = get(&db, "b").unwrap();
        db.update_transaction("b", &t.date, &t.payee, &t.memo, t.amount_cents).unwrap();
        assert!(!edited(&db, "b"), "saving without a change");
        let shopping = db.categories().unwrap().into_iter().find(|c| c.name == "Shopping").unwrap().id;
        db.set_transaction_category("b", shopping).unwrap();
        assert!(!edited(&db, "b"), "a category is not an edit");
        db.update_transaction("b", &t.date, "Pool", &t.memo, t.amount_cents).unwrap();
        assert!(edited(&db, "b"));
        let typed = db.add_transaction("Visa", "2026-11-25", "Mixed", "", -5_000).unwrap();
        db.update_transaction(&typed, "2026-11-25", "Mixed up", "", -5_000).unwrap();
        db.import_new(&[bank("c", "2026-11-26", -5_000)]).unwrap();
        assert!(!edited(&db, &typed), "taken over by the bank row: what it says now came in");
    }

    #[test]
    fn transfers_and_splits_do_not_mix() {
        let mut db = db();
        db.split_transaction("card", &[part("Shopping", -1_026), part("Kids:Activities", -2_100)]).unwrap();
        db.link_transfer("card", "Chequing").unwrap();
        assert!(db.split_parts("card").unwrap().is_empty(), "filing it as a transfer takes the split apart");
        assert!(db.split_transaction("card", &[part("Shopping", -1_026), part("Kids:Activities", -2_100)]).is_err());
    }
}
