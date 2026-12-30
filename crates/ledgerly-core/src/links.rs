//! Links between transactions that belong together (a refund and what it paid back, a deposit
//! and the final payment), put on by hand like links between tickets. A link goes both ways and
//! changes nothing else: no category, no amount. Transfers have links of their own
//! (`transfers.rs`), which do.
//!
//! Stored by transaction id without a foreign key, like labels, so re-importing a source keeps
//! them; a link to a transaction that is not there is not shown.

use crate::db::Db;
use anyhow::{Result, ensure};
use rusqlite::{Connection, params};
use std::collections::HashMap;

/// Takes every link off a transaction.
pub(crate) fn drop_links(conn: &Connection, tx_id: &str) -> Result<()> {
    conn.execute("DELETE FROM tx_links WHERE a = ?1 OR b = ?1", params![tx_id])?;
    Ok(())
}

/// Links of the parts `tx_id` is split into move to the whole, for when the parts go.
pub(crate) fn links_to_whole(conn: &Connection, tx_id: &str) -> Result<()> {
    conn.execute(
        "WITH parts AS (SELECT id FROM transactions WHERE split_of = ?1),
              ends AS (SELECT CASE WHEN a IN parts THEN b ELSE a END AS other FROM tx_links WHERE a IN parts OR b IN parts)
         INSERT OR IGNORE INTO tx_links (a, b)
           SELECT MIN(?1, other), MAX(?1, other) FROM ends WHERE other <> ?1 AND other NOT IN parts",
        params![tx_id],
    )?;
    conn.execute(
        "DELETE FROM tx_links WHERE a IN (SELECT id FROM transactions WHERE split_of = ?1)
                                 OR b IN (SELECT id FROM transactions WHERE split_of = ?1)",
        params![tx_id],
    )?;
    Ok(())
}

impl Db {
    /// The transactions each one is linked to, by transaction id: every link from both ends.
    pub fn tx_links(&self) -> Result<HashMap<String, Vec<String>>> {
        let mut stmt = self.conn.prepare(
            "SELECT l.a, l.b FROM tx_links l
             JOIN transactions x ON x.id = l.a JOIN transactions y ON y.id = l.b ORDER BY l.rowid",
        )?;
        let mut out: HashMap<String, Vec<String>> = HashMap::new();
        for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (a, b) = r?;
            out.entry(a.clone()).or_default().push(b.clone());
            out.entry(b).or_default().push(a);
        }
        Ok(out)
    }

    /// Links these transactions, each with every other. Returns how many links are new.
    pub fn link_transactions(&mut self, tx_ids: &[String]) -> Result<usize> {
        let t = self.conn.transaction()?;
        for id in tx_ids {
            let there: bool = t.query_row("SELECT COUNT(*) FROM transactions WHERE id = ?1", params![id], |r| r.get(0))?;
            ensure!(there, "transaction {id} not found");
        }
        let mut n = 0;
        for (i, x) in tx_ids.iter().enumerate() {
            for y in tx_ids[i + 1..].iter().filter(|y| *y != x) {
                n += t.execute("INSERT OR IGNORE INTO tx_links (a, b) VALUES (?1, ?2)", params![x.min(y), x.max(y)])?;
            }
        }
        t.commit()?;
        Ok(n)
    }

    /// Takes the link between two transactions away. Returns whether there was one.
    pub fn unlink_transactions(&self, x: &str, y: &str) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM tx_links WHERE a = ?1 AND b = ?2", params![x.min(y), x.max(y)])? > 0)
    }
}

#[cfg(test)]
mod tests {
    use crate::db::{Db, NewTx};
    use crate::splits::Part;

    fn tx(id: &str, cents: i64) -> NewTx {
        NewTx {
            id: id.into(),
            source: "s".into(),
            account: "Card".into(),
            date: "2026-03-12".into(),
            payee: "P".into(),
            category: "Health:Dentist".into(),
            memo: String::new(),
            amount_cents: cents,
            external_id: String::new(),
        }
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn linked(db: &Db, id: &str) -> Vec<String> {
        let mut v = db.tx_links().unwrap().remove(id).unwrap_or_default();
        v.sort();
        v
    }

    #[test]
    fn links_go_both_ways_once() {
        let mut db = Db::open_in_memory().unwrap();
        let all = [tx("visit", -10_000), tx("refund", 8_000), tx("share", 2_000), tx("other", -500)];
        db.replace_source("s", &all).unwrap();
        assert_eq!(db.link_transactions(&ids(&["visit", "refund"])).unwrap(), 1);
        assert_eq!(db.link_transactions(&ids(&["refund", "visit"])).unwrap(), 0, "the same link from the other end");
        assert_eq!(db.link_transactions(&ids(&["visit", "visit"])).unwrap(), 0, "not with itself");
        assert_eq!(db.link_transactions(&ids(&["visit", "refund", "share"])).unwrap(), 2, "each with every other");
        assert_eq!(linked(&db, "refund"), ["share", "visit"]);
        assert!(linked(&db, "other").is_empty());
        assert!(db.link_transactions(&ids(&["visit", "nope"])).is_err());

        assert!(db.unlink_transactions("visit", "share").unwrap());
        assert!(!db.unlink_transactions("share", "visit").unwrap(), "gone from both ends");
        assert_eq!(linked(&db, "share"), ["refund"]);

        // A source imported again keeps them; one without the row hides its links.
        db.replace_source("s", &all).unwrap();
        assert_eq!(linked(&db, "refund"), ["share", "visit"]);
        db.replace_source("s", &all[1..]).unwrap();
        assert_eq!(linked(&db, "refund"), ["share"]);
    }

    #[test]
    fn deleting_takes_the_links_along() {
        let mut db = Db::open_in_memory().unwrap();
        let all = [tx("visit", -10_000), tx("refund", 8_000)];
        db.replace_source("s", &all).unwrap();
        db.link_transactions(&ids(&["visit", "refund"])).unwrap();
        db.delete_transaction("refund").unwrap();
        db.replace_source("s", &all).unwrap();
        assert!(db.tx_links().unwrap().is_empty());
    }

    #[test]
    fn a_parts_links_move_to_the_whole() {
        let mut db = Db::open_in_memory().unwrap();
        db.replace_source("s", &[tx("visit", -10_000), tx("refund", 8_000)]).unwrap();
        let part = |cents| Part { category: "Health:Dentist".into(), memo: String::new(), amount_cents: cents };
        db.split_transaction("visit", &[part(-6_000), part(-4_000)]).unwrap();
        let parts: Vec<String> = db.split_links().unwrap().into_keys().collect();
        db.link_transactions(&[parts[0].clone(), "refund".into()]).unwrap();
        db.link_transactions(&[parts[0].clone(), parts[1].clone()]).unwrap();
        db.clear_transaction_category("visit").unwrap();
        assert_eq!(linked(&db, "refund"), ["visit"]);
        assert_eq!(linked(&db, "visit"), ["refund"], "not with itself through its parts");
    }
}
