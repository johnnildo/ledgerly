//! Accounts page state: every account with its balance, open ones first. Only accounts at
//! $0.00 can be archived; archived accounts keep their transactions and are left out of the
//! totals. One can still end up archived with a balance when an import adds to it later.

use crate::AccRow;
use crate::register::{colour_slots, format_count, pretty_date};
use ledgerly_core::{Account, Db};
use slint::VecModel;
use std::{cmp::Ordering, rc::Rc};

/// Sort columns, shared with the header cells in app.slint.
pub const BY_ACTIVITY: i32 = 0;
pub const BY_NAME: i32 = 1;
pub const BY_BALANCE: i32 = 2;

/// "$480.00" / "−$7,500.00": a balance, so no plus sign.
pub fn balance(cents: i64) -> String {
    let body = ledgerly_core::money::format_cents(cents.abs());
    if cents < 0 { format!("−${body}") } else { format!("${body}") }
}

/// "12,345.67" / "-7,500.00": a balance as the Adjust balance box starts with it.
fn typed(cents: i64) -> String {
    let body = ledgerly_core::money::format_cents(cents.abs());
    if cents < 0 { format!("-{body}") } else { body }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub open: usize,
    pub archived: usize,
    pub assets: i64,
    pub debts: i64,
}

pub struct Accounts {
    all: Vec<Account>,
    /// For each model row: the index into `all`, or None for a section header.
    rows: Vec<Option<usize>>,
    pub show_archived: bool,
    pub sort_column: i32,
    pub sort_ascending: bool,
    pub model: Rc<VecModel<AccRow>>,
}

impl Accounts {
    pub fn new() -> Self {
        Self {
            all: Vec::new(),
            rows: Vec::new(),
            show_archived: false,
            sort_column: BY_ACTIVITY,
            sort_ascending: false,
            model: Rc::new(VecModel::default()),
        }
    }

    pub fn reload(&mut self, db: &Db) -> anyhow::Result<()> {
        self.all = db.accounts()?;
        self.refresh();
        Ok(())
    }

    /// Clicking the sorted column flips the direction. A new column starts with what one
    /// usually wants first: names A to Z, the biggest balance, the most recent activity.
    pub fn sort_by(&mut self, column: i32) {
        if column == self.sort_column {
            self.sort_ascending = !self.sort_ascending;
        } else {
            self.sort_column = column;
            self.sort_ascending = column == BY_NAME;
        }
        self.refresh();
    }

    fn order(&self, a: &Account, b: &Account) -> Ordering {
        let by_name = || a.name.to_lowercase().cmp(&b.name.to_lowercase());
        let primary = match self.sort_column {
            BY_NAME => by_name(),
            BY_BALANCE => a.balance_cents.cmp(&b.balance_cents),
            _ => a.last_date.cmp(&b.last_date),
        };
        let primary = if self.sort_ascending { primary } else { primary.reverse() };
        primary.then_with(by_name)
    }

    pub fn refresh(&mut self) {
        let colours = colour_slots(self.all.iter().map(|a| (a.name.as_str(), a.last_date.as_deref().unwrap_or(""))));
        let mut model = Vec::new();
        self.rows.clear();
        let sections: &[(bool, &str)] =
            if self.show_archived { &[(false, "OPEN"), (true, "ARCHIVED")] } else { &[(false, "OPEN")] };
        for &(archived, title) in sections {
            let mut members: Vec<usize> = (0..self.all.len()).filter(|&i| self.all[i].archived == archived).collect();
            members.sort_by(|&x, &y| self.order(&self.all[x], &self.all[y]));
            if members.is_empty() {
                continue;
            }
            self.rows.push(None);
            model.push(AccRow { is_group: true, name: format!("{title} · {}", members.len()).into(), ..AccRow::default() });
            for i in members {
                let a = &self.all[i];
                let stranded = a.archived && a.balance_cents != 0;
                self.rows.push(Some(i));
                model.push(AccRow {
                    is_group: false,
                    id: a.id as i32,
                    name: a.name.as_str().into(),
                    detail: if stranded {
                        "Archived with a balance: not counted in the totals".into()
                    } else {
                        match a.tx_count { 1 => "1 transaction".into(), n => format!("{} transactions", format_count(n as usize)).into() }
                    },
                    last_activity: a.last_date.as_deref().map_or("—".to_string(), pretty_date).into(),
                    balance: balance(a.balance_cents).into(),
                    positive: a.balance_cents > 0,
                    color: colours.get(&a.name).copied().unwrap_or(0),
                    archived: a.archived,
                    can_archive: a.balance_cents == 0,
                    typed: typed(a.balance_cents).into(),
                    stranded,
                });
            }
        }
        self.model.set_vec(model);
    }

    /// The sidebar's account list on the Register: open accounts A to Z, then the archived ones
    /// when asked for, each ticked when picked.
    pub fn side_rows(&self, picked: Option<&std::collections::HashSet<String>>, show_archived: bool) -> Vec<crate::SideAccount> {
        let colours = colour_slots(self.all.iter().map(|a| (a.name.as_str(), a.last_date.as_deref().unwrap_or(""))));
        let mut list: Vec<&Account> = self.all.iter().filter(|a| show_archived || !a.archived || picked.is_some_and(|p| p.contains(&a.name))).collect();
        list.sort_by_cached_key(|a| (a.archived, a.name.to_lowercase()));
        list.into_iter()
            .map(|a| crate::SideAccount {
                name: a.name.as_str().into(),
                balance: balance(a.balance_cents).into(),
                positive: a.balance_cents > 0,
                color: colours.get(&a.name).copied().unwrap_or(0),
                picked: picked.is_some_and(|p| p.contains(&a.name)),
                archived: a.archived,
                typed: typed(a.balance_cents).into(),
            })
            .collect()
    }

    pub fn archived_count(&self) -> usize {
        self.all.iter().filter(|a| a.archived).count()
    }

    pub fn get(&self, id: i64) -> Option<&Account> {
        self.all.iter().find(|a| a.id == id)
    }

    /// Totals over open accounts only.
    pub fn totals(&self) -> Totals {
        let mut t = Totals::default();
        for a in &self.all {
            if a.archived {
                t.archived += 1;
                continue;
            }
            t.open += 1;
            if a.balance_cents > 0 { t.assets += a.balance_cents } else { t.debts += a.balance_cents }
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    #[test]
    fn balances_read_without_a_plus_sign() {
        assert_eq!(balance(48_000), "$480.00");
        assert_eq!(balance(-750_000), "−$7,500.00");
        assert_eq!(balance(0), "$0.00");
    }

    #[test]
    fn totals_leave_archived_accounts_out() {
        let acc = |name: &str, cents: i64, archived: bool| Account {
            id: 0, name: name.into(), archived, tx_count: 1, balance_cents: cents, last_date: None,
        };
        let page = Accounts {
            all: vec![acc("Chequing", 48_000, false), acc("Apex Card", -750_000, false), acc("Old TFSA", 1_000_000, true)],
            ..Accounts::new()
        };
        assert_eq!(page.totals(), Totals { open: 2, archived: 1, assets: 48_000, debts: -750_000 });
    }

    #[test]
    fn sorts_by_name_balance_and_activity() {
        let acc = |name: &str, cents: i64, last: Option<&str>| Account {
            id: 0, name: name.into(), archived: false, tx_count: 1, balance_cents: cents, last_date: last.map(String::from),
        };
        let mut page = Accounts {
            all: vec![
                acc("casey", -80_000, Some("2026-11-17")),
                acc("Apex Card", -750_000, Some("2026-11-14")),
                acc("TFSA", 3_000_000, Some("2026-11-02")),
                acc("Empty", 0, None),
            ],
            ..Accounts::new()
        };
        let names = |p: &Accounts| -> Vec<String> { p.model.iter().skip(1).map(|r| r.name.to_string()).collect() };
        page.refresh();
        assert_eq!(names(&page), ["casey", "Apex Card", "TFSA", "Empty"], "most recent first by default");
        page.sort_by(BY_NAME);
        assert_eq!(names(&page), ["Apex Card", "casey", "Empty", "TFSA"], "A to Z, ignoring case");
        page.sort_by(BY_NAME);
        assert_eq!(names(&page), ["TFSA", "Empty", "casey", "Apex Card"]);
        page.sort_by(BY_BALANCE);
        assert_eq!(names(&page), ["TFSA", "Empty", "casey", "Apex Card"], "biggest balance first");
        page.sort_by(BY_BALANCE);
        assert_eq!(names(&page), ["Apex Card", "casey", "Empty", "TFSA"], "biggest debt first");
    }
}
