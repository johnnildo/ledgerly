//! Labels: names put on transactions to group them by event ("Mom's final days", "Las Vegas
//! wedding") across categories. A transaction can carry several. They never change a category
//! or a budget line; a label's total is what its rows add up to.
//!
//! Labels are put on by hand. A label on a split covers its parts. Linked by transaction id
//! without a foreign key, like attachments, so re-importing a source keeps them.
//!
//! The budget can leave chosen labels out of its actuals (`EXCLUDE_KEY`), to compare years
//! without a one-off event in them.

use crate::budget::Month;
use crate::db::{Db, is_non_budget};
use anyhow::{Result, bail, ensure};
use rusqlite::{OptionalExtension, params};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Setting holding the labels left out of the budget: their ids, comma-separated.
pub const EXCLUDE_KEY: &str = "budget.exclude_labels";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label {
    pub id: i64,
    pub name: String,
}

/// One label with what its rows add up to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub id: i64,
    pub name: String,
    /// Transactions carrying the label (a split counts once).
    pub rows: usize,
    /// Dates of the first and last of them; None for a label on nothing.
    pub first: Option<String>,
    pub last: Option<String>,
    /// Spending and income under it: transfers, split parents and equity left out, the parts of
    /// a labelled split counted.
    pub total: i64,
    /// The smallest other label whose rows include all of this one's: shown under it.
    pub inside: Option<i64>,
    /// Left out of the budget's actuals.
    pub excluded: bool,
}

/// Where a label's money went.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Breakdown {
    /// By category name ("" for uncategorised), biggest spending first.
    pub categories: Vec<(String, i64)>,
    pub months: Vec<(Month, i64)>,
}

/// A row and every label on it, the split parent's included: (tx id, date, category, amount, label).
struct Labelled {
    tx_id: String,
    date: String,
    category: String,
    amount: i64,
    label: i64,
    /// Carried by the row itself, not through its split parent.
    own: bool,
}

/// Every transaction a label covers, its own and through a labelled split parent.
const EFFECTIVE: &str = "SELECT l.tx_id, l.label_id, 1 AS own FROM tx_labels l
                         UNION ALL
                         SELECT t.id, l.label_id, 0 FROM transactions t JOIN tx_labels l ON l.tx_id = t.split_of";

fn valid_name(name: &str) -> Result<String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    ensure!(!name.is_empty(), "a label needs a name");
    ensure!(!name.contains(','), "a label's name cannot have a comma");
    Ok(name)
}

impl Db {
    /// Every label, by name.
    pub fn labels(&self) -> Result<Vec<Label>> {
        let mut stmt = self.conn.prepare("SELECT id, name FROM labels ORDER BY name COLLATE NOCASE")?;
        let rows = stmt.query_map([], |r| Ok(Label { id: r.get(0)?, name: r.get(1)? }))?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    /// The label with this name (ignoring case), added when there is none. Returns its id.
    pub fn add_label(&self, name: &str) -> Result<i64> {
        let name = valid_name(name)?;
        if let Some(id) = self.conn.query_row("SELECT id FROM labels WHERE name = ?1", params![name], |r| r.get(0)).optional()? {
            return Ok(id);
        }
        self.conn.execute("INSERT INTO labels (name) VALUES (?1)", params![name])?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Renames a label; a name another label has is refused.
    pub fn rename_label(&self, id: i64, name: &str) -> Result<()> {
        let name = valid_name(name)?;
        let other: Option<String> =
            self.conn.query_row("SELECT name FROM labels WHERE name = ?1 AND id <> ?2", params![name, id], |r| r.get(0)).optional()?;
        if let Some(other) = other {
            bail!("there is already a label \"{other}\"");
        }
        let n = self.conn.execute("UPDATE labels SET name = ?2 WHERE id = ?1", params![id, name])?;
        ensure!(n == 1, "label {id} not found");
        Ok(())
    }

    /// Deletes a label: its transactions stay as they are. Returns how many carried it.
    pub fn delete_label(&self, id: i64) -> Result<usize> {
        let n = self.conn.execute("DELETE FROM tx_labels WHERE label_id = ?1", params![id])?;
        self.conn.execute("DELETE FROM labels WHERE id = ?1", params![id])?;
        let left: Vec<i64> = self.excluded_labels()?.into_iter().filter(|&l| l != id).collect();
        self.set_excluded_labels(&left)?;
        Ok(n)
    }

    /// The labels each transaction carries itself, by transaction id.
    pub fn tx_labels(&self) -> Result<HashMap<String, Vec<i64>>> {
        let mut stmt = self.conn.prepare("SELECT tx_id, label_id FROM tx_labels ORDER BY rowid")?;
        let mut out: HashMap<String, Vec<i64>> = HashMap::new();
        for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (tx, label) = r?;
            out.entry(tx).or_default().push(label);
        }
        Ok(out)
    }

    /// Puts a label on these transactions, or takes it off. Returns how many changed.
    pub fn set_label(&mut self, tx_ids: &[String], label_id: i64, on: bool) -> Result<usize> {
        let exists: bool = self.conn.query_row("SELECT COUNT(*) FROM labels WHERE id = ?1", params![label_id], |r| r.get(0))?;
        ensure!(exists, "label {label_id} not found");
        let t = self.conn.transaction()?;
        let mut n = 0;
        for id in tx_ids {
            n += if on {
                t.execute("INSERT OR IGNORE INTO tx_labels (tx_id, label_id) SELECT id, ?2 FROM transactions WHERE id = ?1", params![id, label_id])?
            } else {
                t.execute("DELETE FROM tx_labels WHERE tx_id = ?1 AND label_id = ?2", params![id, label_id])?
            };
        }
        t.commit()?;
        Ok(n)
    }

    /// Labels left out of the budget's actuals.
    pub fn excluded_labels(&self) -> Result<Vec<i64>> {
        Ok(self.setting(EXCLUDE_KEY)?.map(|s| s.split(',').filter_map(|p| p.trim().parse().ok()).collect()).unwrap_or_default())
    }

    pub fn set_excluded_labels(&self, ids: &[i64]) -> Result<()> {
        let mut ids = ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        self.set_setting(EXCLUDE_KEY, &ids.iter().map(i64::to_string).collect::<Vec<_>>().join(","))
    }

    /// The SQL condition, on `transactions t`, that leaves out rows under an excluded label;
    /// "" when none is. Ids are integers, so they are written in directly.
    pub(crate) fn excluded_condition(&self) -> Result<String> {
        let ids = self.excluded_labels()?;
        if ids.is_empty() {
            return Ok(String::new());
        }
        let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        Ok(format!(
            "NOT EXISTS (SELECT 1 FROM tx_labels x WHERE x.label_id IN ({list}) AND (x.tx_id = t.id OR x.tx_id = t.split_of))"
        ))
    }

    fn labelled(&self, only: Option<i64>) -> Result<Vec<Labelled>> {
        let sql = format!(
            "SELECT e.tx_id, t.date, COALESCE(c.name, ''), t.amount_cents, e.label_id, e.own
             FROM ({EFFECTIVE}) e JOIN transactions t ON t.id = e.tx_id
             LEFT JOIN categories c ON c.id = t.category_id
             WHERE ?1 IS NULL OR e.label_id = ?1"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![only], |r| {
            Ok(Labelled { tx_id: r.get(0)?, date: r.get(1)?, category: r.get(2)?, amount: r.get(3)?, label: r.get(4)?, own: r.get(5)? })
        })?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    /// Every label with its rows, dates and total, by name.
    pub fn label_summaries(&self) -> Result<Vec<Summary>> {
        let excluded: HashSet<i64> = self.excluded_labels()?.into_iter().collect();
        let mut sets: HashMap<i64, HashSet<String>> = HashMap::new();
        let mut out: Vec<Summary> = self
            .labels()?
            .into_iter()
            .map(|l| Summary { excluded: excluded.contains(&l.id), id: l.id, name: l.name, rows: 0, first: None, last: None, total: 0, inside: None })
            .collect();
        let at: HashMap<i64, usize> = out.iter().enumerate().map(|(i, s)| (s.id, i)).collect();
        for r in self.labelled(None)? {
            let Some(&i) = at.get(&r.label) else { continue };
            let s = &mut out[i];
            if r.own {
                s.rows += 1;
                sets.entry(r.label).or_default().insert(r.tx_id);
                if s.first.as_deref().is_none_or(|d| r.date.as_str() < d) {
                    s.first = Some(r.date.clone());
                }
                if s.last.as_deref().is_none_or(|d| r.date.as_str() > d) {
                    s.last = Some(r.date.clone());
                }
            }
            if !is_non_budget(&r.category) {
                s.total += r.amount;
            }
        }
        // A label sits inside the smallest other label that has all of its rows (and more).
        for s in &mut out {
            let Some(mine) = sets.get(&s.id) else { continue };
            s.inside = sets
                .iter()
                .filter(|(id, theirs)| **id != s.id && theirs.len() > mine.len() && mine.is_subset(theirs))
                .min_by_key(|(id, theirs)| (theirs.len(), **id))
                .map(|(id, _)| *id);
        }
        Ok(out)
    }

    /// Where one label's money went, by category and by month.
    pub fn label_breakdown(&self, id: i64) -> Result<Breakdown> {
        let mut categories: HashMap<String, i64> = HashMap::new();
        let mut months: BTreeMap<Month, i64> = BTreeMap::new();
        for r in self.labelled(Some(id))?.into_iter().filter(|r| !is_non_budget(&r.category)) {
            *categories.entry(r.category).or_default() += r.amount;
            if let Some(m) = Month::parse(&r.date[..7.min(r.date.len())]) {
                *months.entry(m).or_default() += r.amount;
            }
        }
        let mut categories: Vec<(String, i64)> = categories.into_iter().filter(|(_, c)| *c != 0).collect();
        categories.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        Ok(Breakdown { categories, months: months.into_iter().filter(|(_, c)| *c != 0).collect() })
    }
}

#[cfg(test)]
mod tests {
    use crate::db::{Db, NewTx};
    use crate::splits::Part;

    fn tx(id: &str, date: &str, category: &str, cents: i64) -> NewTx {
        NewTx {
            id: id.into(),
            source: "s".into(),
            account: "Card".into(),
            date: date.into(),
            payee: "P".into(),
            category: category.into(),
            memo: String::new(),
            amount_cents: cents,
            external_id: String::new(),
        }
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn trip() -> Db {
        let mut db = Db::open_in_memory().unwrap();
        db.replace_source(
            "s",
            &[
                tx("f1", "2026-03-12", "Travel:Flights", -180_000),
                tx("u1", "2026-03-14", "Family Assist:Uber", -1_200),
                tx("r1", "2026-03-20", "Food:Restaurants", -4_500),
                tx("f2", "2026-08-28", "Travel:Flights", -210_000),
                tx("u2", "2026-09-03", "Family Assist:Uber", -800),
                tx("pay", "2026-09-10", "Transfer", -50_000),
                tx("g1", "2026-09-12", "Food:Groceries", -9_000),
            ],
        )
        .unwrap();
        db
    }

    #[test]
    fn labels_nest_and_total_without_transfers() {
        let mut db = trip();
        let event = db.add_label("Mom 2026").unwrap();
        let first = db.add_label("Mom's emergency trip").unwrap();
        let last = db.add_label("  Mom's   final days ").unwrap();
        assert_eq!(db.add_label("mom 2026").unwrap(), event, "names are one ignoring case");
        db.set_label(&ids(&["f1", "u1", "r1"]), first, true).unwrap();
        db.set_label(&ids(&["f2", "u2", "pay"]), last, true).unwrap();
        db.set_label(&ids(&["f1", "u1", "r1", "f2", "u2", "pay"]), event, true).unwrap();
        assert_eq!(db.set_label(&ids(&["f1", "nope"]), event, true).unwrap(), 0, "already on, and an unknown row is skipped");

        let all = db.label_summaries().unwrap();
        let get = |id| all.iter().find(|s| s.id == id).unwrap();
        assert_eq!(get(last).name, "Mom's final days");
        assert_eq!((get(event).rows, get(event).total), (6, -396_500), "the transfer is a row but not money spent");
        assert_eq!(get(event).first.as_deref(), Some("2026-03-12"));
        assert_eq!(get(event).last.as_deref(), Some("2026-09-10"));
        assert_eq!((get(first).total, get(first).inside), (-185_700, Some(event)));
        assert_eq!(get(last).inside, Some(event));
        assert_eq!(get(event).inside, None);

        let b = db.label_breakdown(event).unwrap();
        assert_eq!(b.categories[0], ("Travel:Flights".to_string(), -390_000));
        assert_eq!(b.months.len(), 3, "Mar, Aug, Sep");

        db.rename_label(first, "Mom ICU trip").unwrap();
        assert!(db.rename_label(first, "MOM 2026").is_err(), "another label's name");
        db.set_label(&ids(&["r1"]), first, false).unwrap();
        assert_eq!(db.tx_labels().unwrap()["r1"], vec![event]);
        db.set_excluded_labels(&[event, first]).unwrap();
        assert_eq!(db.delete_label(first).unwrap(), 2);
        assert_eq!(db.excluded_labels().unwrap(), vec![event], "a deleted label is no longer left out");
        assert_eq!(db.labels().unwrap().len(), 2);
    }

    #[test]
    fn a_label_on_a_split_covers_its_parts() {
        let mut db = trip();
        let wedding = db.add_label("Wedding").unwrap();
        let parts = [
            Part { category: "Food:Restaurants".into(), memo: String::new(), amount_cents: -3_000 },
            Part { category: "Food:Groceries".into(), memo: String::new(), amount_cents: -6_000 },
        ];
        db.split_transaction("g1", &parts).unwrap();
        db.set_label(&ids(&["g1"]), wedding, true).unwrap();
        let s = db.label_summaries().unwrap().into_iter().find(|s| s.id == wedding).unwrap();
        assert_eq!((s.rows, s.total), (1, -9_000), "one row, the parts' money");
        assert_eq!(db.label_breakdown(wedding).unwrap().categories.len(), 2);
        // Re-importing the source keeps the labels.
        db.set_label(&ids(&["f1"]), wedding, true).unwrap();
        db.replace_source("s", &[tx("f1", "2026-03-12", "Travel:Flights", -180_000)]).unwrap();
        assert!(db.tx_labels().unwrap().contains_key("f1"));
    }

    #[test]
    fn excluded_labels_leave_the_budget() {
        let mut db = trip();
        let trip = db.add_label("Trip").unwrap();
        db.set_label(&ids(&["f2"]), trip, true).unwrap();
        let flights = db.categories().unwrap().into_iter().find(|c| c.name == "Travel:Flights").unwrap().id;
        let aug = crate::Month::new(2026, 8);
        assert_eq!(db.budget_data().unwrap().actual(aug, flights), -210_000);
        db.set_excluded_labels(&[trip]).unwrap();
        let data = db.budget_data().unwrap();
        assert_eq!(data.actual(aug, flights), 0);
        assert_eq!(data.actual(crate::Month::new(2026, 3), flights), -180_000, "unlabelled rows stay");
        assert_eq!(data.excluded, vec!["Trip".to_string()]);
    }
}
