//! The register's category picker: active categories grouped under their parent, filtered as
//! the user types.

use crate::PickRow;
use crate::categories::{group_by_parent, matches_query, split_name};
use ledgerly_core::{TRANSFER, is_built_in};
use ledgerly_core::Ordering;
use slint::VecModel;
use std::rc::Rc;

/// The picker's name for a transfer linked with an account: "Transfer → Savings".
pub const TRANSFER_TO: &str = "Transfer → ";

pub struct Picker {
    /// Active categories, full names.
    names: Vec<String>,
    /// For each model row: the index into `names`, or None for a parent header.
    rows: Vec<Option<usize>>,
    pub model: Rc<VecModel<PickRow>>,
    ordering: Ordering,
    /// Open accounts, offered as the other side of a transfer.
    accounts: Vec<String>,
    /// The transaction's own account, left out of those.
    pub own_account: String,
    /// Categories only: no transfers, built-in categories or "No category" (a split's lines).
    pub plain: bool,
}

impl Picker {
    pub fn new() -> Self {
        Self {
            names: Vec::new(),
            rows: Vec::new(),
            model: Rc::new(VecModel::default()),
            ordering: Ordering::default(),
            accounts: Vec::new(),
            own_account: String::new(),
            plain: false,
        }
    }

    pub fn set_categories(&mut self, names: Vec<String>, ordering: Ordering) {
        self.names = names;
        self.ordering = ordering;
        self.rows.clear();
        self.model.set_vec(Vec::new());
    }

    pub fn set_accounts(&mut self, accounts: Vec<String>) {
        self.accounts = accounts;
    }

    pub fn contains(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
    }

    /// Shows the categories matching every word of `query` and returns the row to highlight:
    /// with no query, `current` (the transaction's category); otherwise the first match.
    pub fn filter(&mut self, query: &str, current: &str) -> i32 {
        let query = query.trim().to_lowercase();
        let groups = group_by_parent(
            self.names
                .iter()
                .enumerate()
                .filter(|(_, n)| !(self.plain && is_built_in(n)) && matches_query(n, &query))
                .map(|(i, n)| (i, n.as_str())),
            &self.ordering,
        );
        self.rows.clear();
        let mut model = Vec::new();
        for (parent, members) in groups {
            self.rows.push(None);
            model.push(PickRow { is_group: true, label: parent.to_uppercase().into(), full: "".into(), current: false });
            for i in members {
                self.rows.push(Some(i));
                let name = &self.names[i];
                let label = if name == TRANSFER { format!("{TRANSFER}…") } else { split_name(name).1.to_string() };
                model.push(PickRow {
                    is_group: false,
                    label: label.into(),
                    full: name.as_str().into(),
                    current: name == current || (name == TRANSFER && current.starts_with(TRANSFER_TO)),
                });
            }
        }
        // Transfers with each other account, after the categories.
        let others: Vec<&String> = if query.is_empty() || self.plain {
            Vec::new()
        } else {
            self.accounts.iter().filter(|a| **a != self.own_account && matches_query(&format!("transfer {a}"), &query)).collect()
        };
        let mut current_row = None;
        if !others.is_empty() {
            self.rows.push(None);
            model.push(PickRow { is_group: true, label: "TRANSFER TO OR FROM".into(), full: "".into(), current: false });
            for a in others {
                let full = format!("{TRANSFER_TO}{a}");
                if query.is_empty() && full == current {
                    current_row = Some(self.rows.len());
                }
                // Past the categories, `rows` only marks a pickable line.
                self.rows.push(Some(usize::MAX));
                model.push(PickRow { is_group: false, label: a.as_str().into(), current: full == current, full: full.into() });
            }
        }
        // Last: no category at all ("full" is empty).
        if !self.plain && matches_query("no category none uncategorised uncategorized", &query) {
            self.rows.push(None);
            model.push(PickRow { is_group: true, label: "OR".into(), full: "".into(), current: false });
            self.rows.push(Some(usize::MAX));
            model.push(PickRow { is_group: false, label: "No category".into(), full: "".into(), current: current.is_empty() });
        }
        self.model.set_vec(model);

        let current_row = current_row.or_else(|| {
            // A linked transfer ("Transfer → Savings") highlights "Transfer…".
            let current = if current.starts_with(TRANSFER_TO) { TRANSFER } else { current };
            if query.is_empty() { self.rows.iter().position(|r| r.is_some_and(|i| i != usize::MAX && self.names[i] == current)) } else { None }
        });
        current_row.or_else(|| self.rows.iter().position(Option::is_some)).map_or(-1, |r| r as i32)
    }

    /// The second step after "Transfer…": the other accounts, then a plain Transfer with no
    /// account. Returns the row to highlight, as `filter` does.
    pub fn filter_transfer(&mut self, query: &str, current: &str) -> i32 {
        let query = query.trim().to_lowercase();
        self.rows.clear();
        let mut model = Vec::new();
        let others: Vec<&String> = self.accounts.iter().filter(|a| **a != self.own_account && matches_query(a, &query)).collect();
        let mut current_row = None;
        if !others.is_empty() {
            self.rows.push(None);
            model.push(PickRow { is_group: true, label: "TRANSFER TO OR FROM WHICH ACCOUNT?".into(), full: "".into(), current: false });
            for a in others {
                let full = format!("{TRANSFER_TO}{a}");
                if full == current {
                    current_row = Some(self.rows.len());
                }
                self.rows.push(Some(usize::MAX));
                model.push(PickRow { is_group: false, label: a.as_str().into(), current: full == current, full: full.into() });
            }
        }
        if matches_query("no other account just transfer", &query) {
            self.rows.push(None);
            model.push(PickRow { is_group: true, label: "OR".into(), full: "".into(), current: false });
            if current == TRANSFER {
                current_row = Some(self.rows.len());
            }
            self.rows.push(Some(usize::MAX));
            model.push(PickRow { is_group: false, label: "No other account".into(), full: TRANSFER.into(), current: current == TRANSFER });
        }
        self.model.set_vec(model);
        current_row.or_else(|| self.rows.iter().position(Option::is_some)).map_or(-1, |r| r as i32)
    }

    /// The category row `delta` categories away from `from`, skipping parent headers and
    /// wrapping around: Up on the first goes to the last, Down on the last to the first.
    pub fn step(&self, from: i32, delta: i32) -> i32 {
        let categories: Vec<usize> = (0..self.rows.len()).filter(|&r| self.rows[r].is_some()).collect();
        let Some(&last) = categories.last() else { return -1 };
        let Some(at) = categories.iter().position(|&r| r as i32 == from) else {
            return if delta < 0 { last as i32 } else { categories[0] as i32 };
        };
        let to = (at as i64 + i64::from(delta)).rem_euclid(categories.len() as i64);
        categories[to as usize] as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    fn picker() -> Picker {
        let mut p = Picker::new();
        p.set_categories(
            ["Bills:Internet", "Bills:Life Insurance", "Transportation:Insurance", "Transfer", "Food:Groceries"]
                .map(String::from)
                .into(),
            Ordering::default(),
        );
        p
    }

    fn labels(p: &Picker) -> Vec<String> {
        p.model.iter().map(|r| r.label.to_string()).collect()
    }

    #[test]
    fn groups_under_parents_and_starts_on_the_current_category() {
        let mut p = picker();
        let h = p.filter("", "Food:Groceries");
        assert_eq!(labels(&p), ["BILLS", "Internet", "Life Insurance", "FOOD", "Groceries", "TRANSPORTATION", "Insurance", "UNGROUPED", "Transfer…", "OR", "No category"]);
        assert_eq!(h, 4);
        assert!(p.model.row_data(4).unwrap().current);
    }

    #[test]
    fn typing_filters_on_any_part_of_the_name() {
        let mut p = picker();
        let h = p.filter("insur", "Food:Groceries");
        assert_eq!(labels(&p), ["BILLS", "Life Insurance", "TRANSPORTATION", "Insurance"]);
        assert_eq!(h, 1, "first match, not a header");
        p.filter("TRANSPORT", "");
        assert_eq!(labels(&p), ["TRANSPORTATION", "Insurance"]);
        assert_eq!(p.filter("nothing like this", ""), -1);
        assert!(labels(&p).is_empty());
    }

    #[test]
    fn transfer_asks_which_account() {
        let mut p = picker();
        p.set_accounts(["Chequing", "Savings", "Visa"].map(String::from).into());
        p.own_account = "Chequing".into();
        p.filter("", "Food:Groceries");
        assert!(!labels(&p).contains(&"Savings".to_string()), "accounts only after Transfer…, or when typed");
        p.filter("sav", "");
        assert_eq!(labels(&p), ["TRANSFER TO OR FROM", "Savings"]);
        p.filter("none", "Food:Groceries");
        assert_eq!(labels(&p), ["OR", "No category"]);
        assert_eq!(p.model.row_data(1).unwrap().full.as_str(), "", "picks no category");
        let h = p.filter_transfer("", "Transfer → Visa");
        assert_eq!(labels(&p), ["TRANSFER TO OR FROM WHICH ACCOUNT?", "Savings", "Visa", "OR", "No other account"]);
        assert_eq!(h, 2, "the account it is linked with");
        assert_eq!(p.model.row_data(4).unwrap().full.as_str(), "Transfer");
    }

    #[test]
    fn arrows_skip_headers_and_wrap_at_the_ends() {
        let mut p = picker();
        p.filter("", "");
        assert_eq!(p.step(2, 1), 4, "skips the FOOD header");
        assert_eq!(p.step(4, -1), 2);
        assert_eq!(p.step(1, -1), 10, "Up on the first goes to the last line");
        assert_eq!(p.step(10, 1), 1, "Down on the last goes to the first category");
        assert_eq!(p.step(-1, 1), 1);
        // Filtered: BILLS, Life Insurance, TRANSPORTATION, Insurance.
        p.filter("insur", "");
        assert_eq!(p.step(1, -1), 3, "wraps within the matches");
        assert_eq!(p.step(3, 1), 1);
        p.filter("TRANSPORT", "");
        assert_eq!(p.step(1, 1), 1, "one match stays put");
    }
}
