//! The order of category groups and of categories within them, as the user arranges them on
//! the Budget page. Groups have their own table, so a group can exist before its first
//! category; categories keep their "Group:Name" names, and moving one to another group renames
//! it (the old name stays an alias, as with any rename).

use crate::db::{Db, Rename};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::params;
use std::collections::HashMap;

/// "Food" for "Food:Groceries"; "" for a name without a group.
pub fn parent_of(name: &str) -> &str {
    match name.split_once(':') {
        Some((p, leaf)) if !p.trim().is_empty() && !leaf.trim().is_empty() => p.trim(),
        _ => "",
    }
}

/// "Groceries" for "Food:Groceries"; the whole name without a group.
pub fn leaf_of(name: &str) -> &str {
    match name.split_once(':') {
        Some((p, leaf)) if !p.trim().is_empty() && !leaf.trim().is_empty() => leaf.trim(),
        _ => name.trim(),
    }
}

fn full_name(group: &str, leaf: &str) -> String {
    if group.trim().is_empty() { leaf.trim().to_string() } else { format!("{}:{}", group.trim(), leaf.trim()) }
}

/// Ranks for sorting; names compare ignoring case. Unknown groups and categories sort after
/// known ones (then by name, which callers add as the last key).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ordering {
    /// Every group, in order.
    pub groups: Vec<String>,
    group_rank: HashMap<String, usize>,
    category_rank: HashMap<String, i64>,
}

impl Ordering {
    pub fn new(groups: Vec<String>, categories: impl IntoIterator<Item = (String, i64)>) -> Self {
        let group_rank = groups.iter().enumerate().map(|(i, g)| (g.to_lowercase(), i)).collect();
        let category_rank = categories.into_iter().map(|(n, r)| (n.to_lowercase(), r)).collect();
        Self { groups, group_rank, category_rank }
    }

    pub fn group_rank(&self, group: &str) -> usize {
        self.group_rank.get(&group.to_lowercase()).copied().unwrap_or(usize::MAX)
    }

    pub fn category_rank(&self, full: &str) -> i64 {
        self.category_rank.get(&full.to_lowercase()).copied().unwrap_or(i64::MAX)
    }

    /// Sort key for a full category name: its group's place, its place in the group, its name.
    /// Names without a group come last; groups not placed yet sort by name.
    pub fn key(&self, full: &str) -> (bool, usize, String, i64, String) {
        let parent = parent_of(full);
        (parent.is_empty(), self.group_rank(parent), parent.to_lowercase(), self.category_rank(full), leaf_of(full).to_lowercase())
    }
}

fn valid_group(name: &str) -> Result<String> {
    let name = name.trim();
    ensure!(!name.is_empty(), "a group needs a name");
    ensure!(!name.contains(':'), "a group name cannot contain ':'");
    ensure!(name.chars().count() <= 60, "group names are limited to 60 characters");
    Ok(name.to_string())
}

impl Db {
    /// Adds a group row for every category group that has none, after the existing ones.
    fn sync_groups(&self) -> Result<()> {
        // A read-only copy (Dropbox: another computer has it) was kept in step where it was written.
        if self.conn.is_readonly(rusqlite::MAIN_DB)? {
            return Ok(());
        }
        let mut stmt = self.conn.prepare("SELECT name FROM categories ORDER BY name COLLATE NOCASE")?;
        let names: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        for name in names {
            let parent = parent_of(&name);
            if !parent.is_empty() {
                self.conn.execute(
                    "INSERT OR IGNORE INTO category_groups (name, sort_order)
                     VALUES (?1, (SELECT COALESCE(MAX(sort_order), -1) + 1 FROM category_groups))",
                    params![parent],
                )?;
            }
        }
        Ok(())
    }

    pub fn ordering(&self) -> Result<Ordering> {
        self.sync_groups()?;
        let mut stmt = self.conn.prepare("SELECT name FROM category_groups ORDER BY sort_order, name COLLATE NOCASE")?;
        let groups: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        let mut stmt = self.conn.prepare("SELECT name, sort_order FROM categories")?;
        let cats: Vec<(String, i64)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(Ordering::new(groups, cats))
    }

    /// Groups with no category at all (not even archived ones): only these can be removed.
    pub fn empty_groups(&self) -> Result<Vec<String>> {
        let ordering = self.ordering()?;
        let mut stmt = self.conn.prepare("SELECT name FROM categories")?;
        let names: Vec<String> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(ordering.groups.into_iter().filter(|g| !names.iter().any(|n| parent_of(n).eq_ignore_ascii_case(g))).collect())
    }

    pub fn add_group(&self, name: &str) -> Result<String> {
        let name = valid_group(name)?;
        self.sync_groups()?;
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO category_groups (name, sort_order)
             VALUES (?1, (SELECT COALESCE(MAX(sort_order), -1) + 1 FROM category_groups))",
            params![name],
        )?;
        ensure!(n == 1, "the group \"{name}\" already exists");
        Ok(name)
    }

    pub fn remove_group(&self, name: &str) -> Result<()> {
        ensure!(self.empty_groups()?.iter().any(|g| g.eq_ignore_ascii_case(name.trim())), "only an empty group can be removed");
        self.conn.execute("DELETE FROM category_groups WHERE name = ?1", params![name.trim()])?;
        Ok(())
    }

    /// Renames a group: each of its categories is renamed (keeping the old names as aliases).
    /// Refused when a category of the same name already exists in the new group.
    pub fn rename_group(&mut self, old: &str, new: &str) -> Result<()> {
        let new = valid_group(new)?;
        let old = old.trim().to_string();
        if old == new {
            return Ok(());
        }
        self.sync_groups()?;
        let mut stmt = self.conn.prepare("SELECT id, name FROM categories")?;
        let all: Vec<(i64, String)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        let members: Vec<&(i64, String)> = all.iter().filter(|(_, n)| parent_of(n).eq_ignore_ascii_case(&old)).collect();
        for (id, name) in &members {
            let target = full_name(&new, leaf_of(name));
            if let Some((_, existing)) = all.iter().find(|(other, n)| other != id && n.eq_ignore_ascii_case(&target)) {
                bail!("\"{existing}\" already exists; rename or move it first");
            }
        }
        for (id, name) in members {
            match self.rename_category(*id, &full_name(&new, leaf_of(name)), false)? {
                Rename::Done => {}
                Rename::WouldMerge { into_name, .. } => bail!("\"{into_name}\" already exists"),
            }
        }
        let taken = !old.eq_ignore_ascii_case(&new)
            && self.conn.query_row("SELECT COUNT(*) FROM category_groups WHERE name = ?1", params![new], |r| r.get::<_, i64>(0))? > 0;
        if taken {
            self.conn.execute("DELETE FROM category_groups WHERE name = ?1", params![old])?;
        } else {
            self.conn.execute("UPDATE category_groups SET name = ?2 WHERE name = ?1", params![old, new])?;
        }
        Ok(())
    }

    /// Puts group `name` at position `to` (0 = first).
    pub fn move_group(&self, name: &str, to: usize) -> Result<()> {
        let mut groups = self.ordering()?.groups;
        let from = groups.iter().position(|g| g.eq_ignore_ascii_case(name.trim())).with_context(|| format!("group \"{name}\" not found"))?;
        let g = groups.remove(from);
        groups.insert(to.min(groups.len()), g);
        for (i, g) in groups.iter().enumerate() {
            self.conn.execute("UPDATE category_groups SET sort_order = ?2 WHERE name = ?1", params![g, i as i64])?;
        }
        Ok(())
    }

    /// Puts a category at position `to` within `group` ("" for no group), moving it to that
    /// group first if needed. Returns its name afterwards.
    pub fn move_category(&mut self, id: i64, group: &str, to: usize) -> Result<String> {
        let name: String = self.conn.query_row("SELECT name FROM categories WHERE id = ?1", params![id], |r| r.get(0))?;
        let mut current = name.clone();
        if !parent_of(&name).eq_ignore_ascii_case(group.trim()) {
            let target = full_name(group, leaf_of(&name));
            match self.rename_category(id, &target, false)? {
                Rename::Done => current = target,
                Rename::WouldMerge { into_name, .. } => bail!("\"{into_name}\" already exists"),
            }
            self.sync_groups()?;
        }
        let ordering = self.ordering()?;
        let mut stmt = self.conn.prepare("SELECT id, name FROM categories")?;
        let mut members: Vec<(i64, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<(i64, String)>>>()?
            .into_iter()
            .filter(|(other, n)| *other != id && parent_of(n).eq_ignore_ascii_case(group.trim()))
            .collect();
        drop(stmt);
        members.sort_by_cached_key(|(_, n)| ordering.key(n));
        members.insert(to.min(members.len()), (id, current.clone()));
        for (i, (cid, _)) in members.iter().enumerate() {
            self.conn.execute("UPDATE categories SET sort_order = ?2 WHERE id = ?1", params![cid, i as i64])?;
        }
        Ok(current)
    }

    /// Sets the whole order from a list of full category names (e.g. the Sheet's order):
    /// groups in order of first appearance, categories in list order. Anything not listed keeps
    /// its relative order after the listed ones.
    pub fn set_order(&self, names: &[String]) -> Result<()> {
        let before = self.ordering()?;
        let mut groups: Vec<String> = Vec::new();
        for n in names {
            let p = parent_of(n);
            if !p.is_empty() && !groups.iter().any(|g| g.eq_ignore_ascii_case(p)) {
                groups.push(p.to_string());
            }
        }
        let rest: Vec<String> = before.groups.iter().filter(|g| !groups.iter().any(|x| x.eq_ignore_ascii_case(g))).cloned().collect();
        for (i, g) in groups.iter().chain(rest.iter()).enumerate() {
            self.conn.execute("UPDATE category_groups SET sort_order = ?2 WHERE name = ?1", params![g, i as i64])?;
        }
        let mut stmt = self.conn.prepare("SELECT id, name FROM categories")?;
        let mut all: Vec<(i64, String)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        let position = |n: &str| names.iter().position(|x| x.trim().eq_ignore_ascii_case(n));
        all.sort_by_cached_key(|(_, n)| (position(n).unwrap_or(usize::MAX), before.key(n)));
        for (i, (id, _)) in all.iter().enumerate() {
            self.conn.execute("UPDATE categories SET sort_order = ?2 WHERE id = ?1", params![id, i as i64])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(db: &Db) -> Vec<String> {
        let o = db.ordering().unwrap();
        let mut all: Vec<String> = db.categories().unwrap().into_iter().map(|c| c.name).filter(|n| n.contains(':')).collect();
        all.sort_by_cached_key(|n| o.key(n));
        all
    }

    #[test]
    fn order_moves_and_renames() {
        let mut db = Db::open_in_memory().unwrap();
        for n in ["Food:Groceries", "Food:Restaurants", "Bills:Internet", "Bills:Cellphone", "Housing:Mortgage"] {
            db.add_category(n).unwrap();
        }
        db.set_order(&["Housing:Mortgage".into(), "Food:Restaurants".into(), "Food:Groceries".into()]).unwrap();
        assert_eq!(names(&db), ["Housing:Mortgage", "Food:Restaurants", "Food:Groceries", "Bills:Internet", "Bills:Cellphone"], "unlisted keep their order");

        db.move_group("bills", 0).unwrap();
        let groceries = db.categories().unwrap().into_iter().find(|c| c.name == "Food:Groceries").unwrap().id;
        db.move_category(groceries, "Food", 0).unwrap();
        assert_eq!(names(&db), ["Bills:Internet", "Bills:Cellphone", "Housing:Mortgage", "Food:Groceries", "Food:Restaurants"]);

        // Moving to another group renames it; the old name stays an alias.
        assert_eq!(db.move_category(groceries, "Housing", 1).unwrap(), "Housing:Groceries");
        assert_eq!(db.category_aliases(groceries).unwrap(), ["Food:Groceries"]);
        assert_eq!(names(&db)[2..4], ["Housing:Mortgage".to_string(), "Housing:Groceries".to_string()]);

        // A new group exists before its first category; added categories go last.
        db.add_group("Pets").unwrap();
        assert!(db.add_group("pets").is_err());
        assert!(db.empty_groups().unwrap().contains(&"Pets".to_string()));
        db.add_category("Pets:Vet").unwrap();
        db.add_category("Bills:Water").unwrap();
        assert_eq!(names(&db).last().unwrap(), "Pets:Vet");
        assert_eq!(names(&db)[2], "Bills:Water");

        db.rename_group("Bills", "Utilities").unwrap();
        assert_eq!(names(&db)[..3], ["Utilities:Internet".to_string(), "Utilities:Cellphone".into(), "Utilities:Water".into()]);
        assert_eq!(db.ordering().unwrap().groups[0], "Utilities", "the renamed group keeps its place");
        db.add_category("Housing:Internet").unwrap();
        assert!(db.rename_group("Utilities", "Housing").is_err(), "Housing:Internet exists already");

        db.add_group("Empty").unwrap();
        db.remove_group("Empty").unwrap();
        assert!(db.remove_group("Pets").is_err(), "Pets has a category");
    }
}
