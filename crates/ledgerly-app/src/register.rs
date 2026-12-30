//! Register page state: every transaction in memory, filtered and sorted in Rust, pushed to a
//! single VecModel that the Slint ListView reads.

use crate::TxRow;
use crate::categories::{UNGROUPED, split_name};
use chrono::NaiveDate;
use ledgerly_core::{Db, SPLIT, Tx, is_non_budget, money::format_cents};
use slint::{Model, VecModel};
use std::{cmp::Ordering, collections::{HashMap, HashSet}, rc::Rc, time::{Duration, Instant}};

/// Number of colours in Theme.chips.
const CHIP_COLOURS: u32 = 8;


/// "-$1,234.56" / "+$1,357.91".
pub fn money(cents: i64) -> String {
    let body = format_cents(cents.abs());
    match cents.signum() {
        -1 => format!("−${body}"),
        1 => format!("+${body}"),
        _ => format!("${body}"),
    }
}

pub fn pretty_date(iso: &str) -> String {
    NaiveDate::parse_from_str(iso, "%Y-%m-%d").map_or_else(|_| iso.to_string(), |d| d.format("%-d %b %Y").to_string())
}

/// Colour slot per account, from `(account, date of its newest transaction)`. Accounts take
/// the colours in order of most recent use, so the eight accounts in use today never share
/// one; the old YNAB accounts repeat colours. The Accounts page uses the same function, so
/// an account has the same dot everywhere.
pub fn colour_slots<'a>(last_used: impl IntoIterator<Item = (&'a str, &'a str)>) -> HashMap<String, i32> {
    let mut names: Vec<(&str, &str)> = last_used.into_iter().collect();
    names.sort_unstable_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    names.into_iter().enumerate().map(|(i, (n, _))| (n.to_string(), (i as u32 % CHIP_COLOURS) as i32)).collect()
}

fn account_colours(txs: &[Tx]) -> HashMap<String, i32> {
    let mut last_used: HashMap<&str, &str> = HashMap::new();
    for t in txs {
        let d = last_used.entry(t.account.as_str()).or_insert(t.date.as_str());
        if t.date.as_str() > *d {
            *d = t.date.as_str();
        }
    }
    colour_slots(last_used)
}

struct Entry {
    tx: Tx,
    row: TxRow,
    haystack: String,
    /// Its labels, its split parent's included.
    label_ids: Vec<i64>,
}

/// Categories offered in the picker: active only, sorted by name, with their ids.
type Active = [(String, i64)];

/// Links between transactions, by transaction id.
#[derive(Default)]
struct Links {
    /// A transfer's other side: (its id, its account).
    transfers: HashMap<String, (String, String)>,
    /// Linked by hand.
    by_hand: HashMap<String, Vec<String>>,
}

/// Labels: their names by id, and the ones each transaction carries itself.
#[derive(Default)]
struct Labels {
    names: HashMap<i64, String>,
    on: HashMap<String, Vec<i64>>,
}

/// Split transactions: each part's parent, and how many parts each parent has.
#[derive(Default)]
struct Splits {
    parent: HashMap<String, String>,
    size: HashMap<String, usize>,
}

/// An amount as someone may type it in the search: as shown, and plain with an ordinary minus.
fn amount_words(cents: i64) -> String {
    let (sign, abs) = (if cents < 0 { "-" } else { "" }, cents.unsigned_abs());
    format!("{}\u{1f}{sign}{}.{:02}", money(cents), abs / 100, abs % 100)
}

impl Entry {
    fn new(tx: Tx, active: &Active, colours: &HashMap<String, i32>, counts: &HashMap<String, i64>, links: &Links, splits: &Splits, labels: &Labels) -> Self {
        let memo = if tx.memo == tx.payee { String::new() } else { tx.memo.clone() };
        let parts = splits.size.get(&tx.id).copied().unwrap_or(0);
        let memo = match (splits.parent.contains_key(&tx.id), parts) {
            (true, _) if memo.is_empty() => "Part of a split".to_string(),
            (true, _) => format!("Part of a split · {memo}"),
            (false, n) if n > 0 && memo.is_empty() => format!("In {n} parts"),
            _ => memo,
        };
        let (parent, name) = split_name(&tx.category);
        // Its own labels and its split parent's, by name.
        let mut ids: Vec<i64> = labels.on.get(&tx.id).cloned().unwrap_or_default();
        if let Some(p) = splits.parent.get(&tx.id) {
            ids.extend(labels.on.get(p).into_iter().flatten().filter(|l| !ids.contains(l)).copied().collect::<Vec<_>>());
        }
        let mut named: Vec<(i64, String)> = ids.iter().filter_map(|l| labels.names.get(l).map(|n| (*l, n.clone()))).collect();
        named.sort_unstable_by_key(|(_, n)| n.to_lowercase());
        let names: Vec<String> = named.iter().map(|(_, n)| n.clone()).collect();
        let row = TxRow {
            date: pretty_date(&tx.date).into(),
            account: tx.account.as_str().into(),
            account_color: colours.get(&tx.account).copied().unwrap_or(0),
            payee: tx.payee.as_str().into(),
            category_parent: if parent == UNGROUPED { "".into() } else { parent.into() },
            category_name: name.into(),
            category_archived: !tx.category.is_empty()
                && !(parts > 0 && tx.category.eq_ignore_ascii_case(SPLIT))
                && active.binary_search_by(|(n, _)| n.as_str().cmp(&tx.category)).is_err(),
            memo: memo.into(),
            amount: money(tx.amount_cents).into(),
            positive: tx.amount_cents > 0,
            attachments: counts.get(&tx.id).copied().unwrap_or(0) as i32,
            transfer_to: links.transfers.get(&tx.id).map(|(_, a)| a.as_str()).unwrap_or("").into(),
            linked: links.by_hand.get(&tx.id).map_or(0, Vec::len) as i32,
            split: parts > 0,
            origin: if tx.source == ledgerly_core::transfers::MANUAL { 1 } else if tx.edited { 2 } else { 0 },
            marked: false,
            labels: slint::ModelRc::new(VecModel::from(names.iter().map(slint::SharedString::from).collect::<Vec<_>>())),
            label_ids: slint::ModelRc::new(VecModel::from(named.iter().map(|(id, _)| *id as i32).collect::<Vec<_>>())),
        };
        let haystack = format!("{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}", tx.payee, tx.memo, tx.category, tx.account, names.join("\u{1f}"), amount_words(tx.amount_cents)).to_lowercase();
        Self { tx, row, haystack, label_ids: ids }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub shown: usize,
    pub total: usize,
    pub money_in: i64,
    pub money_out: i64,
}

pub struct Register {
    active: Vec<(String, i64)>,
    colours: HashMap<String, i32>,
    /// Attachments per transaction id.
    counts: HashMap<String, i64>,
    links: Links,
    splits: Splits,
    labels: Labels,
    entries: Vec<Entry>,
    visible: Vec<usize>,
    pub model: Rc<VecModel<TxRow>>,
    filter: String,
    /// Show only transactions without a category.
    pub uncategorised_only: bool,
    /// Show only transactions with this label (a split's parts with their parent's).
    pub label: Option<i64>,
    /// The accounts picked in the sidebar; None shows every account.
    pub accounts: Option<std::collections::HashSet<String>>,
    pub sort_column: i32,
    pub sort_ascending: bool,
    /// The rows picked with Ctrl or Shift, by transaction id: always among the visible ones.
    marked: HashSet<String>,
}

impl Register {
    pub fn new() -> Self {
        Self {
            active: Vec::new(),
            colours: HashMap::new(),
            counts: HashMap::new(),
            links: Links::default(),
            splits: Splits::default(),
            labels: Labels::default(),
            entries: Vec::new(),
            visible: Vec::new(),
            model: Rc::new(VecModel::default()),
            filter: String::new(),
            uncategorised_only: false,
            label: None,
            accounts: None,
            sort_column: 0,
            sort_ascending: false,
            marked: HashSet::new(),
        }
    }

    /// Re-reads transactions and categories, keeping the current filter and sort.
    pub fn reload(&mut self, db: &Db) -> anyhow::Result<Duration> {
        let mut active: Vec<(String, i64)> =
            db.categories()?.into_iter().filter(|c| !c.archived).map(|c| (c.name, c.id)).collect();
        active.sort_unstable();
        let txs = db.all_transactions()?;
        let colours = account_colours(&txs);
        self.counts = db.attachment_counts()?;
        self.links = Links { transfers: db.transfer_links()?, by_hand: db.tx_links()? };
        let parent = db.split_links()?;
        let mut size = HashMap::new();
        for p in parent.values() {
            *size.entry(p.clone()).or_insert(0) += 1;
        }
        self.splits = Splits { parent, size };
        self.labels = Labels { names: db.labels()?.into_iter().map(|l| (l.id, l.name)).collect(), on: db.tx_labels()? };
        if self.label.is_some_and(|l| !self.labels.names.contains_key(&l)) {
            self.label = None;
        }
        let (counts, links, splits, labels) = (&self.counts, &self.links, &self.splits, &self.labels);
        self.entries = txs.into_iter().map(|t| Entry::new(t, &active, &colours, counts, links, splits, labels)).collect();
        self.active = active;
        self.colours = colours;
        Ok(self.refresh())
    }

    pub fn active_names(&self) -> Vec<String> {
        self.active.iter().map(|(n, _)| n.clone()).collect()
    }

    pub fn set_filter(&mut self, text: &str) -> Duration {
        self.filter = text.trim().to_lowercase();
        self.refresh()
    }

    /// Clicking the sorted column flips the direction; another column starts ascending
    /// (dates and amounts start descending, which is what one usually wants first).
    pub fn sort_by(&mut self, column: i32) -> Duration {
        if column == self.sort_column {
            self.sort_ascending = !self.sort_ascending;
        } else {
            self.sort_column = column;
            self.sort_ascending = !matches!(column, 0 | 5);
        }
        self.refresh()
    }

    /// Recomputes the visible rows and replaces the model; returns how long it took.
    pub fn refresh(&mut self) -> Duration {
        let start = Instant::now();
        let needle = self.filter.as_str();
        let only = self.uncategorised_only;
        let picked = self.accounts.as_ref();
        self.visible = (0..self.entries.len())
            .filter(|&i| picked.is_none_or(|set| set.contains(&self.entries[i].tx.account)))
            .filter(|&i| needle.is_empty() || self.entries[i].haystack.contains(needle))
            // The same rows the count in the sidebar counts: $0.00 rows change nothing.
            .filter(|&i| !only || (self.entries[i].tx.category_id.is_none() && self.entries[i].tx.amount_cents != 0))
            .filter(|&i| self.label.is_none_or(|l| self.entries[i].label_ids.contains(&l)))
            .collect();
        let entries = &self.entries;
        let column = self.sort_column;
        let key = |a: &Tx, b: &Tx| -> Ordering {
            match column {
                1 => a.account.cmp(&b.account),
                2 => a.payee.to_lowercase().cmp(&b.payee.to_lowercase()),
                3 => a.category.cmp(&b.category),
                5 => a.amount_cents.cmp(&b.amount_cents),
                _ => a.date.cmp(&b.date),
            }
        };
        let ascending = self.sort_ascending;
        self.visible.sort_by(|&x, &y| {
            let o = key(&entries[x].tx, &entries[y].tx);
            if ascending { o } else { o.reverse() }
        });
        // Rows the filter hides, or that are gone, are not picked any more.
        let shown: HashSet<&str> = self.visible.iter().map(|&i| self.entries[i].tx.id.as_str()).collect();
        self.marked.retain(|id| shown.contains(id.as_str()));
        self.model.set_vec(self.visible.iter().map(|&i| self.shown_row(i)).collect::<Vec<_>>());
        start.elapsed()
    }

    /// Files the row at `visible_index` under an active category, in SQLite and in the model.
    pub fn set_category(&mut self, db: &Db, visible_index: usize, category: &str) -> anyhow::Result<()> {
        let idx = *self.visible.get(visible_index).ok_or_else(|| anyhow::anyhow!("row {visible_index} out of range"))?;
        let (name, id) = self
            .active
            .iter()
            .find(|(n, _)| n == category)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("\"{category}\" is not an active category"))?;
        let entry = &mut self.entries[idx];
        if entry.tx.category_id == Some(id) {
            return Ok(());
        }
        db.set_transaction_category(&entry.tx.id, id)?;
        entry.tx.category_id = Some(id);
        entry.tx.category = name;
        *entry = Entry::new(entry.tx.clone(), &self.active, &self.colours, &self.counts, &self.links, &self.splits, &self.labels);
        self.model.set_row_data(visible_index, self.shown_row(idx));
        Ok(())
    }

    /// The name of the label the list is filtered on, if any.
    pub fn label_name(&self) -> Option<&str> {
        self.label.and_then(|l| self.labels.names.get(&l)).map(String::as_str)
    }

    /// The label with this name, if there is one.
    pub fn label_id(&self, name: &str) -> Option<i64> {
        self.labels.names.iter().find(|(_, n)| n.eq_ignore_ascii_case(name)).map(|(&id, _)| id)
    }

    /// The labels a transaction carries itself (not through its split parent).
    pub fn own_labels(&self, tx_id: &str) -> &[i64] {
        self.labels.on.get(tx_id).map_or(&[], Vec::as_slice)
    }

    /// A transfer's other side: (its id, its account).
    pub fn link_of(&self, tx_id: &str) -> Option<&(String, String)> {
        self.links.transfers.get(tx_id)
    }

    /// The transactions linked to this one by hand.
    pub fn linked(&self, tx_id: &str) -> &[String] {
        self.links.by_hand.get(tx_id).map_or(&[], Vec::as_slice)
    }

    /// The transaction a split part belongs to.
    pub fn split_parent(&self, tx_id: &str) -> Option<&str> {
        self.splits.parent.get(tx_id).map(String::as_str)
    }

    /// Whether a transaction is split into parts.
    pub fn is_split(&self, tx_id: &str) -> bool {
        self.splits.size.contains_key(tx_id)
    }

    /// Every loaded transaction, newest first.
    pub fn transactions(&self) -> impl Iterator<Item = &Tx> {
        self.entries.iter().map(|e| &e.tx)
    }

    /// Every loaded transaction by id.
    pub fn by_id(&self) -> HashMap<&str, &Tx> {
        self.entries.iter().map(|e| (e.tx.id.as_str(), &e.tx)).collect()
    }

    /// Where a transaction is in the current list, if the filter shows it.
    pub fn visible_index_of(&self, tx_id: &str) -> Option<usize> {
        self.visible.iter().position(|&i| self.entries[i].tx.id == tx_id)
    }

    pub fn tx_at(&self, visible_index: usize) -> Option<&Tx> {
        self.visible.get(visible_index).map(|&i| &self.entries[i].tx)
    }

    /// Updates one transaction's attachment count, in the stored rows and on screen.
    pub fn set_attachment_count(&mut self, tx_id: &str, n: i64) {
        if n == 0 {
            self.counts.remove(tx_id);
        } else {
            self.counts.insert(tx_id.to_string(), n);
        }
        let Some(i) = self.entries.iter().position(|e| e.tx.id == tx_id) else { return };
        self.entries[i].row.attachments = n as i32;
        if let Some(v) = self.visible.iter().position(|&x| x == i) {
            self.model.set_row_data(v, self.shown_row(i));
        }
    }

    /// Entry `i`'s row as the list shows it, picked or not.
    fn shown_row(&self, i: usize) -> TxRow {
        let mut row = self.entries[i].row.clone();
        row.marked = self.marked.contains(&self.entries[i].tx.id);
        row
    }

    /// Picks or unpicks the rows at these visible indexes, updating only those rows on screen.
    fn set_marked(&mut self, visible_indexes: impl IntoIterator<Item = usize>, on: bool) {
        for v in visible_indexes {
            let Some(&i) = self.visible.get(v) else { continue };
            let id = &self.entries[i].tx.id;
            let changed = if on { self.marked.insert(id.clone()) } else { self.marked.remove(id) };
            if changed {
                self.model.set_row_data(v, self.shown_row(i));
            }
        }
    }

    /// Unpicks every row.
    pub fn clear_marks(&mut self) {
        let picked: Vec<usize> = (0..self.visible.len()).filter(|&v| self.is_marked(v)).collect();
        self.set_marked(picked, false);
    }

    pub fn is_marked(&self, visible_index: usize) -> bool {
        self.visible.get(visible_index).is_some_and(|&i| self.marked.contains(&self.entries[i].tx.id))
    }

    /// Ctrl+click: picks or unpicks one row. `anchor` is the row selected before, picked too so
    /// that Ctrl+click on a second row makes a selection of two.
    pub fn toggle_mark(&mut self, visible_index: usize, anchor: Option<usize>) {
        if self.marked.is_empty()
            && let Some(a) = anchor.filter(|&a| a != visible_index)
        {
            self.set_marked([a], true);
        }
        let on = !self.is_marked(visible_index);
        self.set_marked([visible_index], on);
    }

    /// Shift+click: picks the rows from `anchor` to `visible_index`, and only those.
    pub fn mark_range(&mut self, anchor: usize, visible_index: usize) {
        let (a, b) = (anchor.min(visible_index), anchor.max(visible_index));
        let outside: Vec<usize> = (0..self.visible.len()).filter(|&v| (v < a || v > b) && self.is_marked(v)).collect();
        self.set_marked(outside, false);
        self.set_marked(a..=b.min(self.visible.len().saturating_sub(1)), true);
    }

    /// Ctrl+A: picks every visible row.
    pub fn mark_all(&mut self) {
        self.set_marked(0..self.visible.len(), true);
    }

    /// The picked transactions, in the order the list shows them.
    pub fn marked_txs(&self) -> Vec<Tx> {
        self.visible.iter().map(|&i| &self.entries[i].tx).filter(|t| self.marked.contains(&t.id)).cloned().collect()
    }

    /// Transactions without a category that move money ($0.00 rows change nothing).
    pub fn uncategorised(&self) -> usize {
        self.entries.iter().filter(|e| e.tx.category_id.is_none() && e.tx.amount_cents != 0).count()
    }

    /// The visible rows for a spreadsheet, in the order the list shows them, and how many there are.
    pub fn export(&self, format: ledgerly_core::export::Format) -> anyhow::Result<(String, usize)> {
        ledgerly_core::export::table(format, self.visible.iter().map(|&i| {
            let e = &self.entries[i];
            (&e.tx, e.row.labels.iter().map(String::from).collect::<Vec<_>>().join("; "))
        }))
    }

    /// What to call the file: "Ledgerly Chequing 2026-11-28.csv", with the account when only one
    /// is picked.
    pub fn csv_name(&self, today: NaiveDate) -> String {
        let account = self.accounts.as_ref().filter(|a| a.len() == 1).and_then(|a| a.iter().next());
        let what: String = account.map_or("Register", String::as_str).chars().map(|c| if c.is_control() || r#"/\:*?"<>|"#.contains(c) { '-' } else { c }).collect();
        format!("Ledgerly {what} {today}.csv")
    }

    pub fn model_len(&self) -> usize {
        self.visible.len()
    }

    pub fn category_at(&self, visible_index: usize) -> Option<String> {
        self.visible.get(visible_index).map(|&i| self.entries[i].tx.category.clone())
    }

    /// Totals over the visible rows; transfers, split parents and the Equity group are left out.
    pub fn stats(&self) -> Stats {
        let mut s = Stats { shown: self.visible.len(), total: self.entries.len(), ..Stats::default() };
        for t in self.visible.iter().map(|&i| &self.entries[i].tx).filter(|t| !is_non_budget(&t.category)) {
            if t.amount_cents > 0 {
                s.money_in += t.amount_cents;
            } else {
                s.money_out += t.amount_cents;
            }
        }
        s
    }

    /// "25,237 transactions · Dec 2012 – Nov 2026".
    pub fn subtitle(&self) -> String {
        let span = |d: Option<&str>| {
            d.and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()).map(|d| d.format("%b %Y").to_string())
        };
        let first = span(self.entries.iter().map(|e| e.tx.date.as_str()).min());
        let last = span(self.entries.iter().map(|e| e.tx.date.as_str()).max());
        let count = format_count(self.entries.len());
        match (first, last) {
            (Some(a), Some(b)) => format!("{count} transactions · {a} – {b}"),
            _ => format!("{count} transactions"),
        }
    }
}

pub fn format_count(n: usize) -> String {
    format_cents(n as i64 * 100).trim_end_matches(".00").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_search_finds_an_amount_however_it_is_typed() {
        let words = amount_words(-123_456);
        for typed in ["1234", "1234.56", "-1234.56", "1,234.56", "$1,234"] {
            assert!(words.contains(typed), "{typed} not in {words}");
        }
        assert!(amount_words(11_600).contains("116.00") && !amount_words(11_600).contains('-'));
        assert!(amount_words(-5).contains("-0.05"));
    }

    #[test]
    fn money_is_signed_with_a_real_minus() {
        assert_eq!(money(-5_800), "−$58.00");
        assert_eq!(money(135_791), "+$1,357.91");
        assert_eq!(money(0), "$0.00");
    }

    #[test]
    fn dates_and_counts_read_well() {
        assert_eq!(pretty_date("2026-11-17"), "17 Nov 2026");
        assert_eq!(pretty_date("2025-02-05"), "5 Feb 2025");
        assert_eq!(pretty_date("garbage"), "garbage");
        assert_eq!(format_count(25_237), "25,237");
        assert_eq!(format_count(7), "7");
    }

    #[test]
    fn recent_accounts_get_distinct_colours() {
        let tx = |a: &str| Tx {
            id: a.into(), source: "s".into(), account: a.into(), date: "2026-01-01".into(), payee: String::new(),
            category_id: None, category: String::new(), memo: String::new(), amount_cents: 0, edited: false,
        };
        let mut txs: Vec<Tx> = ["Sam", "Chequing", "Maple Chequing", "Casey", "Chequing"].map(tx).into();
        let mut old = tx("Maple Chequing (YNAB)");
        old.date = "2015-01-01".into();
        txs.push(old);
        let colours = account_colours(&txs);
        let mut slots: Vec<i32> = colours.iter().filter(|(n, _)| !n.contains("YNAB")).map(|(_, &c)| c).collect();
        slots.sort_unstable();
        assert_eq!(slots, vec![0, 1, 2, 3], "current accounts take the first colours");
        assert_eq!(colours["Maple Chequing (YNAB)"], 4);
    }
}
