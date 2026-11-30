//! Transfers between the user's own accounts: a row in each account, linked to each other
//! through `transactions.transfer_id`. Filing a row as a transfer to an account finds its other
//! side there (the exact opposite amount within `WINDOW_DAYS`, not linked yet) or creates it.
//! Imports adopt rows typed by hand: a bank or Splitwise row with the same amount within the
//! window takes over a row without an import id instead of being added next to it.

use crate::db::{Db, TRANSFER};
use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};

/// How far apart, in days, the two sides of a transfer (or a typed row and its import) can be.
pub const WINDOW_DAYS: i64 = 7;
/// The source of rows typed or created in Ledgerly.
pub const MANUAL: &str = "manual";
/// Id prefix of the other sides Ledgerly creates; they go again when the link is undone.
const CREATED: &str = "transfer:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Linked {
    /// Linked to a row that was already there: its id and date.
    Matched { other: String, date: String },
    /// No row matched, so the other side was created.
    Created { other: String },
}

/// What pairing the existing transfers did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Paired {
    pub linked: usize,
    /// Rows with more than one possible other side, left alone.
    pub ambiguous: usize,
    /// Rows with no other side within the window.
    pub unmatched: usize,
}

/// A row that could be the other side of a transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub id: String,
    pub date: String,
    pub payee: String,
    pub category: String,
    pub amount_cents: i64,
    /// The one Ledgerly would pick on its own.
    pub suggested: bool,
}

/// A row an import would take over: its id, date and payee.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adoptable {
    pub id: String,
    pub date: String,
    pub payee: String,
}

/// The closest row in `account_id` without an import id, with this exact amount, within the
/// window, not in `taken`.
pub(crate) fn find_adoptable(conn: &Connection, account_id: i64, date: &str, amount_cents: i64, taken: &HashSet<String>) -> Result<Option<Adoptable>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, date, payee FROM transactions
         WHERE account_id = ?1 AND external_id = '' AND amount_cents = ?2 AND split_of IS NULL
           AND ABS(julianday(date) - julianday(?3)) <= ?4
         ORDER BY ABS(julianday(date) - julianday(?3)), date, id",
    )?;
    let rows = stmt.query_map(params![account_id, amount_cents, date, WINDOW_DAYS], |r| {
        Ok(Adoptable { id: r.get(0)?, date: r.get(1)?, payee: r.get(2)? })
    })?;
    for row in rows {
        let row = row?;
        if !taken.contains(&row.id) {
            return Ok(Some(row));
        }
    }
    Ok(None)
}

fn transfer_category(conn: &Connection) -> Result<i64> {
    conn.query_row("SELECT id FROM categories WHERE name = ?1", params![TRANSFER], |r| r.get(0)).context("the Transfer category is missing")
}

impl Db {
    /// Every linked row: its id -> (the other side's id, the other side's account).
    pub fn transfer_links(&self) -> Result<HashMap<String, (String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.id, o.id, a.name FROM transactions t
             JOIN transactions o ON o.id = t.transfer_id
             JOIN accounts a ON a.id = o.account_id",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?))))?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    /// What imports into `account` would take over, for rows given as (date, amount) in import
    /// order; each row is taken at most once, as `import_new` does.
    pub fn adoptions(&self, account: &str, items: &[(String, i64)]) -> Result<Vec<Option<Adoptable>>> {
        let Ok(account_id) = self.find_account(account) else { return Ok(vec![None; items.len()]) };
        let mut taken = HashSet::new();
        let mut out = Vec::with_capacity(items.len());
        for (date, amount) in items {
            let found = find_adoptable(&self.conn, account_id, date, *amount, &taken)?;
            if let Some(a) = &found {
                taken.insert(a.id.clone());
            }
            out.push(found);
        }
        Ok(out)
    }

    /// The row and account a transfer starts from: (account id, account name, date, amount,
    /// current partner).
    fn transfer_row(&self, tx_id: &str) -> Result<(i64, String, String, i64, Option<String>)> {
        ensure!(crate::splits::parent_of(&self.conn, tx_id)?.is_none(), "a part of a split cannot be a transfer");
        self.conn
            .query_row(
                "SELECT t.account_id, a.name, t.date, t.amount_cents, t.transfer_id FROM transactions t
                 JOIN accounts a ON a.id = t.account_id WHERE t.id = ?1",
                params![tx_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?
            .with_context(|| format!("transaction {tx_id} not found"))
    }

    /// The other side Ledgerly would pick in `account`: the exact opposite amount within the
    /// window, not linked to another row, uncategorised or Transfer, closest date first.
    fn suggested_side(&self, tx_id: &str, target: i64) -> Result<Option<(String, String)>> {
        let (_, _, date, amount, _) = self.transfer_row(tx_id)?;
        let transfer = transfer_category(&self.conn)?;
        // Rows filed under another category are someone's decision; only these are suggested.
        Ok(self
            .conn
            .query_row(
                "SELECT id, date FROM transactions
                 WHERE account_id = ?1 AND amount_cents = ?2 AND (transfer_id IS NULL OR transfer_id = ?3) AND id <> ?3
                   AND (category_id IS NULL OR category_id = ?4) AND split_of IS NULL
                   AND ABS(julianday(date) - julianday(?5)) <= ?6
                 ORDER BY transfer_id IS NULL, ABS(julianday(date) - julianday(?5)), date, id LIMIT 1",
                params![target, -amount, tx_id, transfer, date, WINDOW_DAYS],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Rows in `account` that could be the other side of `tx_id`, best first: the exact opposite
    /// amount within 30 days, then near misses going the other way within the window (within $1,
    /// or 2% of a larger amount: sides that differ by a few cents or a fee). Rows linked elsewhere are left out; the row's
    /// current partner is in. The one Ledgerly would pick is marked `suggested`.
    pub fn transfer_candidates(&self, tx_id: &str, account: &str) -> Result<Vec<Candidate>> {
        let (own_account, _, date, amount, partner) = self.transfer_row(tx_id)?;
        let target = self.find_account(account)?;
        ensure!(target != own_account, "a transfer goes to another account");
        // A row already linked in this account keeps its partner as the suggestion.
        let partner_here = match partner {
            Some(p) => self.transfer_row(&p).ok().filter(|(a, ..)| *a == target).map(|_| p),
            None => None,
        };
        let suggested = match partner_here {
            Some(p) => Some(p),
            None => self.suggested_side(tx_id, target)?.map(|(id, _)| id),
        };
        let mut stmt = self.conn.prepare(
            "SELECT t.id, t.date, t.payee, COALESCE(c.name, ''), t.amount_cents FROM transactions t
             LEFT JOIN categories c ON c.id = t.category_id
             WHERE t.account_id = ?1 AND t.id <> ?2 AND (t.transfer_id IS NULL OR t.transfer_id = ?2)
               AND COALESCE(c.name, '') <> 'Split' AND t.split_of IS NULL
               AND ((t.amount_cents = -?3 AND ABS(julianday(t.date) - julianday(?4)) <= 30)
                 OR (t.amount_cents * ?3 < 0 AND ABS(t.amount_cents + ?3) <= MAX(100, ABS(?3) / 50)
                     AND ABS(julianday(t.date) - julianday(?4)) <= ?5))
             ORDER BY t.amount_cents <> -?3, ABS(t.amount_cents + ?3), ABS(julianday(t.date) - julianday(?4)), t.date
             LIMIT 40",
        )?;
        let rows = stmt.query_map(params![target, tx_id, amount, date, WINDOW_DAYS], |r| {
            Ok(Candidate { id: r.get(0)?, date: r.get(1)?, payee: r.get(2)?, category: r.get(3)?, amount_cents: r.get(4)?, suggested: false })
        })?;
        let mut out = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        for c in &mut out {
            c.suggested = suggested.as_deref() == Some(c.id.as_str());
        }
        // The suggestion first, whatever the order put it.
        out.sort_by_key(|c| !c.suggested);
        Ok(out)
    }

    /// Links `tx_id` with `other_id` (in another account) as the two sides of a transfer, both
    /// filed under Transfer. Links either had before are undone first.
    pub fn link_transfer_to(&mut self, tx_id: &str, other_id: &str) -> Result<()> {
        let (own_account, _, _, _, linked) = self.transfer_row(tx_id)?;
        let (other_account, _, _, _, other_linked) = self.transfer_row(other_id)?;
        ensure!(own_account != other_account, "a transfer goes to another account");
        if linked.as_deref() == Some(other_id) {
            return Ok(());
        }
        if linked.is_some() {
            self.unlink_transfer(tx_id)?;
        }
        if other_linked.is_some() {
            self.unlink_transfer(other_id)?;
        }
        let transfer = transfer_category(&self.conn)?;
        let t = self.conn.transaction()?;
        crate::splits::drop_parts(&t, tx_id)?;
        crate::splits::drop_parts(&t, other_id)?;
        t.execute("UPDATE transactions SET category_id = ?2, transfer_id = ?3 WHERE id = ?1", params![tx_id, transfer, other_id])?;
        t.execute("UPDATE transactions SET category_id = ?2, transfer_id = ?3 WHERE id = ?1", params![other_id, transfer, tx_id])?;
        t.commit()?;
        Ok(())
    }

    /// Creates the other side of `tx_id` in `account` (same date, opposite amount) and links
    /// them. Returns the new row's id.
    pub fn create_transfer_side(&mut self, tx_id: &str, account: &str) -> Result<String> {
        let (own_account, own_name, date, amount, linked) = self.transfer_row(tx_id)?;
        let target = self.find_account(account)?;
        ensure!(target != own_account, "a transfer goes to another account");
        if linked.is_some() {
            self.unlink_transfer(tx_id)?;
        }
        let transfer = transfer_category(&self.conn)?;
        let other = format!("{CREATED}{tx_id}");
        let payee = if -amount > 0 { format!("Transfer from {own_name}") } else { format!("Transfer to {own_name}") };
        let t = self.conn.transaction()?;
        crate::splits::drop_parts(&t, tx_id)?;
        t.execute(
            "INSERT INTO transactions (id, source, account_id, date, payee, category_id, memo, amount_cents, external_id, transfer_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, '', ?7, '', ?8)",
            params![other, MANUAL, target, date, payee, transfer, -amount, tx_id],
        )?;
        t.execute("UPDATE transactions SET category_id = ?2, transfer_id = ?3 WHERE id = ?1", params![tx_id, transfer, other])?;
        t.commit()?;
        Ok(other)
    }

    /// Files `tx_id` as a transfer with `account` and links it to the suggested other side
    /// there, or creates one when nothing is suggested.
    pub fn link_transfer(&mut self, tx_id: &str, account: &str) -> Result<Linked> {
        let (own_account, _, _, _, linked) = self.transfer_row(tx_id)?;
        let target = self.find_account(account)?;
        ensure!(target != own_account, "a transfer goes to another account");
        if linked.is_some() {
            self.unlink_transfer(tx_id)?;
        }
        match self.suggested_side(tx_id, target)? {
            Some((other, date)) => {
                self.link_transfer_to(tx_id, &other)?;
                Ok(Linked::Matched { other, date })
            }
            None => Ok(Linked::Created { other: self.create_transfer_side(tx_id, account)? }),
        }
    }

    /// Undoes a row's transfer link. An other side Ledgerly created goes too, unless an import
    /// has adopted it or it has attachments since. Returns whether it was deleted.
    pub fn unlink_transfer(&self, tx_id: &str) -> Result<bool> {
        let partner: Option<String> =
            self.conn.query_row("SELECT transfer_id FROM transactions WHERE id = ?1", params![tx_id], |r| r.get(0)).optional()?.flatten();
        self.conn.execute("UPDATE transactions SET transfer_id = NULL WHERE id = ?1 OR transfer_id = ?1", params![tx_id])?;
        let Some(partner) = partner else { return Ok(false) };
        if !partner.starts_with(CREATED) {
            return Ok(false);
        }
        let removed = self.conn.execute(
            "DELETE FROM transactions WHERE id = ?1 AND external_id = ''
               AND NOT EXISTS (SELECT 1 FROM attachments WHERE tx_id = ?1)",
            params![partner],
        )?;
        Ok(removed > 0)
    }

    /// Changes a transaction's date, text, memo and amount. The other side of a transfer that
    /// Ledgerly created follows the date and the amount; returns whether it did.
    pub fn update_transaction(&mut self, tx_id: &str, date: &str, payee: &str, memo: &str, amount_cents: i64) -> Result<bool> {
        ensure!(NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok(), "\"{date}\" is not a date like 2026-11-18");
        let t = self.conn.transaction()?;
        let (old_date, old_amount, split_of, old_payee, old_memo): (String, i64, Option<String>, String, String) = t
            .query_row("SELECT date, amount_cents, split_of, payee, memo FROM transactions WHERE id = ?1", params![tx_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .optional()?
            .with_context(|| format!("transaction {tx_id} not found"))?;
        if split_of.is_some() {
            ensure!(date == old_date && amount_cents == old_amount, "this is a part of a split: change its amount in the split, and the date on the whole transaction");
        }
        let parts: i64 = t.query_row("SELECT COUNT(*) FROM transactions WHERE split_of = ?1", params![tx_id], |r| r.get(0))?;
        ensure!(parts == 0 || amount_cents == old_amount, "this transaction is split: change the split first, or take it apart");
        t.execute("UPDATE transactions SET date = ?2, payee = ?3 WHERE split_of = ?1", params![tx_id, date, payee.trim()])?;
        let changed = date != old_date || payee.trim() != old_payee || memo.trim() != old_memo || amount_cents != old_amount;
        let n = t.execute(
            "UPDATE transactions SET date = ?2, payee = ?3, memo = ?4, amount_cents = ?5, edited = edited OR ?6 WHERE id = ?1",
            params![tx_id, date, payee.trim(), memo.trim(), amount_cents, changed],
        )?;
        ensure!(n == 1, "transaction {tx_id} not found");
        let partner: Option<String> = t.query_row("SELECT transfer_id FROM transactions WHERE id = ?1", params![tx_id], |r| r.get(0))?;
        let mirrored = match partner.filter(|p| p.starts_with(CREATED)) {
            Some(p) => t.execute("UPDATE transactions SET date = ?2, amount_cents = ?3 WHERE id = ?1 AND external_id = ''", params![p, date, -amount_cents])? > 0,
            None => false,
        };
        t.commit()?;
        Ok(mirrored)
    }

    /// Links the existing Transfer rows to their other side: the opposite amount in another
    /// account within the window. A YNAB payee "… Transfer : <account>" narrows the choice to
    /// that account, on either side. Rounds repeat until nothing changes, each taking the first
    /// rule that finds pairs:
    /// 1. a row with one possible side gets it, unless that side is another row's only one too;
    /// 2. two rows that are each other's clearly closest date;
    /// 3. twins: rows whose closest sides are all alike (same account and day) pair in order.
    pub fn pair_transfers(&mut self) -> Result<Paired> {
        struct Row {
            id: String,
            account: i64,
            account_name: String,
            date: NaiveDate,
            amount: i64,
            payee: String,
        }
        // "DECOBIKE / Transfer : Casey" -> "Casey".
        fn named(payee: &str) -> Option<&str> {
            payee.rfind("Transfer : ").map(|at| payee[at + "Transfer : ".len()..].trim())
        }
        let transfer = transfer_category(&self.conn)?;
        let rows: Vec<Row> = {
            let mut stmt = self.conn.prepare(
                "SELECT t.id, t.account_id, a.name, t.date, t.amount_cents, t.payee FROM transactions t
                 JOIN accounts a ON a.id = t.account_id
                 WHERE t.category_id = ?1 AND t.transfer_id IS NULL AND t.amount_cents <> 0
                 ORDER BY t.date, t.rowid",
            )?;
            let mapped = stmt.query_map(params![transfer], |r| {
                Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get::<_, String>(3)?, r.get(4)?, r.get(5)?))
            })?;
            let mut out = Vec::new();
            for m in mapped {
                let (id, account, account_name, date, amount, payee) = m?;
                if let Ok(date) = NaiveDate::parse_from_str(&date, "%Y-%m-%d") {
                    out.push(Row { id, account, account_name, date, amount, payee });
                }
            }
            out
        };
        let mut by_amount: HashMap<i64, Vec<usize>> = HashMap::new();
        for (i, r) in rows.iter().enumerate() {
            by_amount.entry(r.amount).or_default().push(i);
        }
        let gap = |i: usize, j: usize| (rows[i].date - rows[j].date).num_days().abs();
        let narrow = |all: Vec<usize>, keep: &dyn Fn(usize) -> bool| -> Vec<usize> {
            let some: Vec<usize> = all.iter().copied().filter(|&j| keep(j)).collect();
            if some.is_empty() { all } else { some }
        };
        let candidates = |i: usize, paired: &[bool]| -> Vec<usize> {
            let r = &rows[i];
            let all: Vec<usize> = by_amount
                .get(&-r.amount)
                .map(|v| v.iter().copied().filter(|&j| !paired[j] && rows[j].account != r.account && gap(i, j) <= WINDOW_DAYS).collect())
                .unwrap_or_default();
            // This row names the other account; then the other rows that name this one.
            let all = match named(&r.payee) {
                Some(name) => narrow(all, &|j| rows[j].account_name.eq_ignore_ascii_case(name)),
                None => all,
            };
            if all.len() > 1 { narrow(all, &|j| named(&rows[j].payee).is_some_and(|n| n.eq_ignore_ascii_case(&r.account_name))) } else { all }
        };
        let nearest = |i: usize, c: &[usize]| -> Vec<usize> {
            let Some(best) = c.iter().map(|&j| gap(i, j)).min() else { return Vec::new() };
            c.iter().copied().filter(|&j| gap(i, j) == best).collect()
        };
        let alike = |set: &[usize]| set.windows(2).all(|w| rows[w[0]].account == rows[w[1]].account && rows[w[0]].date == rows[w[1]].date);
        let mut paired = vec![false; rows.len()];
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        loop {
            let open: Vec<usize> = (0..rows.len()).filter(|&i| !paired[i]).collect();
            let cands: HashMap<usize, Vec<usize>> = open.iter().map(|&i| (i, candidates(i, &paired))).collect();
            let mut found: Vec<(usize, usize)> = Vec::new();
            // 1. One possible side.
            let mut sole_of: HashMap<usize, usize> = HashMap::new();
            for &i in &open {
                if let [j] = cands[&i].as_slice() {
                    *sole_of.entry(*j).or_default() += 1;
                }
            }
            for &i in &open {
                if let [j] = cands[&i].as_slice()
                    && sole_of[j] == 1
                    && (cands[j].len() != 1 || i < *j)
                {
                    found.push((i, *j));
                }
            }
            // 2. Each other's clearly closest date.
            if found.is_empty() {
                for &i in &open {
                    if let [j] = nearest(i, &cands[&i]).as_slice()
                        && i < *j
                        && nearest(*j, &cands[j]).as_slice() == [i]
                    {
                        found.push((i, *j));
                    }
                }
            }
            // 3. Twins, in order.
            if found.is_empty() {
                let mut taken = HashSet::new();
                for &i in &open {
                    if taken.contains(&i) {
                        continue;
                    }
                    let near = nearest(i, &cands[&i]);
                    if near.is_empty() || !alike(&near) {
                        continue;
                    }
                    if let Some(&j) = near.iter().find(|j| !taken.contains(*j)) {
                        let back = nearest(j, &cands[&j]);
                        if back.contains(&i) && alike(&back) {
                            taken.insert(i);
                            taken.insert(j);
                            found.push((i, j));
                        }
                    }
                }
            }
            let mut progress = false;
            for (i, j) in found {
                if !paired[i] && !paired[j] {
                    paired[i] = true;
                    paired[j] = true;
                    pairs.push((i, j));
                    progress = true;
                }
            }
            if !progress {
                break;
            }
        }
        let mut stats = Paired::default();
        for i in (0..rows.len()).filter(|&i| !paired[i]) {
            if candidates(i, &paired).is_empty() { stats.unmatched += 1 } else { stats.ambiguous += 1 }
        }
        let t = self.conn.transaction()?;
        {
            let mut link = t.prepare("UPDATE transactions SET transfer_id = ?2 WHERE id = ?1")?;
            for (i, j) in &pairs {
                link.execute(params![rows[*i].id, rows[*j].id])?;
                link.execute(params![rows[*j].id, rows[*i].id])?;
            }
        }
        t.commit()?;
        stats.linked = pairs.len();
        Ok(stats)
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

    fn db(rows: &[NewTx]) -> Db {
        let mut db = Db::open_in_memory().unwrap();
        db.replace_source("t", rows).unwrap();
        db
    }

    fn category(db: &Db, id: &str) -> String {
        db.all_transactions().unwrap().into_iter().find(|t| t.id == id).map(|t| t.category).unwrap_or_default()
    }

    #[test]
    fn links_to_the_closest_unlinked_opposite_amount() {
        let mut db = db(&[
            row("a", "Chequing", "2026-11-02", "", -50_000, ""),
            row("far", "Savings", "2026-11-20", "", 50_000, ""),
            row("near", "Savings", "2026-11-03", "", 50_000, ""),
            row("food", "Savings", "2026-11-02", "Food", 50_000, ""),
        ]);
        let linked = db.link_transfer("a", "Savings").unwrap();
        assert_eq!(linked, Linked::Matched { other: "near".into(), date: "2026-11-03".into() });
        let links = db.transfer_links().unwrap();
        assert_eq!(links["a"], ("near".to_string(), "Savings".to_string()));
        assert_eq!(links["near"], ("a".to_string(), "Chequing".to_string()));
        assert_eq!((category(&db, "a"), category(&db, "near"), category(&db, "food")), ("Transfer".into(), "Transfer".into(), "Food".into()));
        assert!(db.link_transfer("a", "Chequing").is_err(), "not to its own account");
    }

    #[test]
    fn creates_the_other_side_and_removes_it_when_unlinked() {
        let mut db = db(&[row("a", "Chequing", "2026-11-02", "", -50_000, ""), row("s", "Savings", "2026-10-01", "", 50_000, "")]);
        let Linked::Created { other } = db.link_transfer("a", "Savings").unwrap() else { panic!("nothing within the window should match") };
        let created = db.all_transactions().unwrap().into_iter().find(|t| t.id == other).unwrap();
        assert_eq!((created.account.as_str(), created.amount_cents, created.date.as_str(), created.payee.as_str()), ("Savings", 50_000, "2026-11-02", "Transfer from Chequing"));
        assert!(db.unlink_transfer("a").unwrap(), "the created side goes");
        assert!(db.transfer_links().unwrap().is_empty());
        assert_eq!(db.all_transactions().unwrap().len(), 2);
    }

    #[test]
    fn imports_adopt_rows_typed_by_hand() {
        let mut db = db(&[
            row("typed", "Chequing", "2026-11-02", "Transfer", -50_000, ""),
            row("sw", "Casey", "2026-11-01", "Food", 2_000, ""),
            row("old", "Savings", "2025-01-01", "", 1, "1"),
        ]);
        db.link_transfer("typed", "Savings").unwrap();
        let bank = NewTx { source: "ofx".into(), payee: "TRANSFER OUT".into(), ..row("ofx:9", "Chequing", "2026-11-04", "", -50_000, "9") };
        let splitwise = NewTx { source: "splitwise".into(), payee: "Groceries".into(), ..row("splitwise:7", "Casey", "2026-11-05", "", 2_000, "7") };
        let preview = db.adoptions("Chequing", &[("2026-11-04".into(), -50_000)]).unwrap();
        assert_eq!(preview[0].as_ref().map(|a| a.id.as_str()), Some("typed"));
        assert_eq!(db.import_new(&[bank, splitwise]).unwrap(), 2);
        let txs = db.all_transactions().unwrap();
        let typed = txs.iter().find(|t| t.id == "typed").unwrap();
        assert_eq!((typed.date.as_str(), typed.payee.as_str(), typed.source.as_str()), ("2026-11-04", "Ptyped", "ofx"), "the bank's date; the typed text stays");
        let sw = txs.iter().find(|t| t.id == "sw").unwrap();
        assert_eq!((sw.date.as_str(), sw.category.as_str()), ("2026-11-01", "Food"), "a Splitwise date is the day it was entered: the typed date stays");
        assert!(!txs.iter().any(|t| t.id == "ofx:9" || t.id == "splitwise:7"), "nothing added next to them");
        assert!(db.transfer_links().unwrap().contains_key("typed"), "the link survives the adoption");
        assert_eq!(db.import_new(&[row("ofx:10", "Chequing", "2026-11-04", "", -50_000, "9")]).unwrap(), 0, "the same bank row again");
    }

    #[test]
    fn candidates_put_the_suggestion_first_and_allow_any_choice() {
        let mut db = db(&[
            row("a", "Chequing", "2026-11-02", "", -50_000, ""),
            row("exact", "Savings", "2026-11-03", "", 50_000, ""),
            row("later", "Savings", "2026-11-25", "Food", 50_000, ""),
            row("cents", "Savings", "2026-11-02", "", 49_999, ""),
            row("same-way", "Savings", "2026-11-02", "", -50_000, ""),
            row("unrelated", "Savings", "2026-11-02", "Food", 20_000, ""),
        ]);
        let c = db.transfer_candidates("a", "Savings").unwrap();
        let ids: Vec<&str> = c.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["exact", "later", "cents"], "suggestion, other exact amounts, then near misses; never the same direction or a far amount");
        assert!(c[0].suggested && !c[1].suggested);
        db.link_transfer_to("a", "cents").unwrap();
        assert_eq!(db.transfer_links().unwrap()["a"].0, "cents", "a few cents apart, linked by hand");
        assert_eq!(db.transfer_candidates("a", "Savings").unwrap()[0].id, "cents", "the current partner stays offered, first");
        db.link_transfer_to("exact", "a").unwrap();
        let links = db.transfer_links().unwrap();
        assert_eq!(links["a"].0, "exact");
        assert!(!links.contains_key("cents"), "the old partner is let go");
        let created = db.create_transfer_side("a", "Savings").unwrap();
        assert_eq!(db.transfer_links().unwrap()["a"].0, created);
    }

    #[test]
    fn edits_a_row_and_the_side_ledgerly_created() {
        let mut db = db(&[row("a", "Chequing", "2026-11-02", "", -50_000, ""), row("old", "Savings", "2025-01-01", "", 1, "1")]);
        let Linked::Created { other } = db.link_transfer("a", "Savings").unwrap() else { panic!("expected a created side") };
        assert!(db.update_transaction("a", "2026-11-03", "  Rent share ", "for Nov", -52_500).unwrap());
        let txs = db.all_transactions().unwrap();
        let a = txs.iter().find(|t| t.id == "a").unwrap();
        assert_eq!((a.date.as_str(), a.payee.as_str(), a.memo.as_str(), a.amount_cents), ("2026-11-03", "Rent share", "for Nov", -52_500));
        let o = txs.iter().find(|t| t.id == other).unwrap();
        assert_eq!((o.date.as_str(), o.amount_cents), ("2026-11-03", 52_500));
        assert!(!db.update_transaction("old", "2025-01-02", "x", "", 2).unwrap(), "no transfer: nothing follows");
        assert!(db.update_transaction("a", "3 Nov", "x", "", 1).is_err());
    }

    #[test]
    fn untangles_single_sides_and_pairs_twins() {
        let mut db = db(&[
            // LOC -> Chequing and Chequing -> Maple on the same day, same amount.
            row("loc", "LOC", "2026-03-10", "Transfer", -150_000, ""),
            row("in", "Chequing", "2026-03-10", "Transfer", 150_000, ""),
            row("send", "Chequing", "2026-03-10", "Transfer", -150_000, ""),
            row("td", "Maple", "2026-03-10", "Transfer", 150_000, ""),
            // Two identical charges moved to another account.
            row("x1", "Rewards", "2025-01-22", "Transfer", -513, ""),
            row("x2", "Rewards", "2025-01-22", "Transfer", -513, ""),
            row("y1", "Casey", "2025-01-22", "Transfer", 513, ""),
            row("y2", "Casey", "2025-01-22", "Transfer", 513, ""),
        ]);
        let stats = db.pair_transfers().unwrap();
        let links = db.transfer_links().unwrap();
        assert_eq!(links["in"].0, "loc");
        assert_eq!(links["send"].0, "td");
        assert_eq!(links["x1"].1, "Casey");
        assert_eq!(links["x2"].1, "Casey");
        assert_ne!(links["x1"].0, links["x2"].0);
        assert_eq!(stats, Paired { linked: 4, ambiguous: 0, unmatched: 0 });
    }

    #[test]
    fn pairs_existing_transfers_only_when_unambiguous() {
        let mut db = db(&[
            row("a1", "Chequing", "2026-01-05", "Transfer", -10_000, ""),
            row("a2", "Savings", "2026-01-06", "Transfer", 10_000, ""),
            // Two possible sides: the closer date wins.
            row("b1", "Chequing", "2026-02-05", "Transfer", -20_000, ""),
            row("b2", "Savings", "2026-02-05", "Transfer", 20_000, ""),
            row("b3", "Visa", "2026-02-06", "Transfer", 20_000, ""),
            // The YNAB payee names the account, which settles it.
            NewTx { payee: "Transfer : Visa".into(), ..row("c1", "Chequing", "2026-03-05", "Transfer", -30_000, "") },
            row("c2", "Savings", "2026-03-05", "Transfer", 30_000, ""),
            row("c3", "Visa", "2026-03-06", "Transfer", 30_000, ""),
            row("lonely", "Chequing", "2026-04-01", "Transfer", -1, ""),
        ]);
        let stats = db.pair_transfers().unwrap();
        let links = db.transfer_links().unwrap();
        assert_eq!(links["a1"].0, "a2");
        assert_eq!(links["c1"].0, "c3", "the payee named Visa");
        assert_eq!(links["b1"].0, "b2", "the same day beats the next day");
        assert_eq!(stats, Paired { linked: 3, ambiguous: 0, unmatched: 3 }, "lonely, b3 and c2 have no side left");
    }
}
