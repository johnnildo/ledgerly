//! Splitwise: the groups shared with someone become accounts (their balance is what Splitwise
//! says is owed either way), its expenses become transactions with their Splitwise id, and a
//! transaction can be split with a group from Ledgerly.
//!
//! Amounts follow Splitwise's own sign for the user: positive when you lent (the other person
//! owes you), negative when they lent you. The user is the key's owner, unless Settings says the
//! books are someone else's in the group (`splitwise_books_of`: a key shared in a household). Settle-ups come in as transfers named by
//! `PaymentLabels` ("Payment sent" when you paid, "Payment received" when they did, unless set
//! otherwise in Settings).

use crate::db::{Db, NewTx, TRANSFER};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, NaiveDate};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use std::collections::HashMap;

pub const SOURCE: &str = "splitwise";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub id: i64,
    pub name: String,
    /// Every member: (user id, first name).
    pub members: Vec<(i64, String)>,
}

impl Group {
    pub fn has(&self, user: i64) -> bool {
        self.members.iter().any(|(id, _)| *id == user)
    }

    /// Everyone but `user`.
    pub fn others(&self, user: i64) -> Vec<(i64, String)> {
        self.members.iter().filter(|(id, _)| *id != user).cloned().collect()
    }
}

/// One expense as it concerns the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub group_id: i64,
    pub date: NaiveDate,
    pub payee: String,
    pub amount_cents: i64,
    pub payment: bool,
    pub deleted: bool,
}

/// What Ledgerly reaches Splitwise through: the real API, or a stand-in in the headless check.
pub trait Api {
    fn current_user(&self) -> Result<i64>;
    fn groups(&self) -> Result<Vec<Group>>;
    /// Every expense of the group dated on or after `since` (all of them for None), deleted ones
    /// included.
    fn expenses(&self, group_id: i64, since: Option<NaiveDate>) -> Result<Vec<Value>>;
    /// Creates an expense; returns it as Splitwise stores it.
    fn create(&self, new: &NewExpense) -> Result<Value>;
}

/// An expense to create: `payer` paid `cost`; `their_share` is what the `others` owe them,
/// divided evenly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewExpense {
    pub group_id: i64,
    pub description: String,
    pub cost_cents: i64,
    pub their_share_cents: i64,
    pub date: NaiveDate,
    pub payer: i64,
    pub others: Vec<i64>,
}

fn cents(v: &Value) -> i64 {
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return 0,
    };
    crate::money::parse_cents(&s).unwrap_or(0)
}

fn money(c: i64) -> String {
    format!("{}.{:02}", c / 100, c % 100)
}

pub fn parse_groups(v: &Value) -> Vec<Group> {
    v["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|g| g["id"].as_i64().is_some_and(|id| id != 0))
        .map(|g| Group {
            id: g["id"].as_i64().unwrap_or(0),
            name: g["name"].as_str().unwrap_or("").to_string(),
            members: g["members"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| Some((m["id"].as_i64()?, m["first_name"].as_str().unwrap_or("").to_string())))
                .collect(),
        })
        .collect()
}

/// What a settle-up is called in Ledgerly, one way and the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentLabels {
    /// You paid them (a positive amount).
    pub sent: String,
    /// They paid you (a negative amount).
    pub received: String,
}

impl Default for PaymentLabels {
    fn default() -> Self {
        Self { sent: "Payment sent".into(), received: "Payment received".into() }
    }
}

const SENT_KEY: &str = "splitwise.payment_sent";
const RECEIVED_KEY: &str = "splitwise.payment_received";
/// "<user id>\t<first name>"; absent when the books are the key owner's.
const BOOKS_KEY: &str = "splitwise.books_of";
/// The Splitwise user id last picked as "Paid by" in the Split dialog.
const PAYER_KEY: &str = "splitwise.last_payer";

/// An expense as it concerns user `me`; None when they are not in it.
pub fn entry(e: &Value, me: i64, labels: &PaymentLabels) -> Option<Entry> {
    let mine = e["users"].as_array()?.iter().find(|u| u["user_id"].as_i64() == Some(me))?;
    let amount_cents = cents(&mine["net_balance"]);
    let payment = e["payment"].as_bool().unwrap_or(false);
    // Splitwise dates are UTC instants: the day is the local one, or an evening entry reads as
    // the next day.
    let date = DateTime::parse_from_rfc3339(e["date"].as_str()?).ok()?.with_timezone(&Local).date_naive();
    Some(Entry {
        id: e["id"].as_i64().map(|i| i.to_string()).or_else(|| e["id"].as_str().map(String::from))?,
        group_id: e["group_id"].as_i64().unwrap_or(0),
        date,
        payee: if payment {
            if amount_cents > 0 { labels.sent.clone() } else { labels.received.clone() }
        } else {
            e["description"].as_str().unwrap_or("").trim().to_string()
        },
        amount_cents,
        payment,
        deleted: !e["deleted_at"].is_null(),
    })
}

/// What an import would do to one shared account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub new: Vec<Entry>,
    /// Already imported, changed in Splitwise since: (entry, old amount).
    pub changed: Vec<(Entry, i64)>,
    /// Imported earlier, deleted in Splitwise since.
    pub deleted: Vec<Entry>,
    pub unchanged: usize,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.new.is_empty() && self.changed.is_empty() && self.deleted.is_empty()
    }
}

/// Compares Splitwise's entries with what `account` holds: `have` maps a Splitwise id to the
/// stored (amount, date, payee). Only a new amount counts as a change: the date and text are the
/// user's to edit in Ledgerly (a purchase entered in Splitwise days later gets its real date).
pub fn plan(entries: &[Entry], have: &HashMap<String, (i64, String, String)>) -> Plan {
    let mut p = Plan::default();
    for e in entries {
        match (have.get(&e.id), e.deleted) {
            (Some(_), true) => p.deleted.push(e.clone()),
            (None, true) => {}
            (None, false) => p.new.push(e.clone()),
            (Some((amount, _, _)), false) => {
                if *amount != e.amount_cents {
                    p.changed.push((e.clone(), *amount));
                } else {
                    p.unchanged += 1;
                }
            }
        }
    }
    p
}

/// The real Splitwise API (a personal API key).
pub struct Http {
    token: String,
}

const BASE: &str = "https://secure.splitwise.com/api/v3.0/";
// Splitwise's firewall refuses requests without a User-Agent.
const AGENT: &str = "ledgerly/0.1";

impl Http {
    pub fn new(token: &str) -> Self {
        Self { token: token.trim().to_string() }
    }

    fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        let mut req = ureq::get(&format!("{BASE}{path}")).header("Authorization", &format!("Bearer {}", self.token)).header("User-Agent", AGENT);
        for (k, v) in query {
            req = req.query(k, v);
        }
        let mut resp = req.call().with_context(|| format!("Splitwise {path}"))?;
        Ok(resp.body_mut().read_json()?)
    }
}

impl Api for Http {
    fn current_user(&self) -> Result<i64> {
        self.get("get_current_user", &[])?["user"]["id"].as_i64().context("Splitwise did not say who you are: is the API key right?")
    }

    fn groups(&self) -> Result<Vec<Group>> {
        Ok(parse_groups(&self.get("get_groups", &[])?))
    }

    fn expenses(&self, group_id: i64, since: Option<NaiveDate>) -> Result<Vec<Value>> {
        let (mut out, mut offset) = (Vec::new(), 0);
        loop {
            let mut query = vec![("group_id", group_id.to_string()), ("limit", "100".into()), ("offset", offset.to_string())];
            if let Some(since) = since {
                query.push(("dated_after", format!("{since}T00:00:00Z")));
            }
            let page = self.get("get_expenses", &query)?;
            let items = page["expenses"].as_array().cloned().unwrap_or_default();
            let n = items.len();
            out.extend(items);
            if n < 100 {
                return Ok(out);
            }
            offset += n;
        }
    }

    fn create(&self, new: &NewExpense) -> Result<Value> {
        let form = expense_form(new);
        let mut resp = ureq::post(&format!("{BASE}create_expense"))
            .header("Authorization", &format!("Bearer {}", self.token))
            .header("User-Agent", AGENT)
            .send_form(form.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .context("Splitwise create_expense")?;
        let v: Value = resp.body_mut().read_json()?;
        if let Some(errors) = v["errors"].as_object().filter(|e| !e.is_empty()) {
            bail!("Splitwise refused the expense: {}", Value::Object(errors.clone()));
        }
        v["expenses"].get(0).cloned().context("Splitwise did not return the expense")
    }
}

/// The form Splitwise's create_expense takes: the payer paid it all; their share is the rest
/// after the others', which is divided evenly among them.
pub fn expense_form(new: &NewExpense) -> Vec<(String, String)> {
    let mut f = vec![
        ("cost".to_string(), money(new.cost_cents)),
        ("description".into(), new.description.clone()),
        ("date".into(), format!("{}T12:00:00Z", new.date)),
        ("group_id".into(), new.group_id.to_string()),
        ("currency_code".into(), "CAD".into()),
        ("users__0__user_id".into(), new.payer.to_string()),
        ("users__0__paid_share".into(), money(new.cost_cents)),
        ("users__0__owed_share".into(), money(new.cost_cents - new.their_share_cents)),
    ];
    let n = new.others.len().max(1) as i64;
    for (i, other) in new.others.iter().enumerate() {
        // The odd cents go to the first.
        let share = new.their_share_cents / n + if (i as i64) < new.their_share_cents % n { 1 } else { 0 };
        f.push((format!("users__{}__user_id", i + 1), other.to_string()));
        f.push((format!("users__{}__paid_share", i + 1), "0.00".into()));
        f.push((format!("users__{}__owed_share", i + 1), money(share)));
    }
    f
}

/// A group mapped to an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupLink {
    pub group_id: i64,
    pub name: String,
    pub account: String,
    pub import: bool,
}

impl Db {
    /// The settle-up names in use: from Settings, else the defaults.
    pub fn payment_labels(&self) -> Result<PaymentLabels> {
        let d = PaymentLabels::default();
        Ok(PaymentLabels { sent: self.setting(SENT_KEY)?.unwrap_or(d.sent), received: self.setting(RECEIVED_KEY)?.unwrap_or(d.received) })
    }

    /// Whose books these are when the key is someone else's: (Splitwise user id, first name).
    /// None: the key owner's.
    pub fn splitwise_books_of(&self) -> Result<Option<(i64, String)>> {
        Ok(self.setting(BOOKS_KEY)?.and_then(|v| {
            let (id, name) = v.split_once('\t')?;
            Some((id.parse().ok()?, name.to_string()))
        }))
    }

    /// Saves whose books these are. A change forgets the last payer, so the Split dialog starts
    /// on the new person.
    pub fn set_splitwise_books_of(&self, who: Option<(i64, &str)>) -> Result<()> {
        if self.splitwise_books_of()?.map(|(id, _)| id) != who.map(|(id, _)| id) {
            self.set_splitwise_last_payer(None)?;
        }
        match who {
            Some((id, name)) => self.set_setting(BOOKS_KEY, &format!("{id}\t{}", name.trim())),
            None => {
                self.conn.execute("DELETE FROM settings WHERE key = ?1", params![BOOKS_KEY])?;
                Ok(())
            }
        }
    }

    /// Who was last picked as "Paid by" when splitting.
    pub fn splitwise_last_payer(&self) -> Result<Option<i64>> {
        Ok(self.setting(PAYER_KEY)?.and_then(|v| v.parse().ok()))
    }

    pub fn set_splitwise_last_payer(&self, payer: Option<i64>) -> Result<()> {
        match payer {
            Some(id) => self.set_setting(PAYER_KEY, &id.to_string()),
            None => {
                self.conn.execute("DELETE FROM settings WHERE key = ?1", params![PAYER_KEY])?;
                Ok(())
            }
        }
    }

    pub fn set_payment_labels(&self, labels: &PaymentLabels) -> Result<()> {
        self.set_setting(SENT_KEY, labels.sent.trim())?;
        self.set_setting(RECEIVED_KEY, labels.received.trim())
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT value FROM settings WHERE key = ?1", params![key], |r| r.get(0)).optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn splitwise_groups(&self) -> Result<Vec<GroupLink>> {
        let mut stmt = self.conn.prepare(
            "SELECT g.group_id, g.name, COALESCE(a.name, ''), g.import FROM splitwise_groups g
             LEFT JOIN accounts a ON a.id = g.account_id ORDER BY g.name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |r| Ok(GroupLink { group_id: r.get(0)?, name: r.get(1)?, account: r.get(2)?, import: r.get(3)? }))?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    /// Records a group and the account it goes to ("" for none; a new account is created when the
    /// name is not one yet).
    pub fn set_splitwise_group(&self, group_id: i64, name: &str, account: &str, import: bool) -> Result<()> {
        let account_id = if account.trim().is_empty() {
            None
        } else {
            match self.find_account(account) {
                Ok(id) => Some(id),
                Err(_) => {
                    self.conn.execute("INSERT INTO accounts (name) VALUES (?1)", params![account.trim()])?;
                    Some(self.conn.last_insert_rowid())
                }
            }
        };
        self.conn.execute(
            "INSERT INTO splitwise_groups (group_id, name, account_id, import) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (group_id) DO UPDATE SET name = excluded.name, account_id = excluded.account_id, import = excluded.import",
            params![group_id, name, account_id, import],
        )?;
        Ok(())
    }

    /// Notes where a split came from on its row in the shared account.
    pub fn set_splitwise_memo(&self, account: &str, splitwise_id: &str, memo: &str) -> Result<()> {
        let id = self.find_account(account)?;
        self.conn.execute("UPDATE transactions SET memo = ?3 WHERE account_id = ?1 AND external_id = ?2", params![id, splitwise_id, memo])?;
        Ok(())
    }

    /// What `account` holds from Splitwise: id -> (amount, date, payee).
    pub fn splitwise_rows(&self, account: &str) -> Result<HashMap<String, (i64, String, String)>> {
        let id = self.find_account(account)?;
        let mut stmt = self.conn.prepare("SELECT external_id, amount_cents, date, payee FROM transactions WHERE account_id = ?1 AND external_id <> ''")?;
        let rows = stmt.query_map(params![id], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }

    /// Applies an import plan to `account`: adds the new entries (settle-ups as Transfer),
    /// updates the amount of changed ones (their date, text and category stay), removes deleted
    /// ones. Returns the counts.
    pub fn apply_splitwise(&mut self, account: &str, p: &Plan, categories: &HashMap<String, String>) -> Result<(usize, usize, usize)> {
        let account_id = self.find_account(account)?;
        let new: Vec<NewTx> = p
            .new
            .iter()
            .map(|e| NewTx {
                id: format!("splitwise:{}", e.id),
                source: SOURCE.into(),
                account: account.to_string(),
                date: e.date.format("%Y-%m-%d").to_string(),
                payee: e.payee.clone(),
                category: if e.payment { TRANSFER.into() } else { categories.get(&e.id).cloned().unwrap_or_default() },
                memo: String::new(),
                amount_cents: e.amount_cents,
                external_id: e.id.clone(),
            })
            .collect();
        let added = self.import_new(&new)?;
        let t = self.conn.transaction()?;
        let mut changed = 0;
        for (e, _) in &p.changed {
            // A split no longer adds up to the new amount: it is taken apart, to be split again.
            let parts = t.execute(
                "DELETE FROM transactions WHERE split_of IN (SELECT id FROM transactions WHERE account_id = ?1 AND external_id = ?2)",
                params![account_id, e.id],
            )?;
            if parts > 0 {
                t.execute("UPDATE transactions SET category_id = NULL WHERE account_id = ?1 AND external_id = ?2", params![account_id, e.id])?;
            }
            changed += t.execute(
                "UPDATE transactions SET amount_cents = ?3 WHERE account_id = ?1 AND external_id = ?2",
                params![account_id, e.id, e.amount_cents],
            )?;
        }
        let mut deleted = 0;
        for e in &p.deleted {
            t.execute(
                "DELETE FROM transactions WHERE split_of IN (SELECT id FROM transactions WHERE account_id = ?1 AND external_id = ?2)",
                params![account_id, e.id],
            )?;
            deleted +=t.execute("DELETE FROM transactions WHERE account_id = ?1 AND external_id = ?2", params![account_id, e.id])?;
        }
        t.commit()?;
        Ok((added, changed, deleted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn expense(id: i64, date: &str, desc: &str, me_net: &str, payment: bool, deleted: bool) -> Value {
        json!({
            "id": id, "group_id": 7, "date": date, "description": desc, "payment": payment,
            "deleted_at": if deleted { json!("2026-11-02T10:00:00Z") } else { Value::Null },
            "users": [{"user_id": 1, "net_balance": me_net}, {"user_id": 2, "net_balance": "0.0"}]
        })
    }

    #[test]
    fn entries_follow_the_users_own_balance() {
        let labels = PaymentLabels::default();
        let e = entry(&expense(10, "2026-11-01T15:00:00Z", " Costco ", "41.20", false, false), 1, &labels).unwrap();
        assert_eq!((e.id.as_str(), e.payee.as_str(), e.amount_cents, e.payment, e.deleted), ("10", "Costco", 4_120, false, false));
        let paid = entry(&expense(11, "2026-11-01T15:00:00Z", "Payment", "-750.00", true, false), 1, &labels).unwrap();
        assert_eq!((paid.payee.as_str(), paid.amount_cents), ("Payment received", -75_000));
        let own = PaymentLabels { sent: "Paid".into(), received: "Got paid".into() };
        assert_eq!(entry(&expense(13, "2026-11-01T15:00:00Z", "Payment", "12.00", true, false), 1, &own).unwrap().payee, "Paid");
        assert!(entry(&expense(12, "2026-11-01T15:00:00Z", "x", "1", false, false), 99, &labels).is_none(), "not in it");
        let groups = parse_groups(&json!({"groups": [{"id": 0, "name": "Non-group"}, {"id": 7, "name": "Casey & Jordan", "members": [{"id": 1, "first_name": "Jordan"}, {"id": 2, "first_name": "Casey"}]}]}));
        assert_eq!(groups, [Group { id: 7, name: "Casey & Jordan".into(), members: vec![(1, "Jordan".into()), (2, "Casey".into())] }]);
        assert_eq!(groups[0].others(2), [(1, "Jordan".to_string())]);
        assert!(groups[0].has(1) && !groups[0].has(3));
        // The same expense from the other member's side.
        assert_eq!(entry(&expense(14, "2026-11-01T15:00:00Z", "Costco", "41.20", false, false), 2, &labels).unwrap().amount_cents, 0);
    }

    #[test]
    fn books_of_someone_else_round_trip() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.splitwise_books_of().unwrap(), None);
        db.set_splitwise_books_of(Some((42, " Casey "))).unwrap();
        assert_eq!(db.splitwise_books_of().unwrap(), Some((42, "Casey".into())));
        db.set_splitwise_books_of(None).unwrap();
        assert_eq!(db.splitwise_books_of().unwrap(), None);
    }

    #[test]
    fn plans_new_changed_and_deleted() {
        let d = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        let e = |id: &str, cents: i64, deleted: bool| Entry { id: id.into(), group_id: 7, date: d("2026-11-01"), payee: "P".into(), amount_cents: cents, payment: false, deleted };
        let have = HashMap::from([
            ("1".to_string(), (100, "2026-11-01".to_string(), "P".to_string())),
            ("2".to_string(), (200, "2026-11-01".to_string(), "P".to_string())),
            ("3".to_string(), (300, "2026-11-01".to_string(), "P".to_string())),
            // Dated and named differently in Ledgerly: the user's edits, not a change.
            ("6".to_string(), (600, "2026-10-28".to_string(), "Costco 28-Oct".to_string())),
        ]);
        let p = plan(&[e("1", 100, false), e("2", 250, false), e("3", 300, true), e("4", 400, false), e("5", 500, true), e("6", 600, false)], &have);
        assert_eq!((p.unchanged, p.new.len(), p.changed.len(), p.deleted.len()), (2, 1, 1, 1));
        assert_eq!(p.changed[0].1, 200);
    }

    #[test]
    fn expense_form_splits_the_rest_evenly() {
        let new = NewExpense {
            group_id: 7, description: "Costco".into(), cost_cents: 10_001, their_share_cents: 5_001,
            date: NaiveDate::from_ymd_opt(2026, 11, 18).unwrap(), payer: 1, others: vec![2],
        };
        let f: HashMap<String, String> = expense_form(&new).into_iter().collect();
        assert_eq!((f["cost"].as_str(), f["users__0__owed_share"].as_str(), f["users__1__owed_share"].as_str()), ("100.01", "50.00", "50.01"));
        assert_eq!(f["date"], "2026-11-18T12:00:00Z");
        let three = NewExpense { others: vec![2, 3], their_share_cents: 101, ..new.clone() };
        let f: HashMap<String, String> = expense_form(&three).into_iter().collect();
        assert_eq!((f["users__1__owed_share"].as_str(), f["users__2__owed_share"].as_str()), ("0.51", "0.50"));
        // Someone else paid: they come first, and the user owes their share.
        let theirs = NewExpense { payer: 2, others: vec![1], their_share_cents: 4_000, ..new };
        let f: HashMap<String, String> = expense_form(&theirs).into_iter().collect();
        assert_eq!((f["users__0__user_id"].as_str(), f["users__0__paid_share"].as_str(), f["users__0__owed_share"].as_str()), ("2", "100.01", "60.01"));
        assert_eq!((f["users__1__user_id"].as_str(), f["users__1__paid_share"].as_str(), f["users__1__owed_share"].as_str()), ("1", "0.00", "40.00"));
    }

    #[test]
    fn the_last_payer_is_kept_until_the_books_change_hands() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.splitwise_last_payer().unwrap(), None);
        db.set_splitwise_last_payer(Some(2)).unwrap();
        db.set_splitwise_books_of(None).unwrap();
        assert_eq!(db.splitwise_last_payer().unwrap(), Some(2), "saving the same person keeps it");
        db.set_splitwise_books_of(Some((2, "Casey"))).unwrap();
        assert_eq!(db.splitwise_last_payer().unwrap(), None, "someone else's books start from them");
    }

    #[test]
    fn groups_and_applying_a_plan() {
        let mut db = Db::open_in_memory().unwrap();
        db.set_splitwise_group(7, "Casey & Jordan", "Casey", true).unwrap();
        assert_eq!(db.splitwise_groups().unwrap()[0].account, "Casey", "the account is created");
        let d = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        let e = |id: &str, cents: i64, payment: bool| Entry { id: id.into(), group_id: 7, date: d, payee: "Costco".into(), amount_cents: cents, payment, deleted: false };
        let first = Plan { new: vec![e("1", 4_120, false), e("2", -10_000, true)], ..Default::default() };
        let cats = HashMap::from([("1".to_string(), "Food:Groceries".to_string())]);
        assert_eq!(db.apply_splitwise("Casey", &first, &cats).unwrap(), (2, 0, 0));
        let rows = db.all_transactions().unwrap();
        assert!(rows.iter().any(|t| t.amount_cents == 4_120 && t.category == "Food:Groceries"));
        assert!(rows.iter().any(|t| t.amount_cents == -10_000 && t.category == TRANSFER));
        let again = plan(&[Entry { amount_cents: 5_000, ..e("1", 0, false) }, Entry { deleted: true, ..e("2", -10_000, true) }], &db.splitwise_rows("Casey").unwrap());
        assert_eq!(db.apply_splitwise("Casey", &again, &HashMap::new()).unwrap(), (0, 1, 1));
        let rows = db.all_transactions().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].amount_cents, rows[0].category.as_str()), (5_000, "Food:Groceries"), "the category stays");
        db.set_setting("splitwise.since", "2026-06-09").unwrap();
        assert_eq!(db.setting("splitwise.since").unwrap().as_deref(), Some("2026-06-09"));
    }
}
