//! YNAB4 budget folders (`<name>~<id>.ynab4`), read directly instead of a Register.csv export.
//!
//! Each device that ever opened the budget keeps a full snapshot (`Budget.yfull`) plus change
//! files (`*.ydiff`) in the active data folder. We take the snapshot with the most knowledge and
//! apply every change file written after it. Rows follow the Register.csv export, so categories
//! line up with earlier imports: one row per transaction, split transactions as one row per part
//! with a "(Split i/N)" memo, hidden categories under their original name.

use crate::{NewTx, TRANSFER, ids::OccurrenceCounter};
use anyhow::{Context, Result, bail};
use chrono::NaiveDate;
use serde_json::Value;
use std::{collections::HashMap, path::Path};

const SPLIT_ID: &str = "Category/__Split__";
const INCOME_NOW: &str = "Category/__ImmediateIncome__";
const INCOME_NEXT: &str = "Category/__DeferredIncome__";

/// Version vector, "A-30744,B-7654" -> {A: 30744, B: 7654}.
fn knowledge(s: &str) -> HashMap<String, u64> {
    s.split(',')
        .filter_map(|p| p.split_once('-'))
        .filter_map(|(k, v)| Some((k.trim().to_string(), v.trim().parse().ok()?)))
        .collect()
}

fn read_json(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn tombstone(v: &Value) -> bool {
    v.get("isTombstone").and_then(Value::as_bool).unwrap_or(false)
}

/// Snapshot plus later changes, keyed by entity id.
struct Budget {
    accounts: HashMap<String, Value>,
    payees: HashMap<String, Value>,
    categories: HashMap<String, Value>,
    masters: HashMap<String, String>,
    transactions: HashMap<String, Value>,
    /// Snapshot order, so derived IDs stay stable.
    order: Vec<String>,
}

fn load(dir: &Path) -> Result<Budget> {
    let meta = read_json(&dir.join("Budget.ymeta"))?;
    let data = dir.join(str_of(&meta, "relativeDataFolderName").context("Budget.ymeta has no data folder")?);
    let devices: Vec<_> = std::fs::read_dir(&data)
        .with_context(|| format!("reading {}", data.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();

    let mut best: Option<(u64, Value)> = None;
    for d in &devices {
        let f = d.join("Budget.yfull");
        if !f.exists() {
            continue;
        }
        let full = read_json(&f)?;
        let k = full.pointer("/fileMetaData/currentKnowledge").and_then(Value::as_str).unwrap_or("");
        let score: u64 = knowledge(k).values().sum();
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, full));
        }
    }
    let Some((_, full)) = best else { bail!("no Budget.yfull in {}", data.display()) };
    let known = knowledge(full.pointer("/fileMetaData/currentKnowledge").and_then(Value::as_str).unwrap_or(""));

    let mut b = Budget {
        accounts: HashMap::new(),
        payees: HashMap::new(),
        categories: HashMap::new(),
        masters: HashMap::new(),
        transactions: HashMap::new(),
        order: Vec::new(),
    };
    let ids = |v: &Value| str_of(v, "entityId").map(str::to_string);
    for a in full["accounts"].as_array().into_iter().flatten() {
        b.accounts.insert(ids(a).unwrap_or_default(), a.clone());
    }
    for p in full["payees"].as_array().into_iter().flatten() {
        b.payees.insert(ids(p).unwrap_or_default(), p.clone());
    }
    for m in full["masterCategories"].as_array().into_iter().flatten() {
        if let (Some(id), Some(name)) = (str_of(m, "entityId"), str_of(m, "name")) {
            b.masters.insert(id.to_string(), name.to_string());
        }
        for c in m["subCategories"].as_array().into_iter().flatten() {
            b.categories.insert(ids(c).unwrap_or_default(), c.clone());
        }
    }
    for t in full["transactions"].as_array().into_iter().flatten() {
        let id = ids(t).unwrap_or_default();
        b.order.push(id.clone());
        b.transactions.insert(id, t.clone());
    }

    // Change files the snapshot has not seen yet, oldest first.
    let mut diffs = Vec::new();
    for d in &devices {
        for e in std::fs::read_dir(d)?.filter_map(Result::ok) {
            if e.path().extension().is_some_and(|x| x == "ydiff") {
                let diff = read_json(&e.path())?;
                let end = knowledge(str_of(&diff, "endVersion").unwrap_or(""));
                if end.iter().any(|(k, v)| v > known.get(k).unwrap_or(&0)) {
                    let start: u64 = knowledge(str_of(&diff, "startVersion").unwrap_or("")).values().sum();
                    diffs.push((start, diff));
                }
            }
        }
    }
    diffs.sort_by_key(|(start, _)| *start);
    for (_, diff) in diffs {
        for item in diff["items"].as_array().into_iter().flatten() {
            let Some(id) = ids(item) else { continue };
            match str_of(item, "entityType") {
                Some("transaction") => {
                    if b.transactions.insert(id.clone(), item.clone()).is_none() {
                        b.order.push(id);
                    }
                }
                Some("account") => drop(b.accounts.insert(id, item.clone())),
                Some("payee") => drop(b.payees.insert(id, item.clone())),
                Some("category") => drop(b.categories.insert(id, item.clone())),
                _ => {}
            }
        }
    }
    Ok(b)
}

/// "Pre-YNAB Debt ` Visa ` MasterCategory/…" (a hidden category) -> "Pre-YNAB Debt:Visa".
fn category_name(master: &str, sub: &str) -> String {
    let parts: Vec<&str> = sub.split(" ` ").collect();
    if parts.len() == 3 { format!("{}:{}", parts[0].trim(), parts[1].trim()) } else { format!("{master}:{sub}") }
}

/// Reads a budget folder. `source` names it ("ynab4:My Budget"); rows after `until` are left out.
pub fn parse_budget(dir: &Path, source: &str, until: Option<NaiveDate>) -> Result<Vec<NewTx>> {
    let b = load(dir)?;
    let masters = &b.masters;
    let account = |id: Option<&str>| id.and_then(|i| b.accounts.get(i)).and_then(|a| str_of(a, "accountName")).unwrap_or("").to_string();
    let category = |id: Option<&str>, is_transfer: bool| -> String {
        match id {
            Some(INCOME_NOW) => "Income:Available this month".into(),
            Some(INCOME_NEXT) => "Income:Available next month".into(),
            Some(i) => b
                .categories
                .get(i)
                .map(|c| {
                    let master = str_of(c, "masterCategoryId").and_then(|m| masters.get(m)).map_or("", String::as_str);
                    category_name(master, str_of(c, "name").unwrap_or(""))
                })
                .unwrap_or_default(),
            None if is_transfer => TRANSFER.to_string(),
            None => String::new(),
        }
    };
    let cents = |v: &Value| (v.get("amount").and_then(Value::as_f64).unwrap_or(0.0) * 100.0).round() as i64;

    let mut counter = OccurrenceCounter::default();
    let mut out = Vec::new();
    for id in &b.order {
        let t = &b.transactions[id];
        if tombstone(t) {
            continue;
        }
        let date = str_of(t, "date").context("transaction without a date")?;
        let day = NaiveDate::parse_from_str(date, "%Y-%m-%d").with_context(|| format!("bad date {date:?}"))?;
        if until.is_some_and(|u| day > u) {
            continue;
        }
        let acct = account(str_of(t, "accountId"));
        let payee = str_of(t, "payeeId").and_then(|p| b.payees.get(p)).and_then(|p| str_of(p, "name")).unwrap_or("").to_string();
        let memo = str_of(t, "memo").unwrap_or("").trim().to_string();
        let transfer = t.get("transferTransactionId").is_some_and(|v| !v.is_null()) || payee.starts_with("Transfer :");
        let parts: Vec<&Value> =
            t["subTransactions"].as_array().into_iter().flatten().filter(|s| !tombstone(s)).collect();
        if str_of(t, "categoryId") == Some(SPLIT_ID) && !parts.is_empty() {
            let n = parts.len();
            for (i, s) in parts.iter().enumerate() {
                let s_transfer = s.get("transferTransactionId").is_some_and(|v| !v.is_null());
                let s_payee = if s_transfer {
                    format!("Transfer : {}", account(str_of(s, "targetAccountId")))
                } else {
                    payee.clone()
                };
                let s_memo = str_of(s, "memo").map(str::trim).filter(|m| !m.is_empty()).unwrap_or(&memo);
                out.push(NewTx {
                    id: counter.derived_id(source, &[str_of(s, "entityId").unwrap_or(id)]),
                    source: source.to_string(),
                    account: acct.clone(),
                    date: date.to_string(),
                    payee: s_payee,
                    category: category(str_of(s, "categoryId"), s_transfer),
                    memo: format!("(Split {}/{n}) {s_memo}", i + 1).trim_end().to_string(),
                    amount_cents: cents(s),
                    external_id: String::new(),
                });
            }
        } else {
            out.push(NewTx {
                id: counter.derived_id(source, &[id]),
                source: source.to_string(),
                account: acct,
                date: date.to_string(),
                payee,
                category: category(str_of(t, "categoryId"), transfer),
                memo,
                amount_cents: cents(t),
                external_id: String::new(),
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A tiny budget folder: one device snapshot and one later change file.
    fn budget(dir: &Path) {
        std::fs::write(dir.join("Budget.ymeta"), json!({"relativeDataFolderName": "data1~X"}).to_string()).unwrap();
        let dev = dir.join("data1~X").join("DEV-A");
        std::fs::create_dir_all(&dev).unwrap();
        let full = json!({
            "fileMetaData": {"currentKnowledge": "A-10"},
            "accounts": [{"entityId": "acc1", "accountName": "Maple Chequing"}, {"entityId": "acc2", "accountName": "Maple Savings"}],
            "payees": [{"entityId": "p1", "name": "Loblaws"}, {"entityId": "Payee/Transfer:acc2", "name": "Transfer : Maple Savings"}],
            "masterCategories": [
                {"entityId": "m1", "name": "Everyday Expenses", "subCategories": [{"entityId": "c1", "name": "Groceries", "masterCategoryId": "m1"}]},
                {"entityId": "mh", "name": "Hidden Categories", "subCategories": [{"entityId": "c2", "name": "Pre-YNAB Debt ` Visa ` MasterCategory/__PreYNABDebtMaster__", "masterCategoryId": "mh"}]}
            ],
            "transactions": [
                {"entityId": "t1", "accountId": "acc1", "date": "2023-05-01", "amount": -12.34, "payeeId": "p1", "categoryId": "c1", "memo": "milk"},
                {"entityId": "t2", "accountId": "acc1", "date": "2023-05-02", "amount": 100.0, "categoryId": "Category/__ImmediateIncome__"},
                {"entityId": "t3", "accountId": "acc1", "date": "2023-05-03", "amount": -50.0, "payeeId": "Payee/Transfer:acc2", "categoryId": null, "transferTransactionId": "t4"},
                {"entityId": "t5", "accountId": "acc1", "date": "2023-05-04", "amount": -30.0, "payeeId": "p1", "categoryId": "Category/__Split__", "memo": "big shop",
                 "subTransactions": [{"entityId": "s1", "amount": -20.0, "categoryId": "c1"}, {"entityId": "s2", "amount": -10.0, "categoryId": "c2", "memo": "old debt"}, {"entityId": "s3", "amount": -5.0, "categoryId": "c1", "isTombstone": true}]},
                {"entityId": "t6", "accountId": "acc1", "date": "2023-05-05", "amount": -1.0, "categoryId": "c1", "isTombstone": true},
                {"entityId": "t7", "accountId": "acc1", "date": "2023-06-01", "amount": -9.0, "categoryId": "c1"}
            ]
        });
        std::fs::write(dev.join("Budget.yfull"), full.to_string()).unwrap();
        let diff = json!({"startVersion": "A-10", "endVersion": "A-12", "items": [
            {"entityType": "transaction", "entityId": "t1", "accountId": "acc1", "date": "2023-05-01", "amount": -13.34, "payeeId": "p1", "categoryId": "c1", "memo": "milk"},
            {"entityType": "transaction", "entityId": "t8", "accountId": "acc1", "date": "2023-05-06", "amount": -2.0, "categoryId": "c1"}
        ]});
        std::fs::write(dev.join("A-10_A-12.ydiff"), diff.to_string()).unwrap();
        // Already part of the snapshot: must be ignored.
        let old = json!({"startVersion": "A-1", "endVersion": "A-2", "items": [
            {"entityType": "transaction", "entityId": "t1", "accountId": "acc1", "date": "2023-05-01", "amount": -999.0, "categoryId": "c1"}
        ]});
        std::fs::write(dev.join("A-1_A-2.ydiff"), old.to_string()).unwrap();
    }

    #[test]
    fn reads_snapshot_changes_splits_and_special_categories() {
        let dir = std::env::temp_dir().join(format!("ledgerly-ynab4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        budget(&dir);
        let rows = parse_budget(&dir, "ynab4:Test", NaiveDate::from_ymd_opt(2023, 5, 31)).unwrap();
        let view: Vec<(&str, &str, &str, &str, i64)> =
            rows.iter().map(|r| (r.date.as_str(), r.payee.as_str(), r.category.as_str(), r.memo.as_str(), r.amount_cents)).collect();
        assert_eq!(view, vec![
            ("2023-05-01", "Loblaws", "Everyday Expenses:Groceries", "milk", -1334),
            ("2023-05-02", "", "Income:Available this month", "", 10000),
            ("2023-05-03", "Transfer : Maple Savings", "Transfer", "", -5000),
            ("2023-05-04", "Loblaws", "Everyday Expenses:Groceries", "(Split 1/2) big shop", -2000),
            ("2023-05-04", "Loblaws", "Pre-YNAB Debt:Visa", "(Split 2/2) old debt", -1000),
            ("2023-05-06", "", "Everyday Expenses:Groceries", "", -200),
        ]);
        assert!(rows.iter().all(|r| r.account == "Maple Chequing" && r.source == "ynab4:Test"));
        let again = parse_budget(&dir, "ynab4:Test", NaiveDate::from_ymd_opt(2023, 5, 31)).unwrap();
        assert_eq!(rows.iter().map(|r| &r.id).collect::<Vec<_>>(), again.iter().map(|r| &r.id).collect::<Vec<_>>(), "IDs are stable");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hidden_category_names_drop_the_id() {
        assert_eq!(category_name("Hidden Categories", "Hidden ` Non-budget ` FF4C"), "Hidden:Non-budget");
        assert_eq!(category_name("Variable", "Allowance Jordan"), "Variable:Allowance Jordan");
    }
}
