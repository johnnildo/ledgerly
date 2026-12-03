//! Categories page state: the full list from SQLite, filtered and grouped by parent in Rust.
//!
//! Names follow YNAB's "Parent:Category" convention ("Transportation:Insurance"); the page shows
//! one header per parent with its categories underneath. Names without a parent go under
//! "Ungrouped", listed last. Built-in categories (Transfer) are not listed: there is nothing to
//! edit on them.

use crate::CatRow;
use ledgerly_core::{Category, Db, Ordering};
use slint::VecModel;
use std::rc::Rc;

pub const UNGROUPED: &str = "Ungrouped";

pub struct PendingMerge {
    pub id: i64,
    pub from_name: String,
    pub new_name: String,
    pub into_id: i64,
    pub into_name: String,
}

pub struct Categories {
    all: Vec<Category>,
    /// For each model row: the index into `all`, or None for a parent header.
    rows: Vec<Option<usize>>,
    filter: String,
    pub show_archived: bool,
    pub model: Rc<VecModel<CatRow>>,
    /// A rename waiting for the user's OK because the new name already exists.
    pub pending_merge: Option<PendingMerge>,
    /// The order the user gave groups and categories on the Budget page.
    ordering: Ordering,
}

/// Splits "Transportation:Insurance" into ("Transportation", "Insurance").
pub fn split_name(full: &str) -> (&str, &str) {
    match full.split_once(':') {
        Some((parent, name)) if !parent.trim().is_empty() && !name.trim().is_empty() => (parent.trim(), name.trim()),
        _ => (UNGROUPED, full),
    }
}

/// True when every word of `query` appears in `name`, ignoring case: "bills ins" finds
/// "Bills:Life Insurance". `query` must already be lower case.
pub fn matches_query(name: &str, query: &str) -> bool {
    let name = name.to_lowercase();
    query.split_whitespace().all(|word| name.contains(word))
}

/// Orders names the way every category list shows them (the user's order of groups and
/// categories, "Ungrouped" last) and cuts them into runs that share a parent: `(parent, indices)`.
pub fn group_by_parent<'a>(names: impl IntoIterator<Item = (usize, &'a str)>, ordering: &Ordering) -> Vec<(&'a str, Vec<usize>)> {
    let mut items: Vec<(&str, &str, usize)> = names.into_iter().map(|(i, n)| (split_name(n).0, n, i)).collect();
    items.sort_by_cached_key(|&(_, full, _)| ordering.key(full));
    let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
    for (parent, _, i) in items {
        match groups.last_mut() {
            // "Food" and "food" are one group, headed by the first spelling.
            Some((p, members)) if p.to_lowercase() == parent.to_lowercase() => members.push(i),
            _ => groups.push((parent, vec![i])),
        }
    }
    groups
}

fn transactions(n: i64) -> String {
    match n {
        1 => "1 transaction".into(),
        n => format!("{n} transactions"),
    }
}

impl Categories {
    pub fn new() -> Self {
        Self {
            all: Vec::new(),
            rows: Vec::new(),
            filter: String::new(),
            show_archived: false,
            model: Rc::new(VecModel::default()),
            pending_merge: None,
            ordering: Ordering::default(),
        }
    }

    pub fn reload(&mut self, db: &Db) -> anyhow::Result<()> {
        self.all = db.categories()?;
        self.ordering = db.ordering()?;
        self.refresh();
        Ok(())
    }

    pub fn set_filter(&mut self, text: &str) {
        self.filter = text.trim().to_lowercase();
        self.refresh();
    }

    pub fn refresh(&mut self) {
        let all = &self.all;
        let groups = group_by_parent(
            all.iter()
                .enumerate()
                .filter(|(_, c)| !c.built_in && (self.show_archived || !c.archived))
                .filter(|(_, c)| matches_query(&c.name, &self.filter))
                .map(|(i, c)| (i, c.name.as_str())),
            &self.ordering,
        );

        self.rows.clear();
        let mut model = Vec::with_capacity(all.len() + 16);
        for (parent, group) in groups {
            let total: i64 = group.iter().map(|&i| all[i].tx_count).sum();
            self.rows.push(None);
            model.push(CatRow {
                is_group: true,
                id: -1,
                name: parent.into(),
                count: transactions(total).into(),
                archived: group.iter().all(|&i| all[i].archived),
                protected: false,
            });
            for i in group {
                let c = &all[i];
                self.rows.push(Some(i));
                model.push(CatRow {
                    is_group: false,
                    id: c.id as i32,
                    name: split_name(&c.name).1.into(),
                    count: c.tx_count.to_string().into(),
                    archived: c.archived,
                    protected: c.protected,
                });
            }
        }
        self.model.set_vec(model);
    }

    pub fn get(&self, id: i64) -> Option<&Category> {
        self.all.iter().find(|c| c.id == id)
    }

    pub fn row_of(&self, id: i64) -> Option<usize> {
        self.rows.iter().position(|r| r.is_some_and(|i| self.all[i].id == id))
    }

    /// The category on a model row; None for a parent header or out of range.
    pub fn id_at(&self, row: usize) -> Option<i64> {
        self.rows.get(row).copied().flatten().map(|i| self.all[i].id)
    }

    pub fn summary(&self) -> String {
        let listed = || self.all.iter().filter(|c| !c.built_in);
        let archived = listed().filter(|c| c.archived).count();
        let mut parents: Vec<&str> = listed().filter(|c| !c.archived).map(|c| split_name(&c.name).0).collect();
        parents.sort_unstable();
        parents.dedup();
        format!(
            "{} active categories in {} groups · {} archived",
            listed().count() - archived,
            parents.len(),
            archived
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_parent_and_name() {
        assert_eq!(split_name("Transportation:Insurance"), ("Transportation", "Insurance"));
        assert_eq!(split_name("Transfer"), (UNGROUPED, "Transfer"));
        assert_eq!(split_name("Misc:Can't remember"), ("Misc", "Can't remember"));
        assert_eq!(split_name(":Odd"), (UNGROUPED, ":Odd"));
    }

    #[test]
    fn every_word_must_match() {
        assert!(matches_query("Bills:Life Insurance", "bills ins"));
        assert!(matches_query("Bills:Life Insurance", "fe in"));
        assert!(matches_query("Bills:Life Insurance", ""));
        assert!(!matches_query("Bills:Life Insurance", "bills car"));
    }

    #[test]
    fn groups_by_parent_with_ungrouped_last() {
        let names = ["Transfer", "food:Restaurants", "Bills:Internet", "Food:Groceries", "Bills:Cellphone"];
        let groups = group_by_parent(names.iter().copied().enumerate(), &Ordering::default());
        let shape: Vec<(&str, Vec<&str>)> =
            groups.iter().map(|(p, g)| (*p, g.iter().map(|&i| names[i]).collect())).collect();
        assert_eq!(shape, vec![
            ("Bills", vec!["Bills:Cellphone", "Bills:Internet"]),
            ("Food", vec!["Food:Groceries", "food:Restaurants"]),
            (UNGROUPED, vec!["Transfer"]),
        ]);
    }
}
