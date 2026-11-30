//! Reports. Net worth: every account's month-end balance, summed by the group the account is in
//! (Liquid, Investments, RESP), as a spreadsheet's net worth tab would. Split parents
//! are left out, as in balances everywhere else. An account can be left out of the report
//! altogether (`counted` false).

use crate::budget::Month;
use crate::db::{Db, SPLIT, Tx};
use anyhow::{Result, bail};
use chrono::NaiveDate;
use rusqlite::params;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorthGroup {
    /// Bank accounts, cards, lines of credit, money owed either way.
    Liquid,
    /// RRSPs, TFSAs, funds: saved for later.
    Investments,
    /// Education savings.
    Resp,
}

impl WorthGroup {
    pub const ALL: [WorthGroup; 3] = [WorthGroup::Liquid, WorthGroup::Investments, WorthGroup::Resp];

    pub fn key(self) -> &'static str {
        match self {
            WorthGroup::Liquid => "liquid",
            WorthGroup::Investments => "investments",
            WorthGroup::Resp => "resp",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            WorthGroup::Liquid => "Liquid",
            WorthGroup::Investments => "Investments",
            WorthGroup::Resp => "RESP",
        }
    }

    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|g| g.key() == key)
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

/// An account as the report sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorthAccount {
    pub name: String,
    pub group: WorthGroup,
    pub archived: bool,
    pub counted: bool,
}

/// One account over the report's months.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSeries {
    pub account: WorthAccount,
    /// Money in minus money out, per month.
    pub flow: Vec<i64>,
    /// Balance at the end of each month (everything before the first month included).
    pub eom: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetWorth {
    pub months: Vec<Month>,
    pub accounts: Vec<AccountSeries>,
}

impl NetWorth {
    fn counted(&self, group: WorthGroup) -> impl Iterator<Item = &AccountSeries> {
        self.accounts.iter().filter(move |a| a.account.group == group && a.account.counted)
    }

    /// The group's month-end balance, counted accounts only.
    pub fn eom(&self, group: WorthGroup, i: usize) -> i64 {
        self.counted(group).map(|a| a.eom[i]).sum()
    }

    pub fn flow(&self, group: WorthGroup, i: usize) -> i64 {
        self.counted(group).map(|a| a.flow[i]).sum()
    }

    /// The total of the groups switched on (indexed like `WorthGroup::ALL`).
    pub fn total(&self, i: usize, on: [bool; 3]) -> i64 {
        WorthGroup::ALL.into_iter().filter(|g| on[g.index()]).map(|g| self.eom(g, i)).sum()
    }

    pub fn total_flow(&self, i: usize, on: [bool; 3]) -> i64 {
        WorthGroup::ALL.into_iter().filter(|g| on[g.index()]).map(|g| self.flow(g, i)).sum()
    }
}

/// The month of the oldest transaction.
pub fn first_month(txs: &[Tx]) -> Option<Month> {
    txs.iter().filter_map(|t| NaiveDate::parse_from_str(&t.date, "%Y-%m-%d").ok()).min().map(Month::of)
}

/// Month-end balances from `from` to `to` (both included) for `accounts`; transactions in other
/// accounts are ignored.
pub fn net_worth(txs: &[Tx], accounts: &[WorthAccount], from: Month, to: Month) -> NetWorth {
    let mut months = Vec::new();
    let mut m = from;
    while m <= to {
        months.push(m);
        m = m.add(1);
    }
    let n = months.len();
    let index: HashMap<String, usize> = accounts.iter().enumerate().map(|(i, a)| (a.name.to_lowercase(), i)).collect();
    let mut opening = vec![0i64; accounts.len()];
    let mut flow = vec![vec![0i64; n]; accounts.len()];
    for t in txs {
        if t.category.eq_ignore_ascii_case(SPLIT) {
            continue;
        }
        let Some(&a) = index.get(&t.account.to_lowercase()) else { continue };
        let Ok(date) = NaiveDate::parse_from_str(&t.date, "%Y-%m-%d") else { continue };
        let month = Month::of(date);
        if month < from {
            opening[a] += t.amount_cents;
        } else if month <= to {
            let i = (month.year - from.year) * 12 + month.month as i32 - from.month as i32;
            flow[a][i as usize] += t.amount_cents;
        }
    }
    let accounts = accounts
        .iter()
        .enumerate()
        .map(|(a, account)| {
            let mut balance = opening[a];
            let eom = flow[a]
                .iter()
                .map(|f| {
                    balance += f;
                    balance
                })
                .collect();
            AccountSeries { account: account.clone(), flow: flow[a].clone(), eom }
        })
        .collect();
    NetWorth { months, accounts }
}

impl Db {
    /// Every account with its group, by name.
    pub fn worth_accounts(&self) -> Result<Vec<WorthAccount>> {
        let mut stmt = self.conn.prepare("SELECT name, worth_group, archived, worth_counted FROM accounts ORDER BY name COLLATE NOCASE")?;
        let rows = stmt.query_map([], |r| {
            Ok(WorthAccount {
                name: r.get(0)?,
                group: WorthGroup::parse(&r.get::<_, String>(1)?).unwrap_or(WorthGroup::Liquid),
                archived: r.get(2)?,
                counted: r.get(3)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    pub fn set_worth_group(&self, account: &str, group: WorthGroup) -> Result<()> {
        self.update_account(account, "UPDATE accounts SET worth_group = ?2 WHERE name = ?1", group.key())
    }

    pub fn set_worth_counted(&self, account: &str, counted: bool) -> Result<()> {
        self.update_account(account, "UPDATE accounts SET worth_counted = ?2 WHERE name = ?1", counted)
    }

    fn update_account(&self, account: &str, sql: &str, value: impl rusqlite::ToSql) -> Result<()> {
        if self.conn.execute(sql, params![account, value])? == 0 {
            bail!("no account \"{account}\"");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tx(account: &str, date: &str, category: &str, cents: i64) -> Tx {
        Tx {
            id: format!("{account}{date}{cents}"),
            source: "t".into(),
            account: account.into(),
            date: date.into(),
            payee: "x".into(),
            category_id: None,
            category: category.into(),
            memo: String::new(),
            amount_cents: cents,
            edited: false,
        }
    }

    fn account(name: &str, group: WorthGroup, counted: bool) -> WorthAccount {
        WorthAccount { name: name.into(), group, archived: false, counted }
    }

    #[test]
    fn month_end_balances_by_group() {
        let txs = vec![
            tx("Chequing", "2025-12-20", "Income", 100_000),
            tx("Chequing", "2026-01-05", "Food", -20_000),
            tx("Chequing", "2026-01-31", "Split", -99_999),
            tx("Card", "2026-02-10", "Food", -5_000),
            tx("TFSA", "2026-02-01", "Transfer", 50_000),
            tx("RESP", "2026-03-01", "Transfer", 10_000),
            tx("Loan to a friend", "2026-03-01", "Transfer", 7_000),
            tx("Elsewhere", "2026-01-01", "Food", -1),
        ];
        let accounts = vec![
            account("Chequing", WorthGroup::Liquid, true),
            account("Card", WorthGroup::Liquid, true),
            account("TFSA", WorthGroup::Investments, true),
            account("RESP", WorthGroup::Resp, true),
            account("Loan to a friend", WorthGroup::Liquid, false),
        ];
        let nw = net_worth(&txs, &accounts, Month::new(2026, 1), Month::new(2026, 3));
        assert_eq!(nw.months.len(), 3);
        assert_eq!(nw.accounts[0].eom, vec![80_000, 80_000, 80_000], "the opening balance carries in; Split rows are left out");
        assert_eq!(nw.accounts[0].flow, vec![-20_000, 0, 0]);
        assert_eq!(nw.eom(WorthGroup::Liquid, 2), 75_000, "an account not counted is left out");
        assert_eq!(nw.total(2, [true, true, false]), 125_000);
        assert_eq!(nw.total(2, [true, true, true]), 135_000);
        assert_eq!(nw.total(2, [false, false, true]), 10_000, "RESP alone");
        assert_eq!(nw.total_flow(1, [true, true, false]), 45_000);
        assert_eq!(first_month(&txs), Some(Month::new(2025, 12)));
    }

    #[test]
    fn groups_and_counting_are_stored_per_account() {
        let db = Db::open_in_memory().unwrap();
        db.conn.execute("INSERT INTO accounts (name) VALUES ('TFSA'), ('Chequing')", []).unwrap();
        assert!(db.worth_accounts().unwrap().iter().all(|a| a.group == WorthGroup::Liquid && a.counted), "new accounts are liquid and counted");
        db.set_worth_group("tfsa", WorthGroup::Investments).unwrap();
        db.set_worth_counted("Chequing", false).unwrap();
        let accounts = db.worth_accounts().unwrap();
        assert_eq!(accounts[1], WorthAccount { name: "TFSA".into(), group: WorthGroup::Investments, archived: false, counted: true });
        assert!(!accounts[0].counted);
        assert!(db.set_worth_group("Nope", WorthGroup::Resp).is_err());
    }
}
