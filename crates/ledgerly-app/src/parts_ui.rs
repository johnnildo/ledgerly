//! The Split dialog: one line per category, amounts typed without a sign (they go the same way
//! as the transaction). The last line takes what is left until it is typed into.

use crate::categories::{UNGROUPED, split_name};
use crate::controller::{AppState, after_import, reselect};
use crate::register::{money, pretty_date};
use crate::applog::logged;
use crate::{AppWindow, PartRow};
use ledgerly_core::splits::Part;
use ledgerly_core::{SPLIT, is_built_in, money::parse_cents};
use slint::{Model, VecModel};
use std::rc::Rc;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Line {
    pub category: String,
    pub memo: String,
    /// Always positive: the size of the part.
    pub cents: i64,
}

pub struct PartsEdit {
    pub tx_id: Option<String>,
    /// The transaction's amount, without its sign, and the sign.
    total: i64,
    sign: i64,
    pub lines: Vec<Line>,
    /// The last line follows what the others leave.
    auto_last: bool,
    pub model: Rc<VecModel<PartRow>>,
}

impl Default for PartsEdit {
    fn default() -> Self {
        Self { tx_id: None, total: 0, sign: -1, lines: Vec::new(), auto_last: true, model: Rc::new(VecModel::default()) }
    }
}

/// "12.34" for 1234 cents.
fn plain(cents: i64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

fn row(line: &Line) -> PartRow {
    let (parent, name) = split_name(&line.category);
    PartRow {
        category_parent: if parent == UNGROUPED { "".into() } else { parent.into() },
        category_name: name.into(),
        amount: if line.cents == 0 { "".into() } else { plain(line.cents).into() },
        memo: line.memo.as_str().into(),
    }
}

impl PartsEdit {
    fn left(&self) -> i64 {
        self.total - self.lines.iter().map(|l| l.cents).sum::<i64>()
    }

    /// The last line takes the rest, while it follows the others.
    fn settle(&mut self) {
        if self.auto_last && !self.lines.is_empty() {
            let others: i64 = self.lines[..self.lines.len() - 1].iter().map(|l| l.cents).sum();
            let last = self.lines.len() - 1;
            self.lines[last].cents = self.total - others;
        }
    }

    pub fn parts(&self) -> anyhow::Result<Vec<Part>> {
        for l in &self.lines {
            anyhow::ensure!(!l.category.is_empty(), "every line needs a category");
            anyhow::ensure!(l.cents > 0, "every line needs an amount above zero");
        }
        anyhow::ensure!(self.left() == 0, "the lines add up to {}, not {}", money(self.total - self.left()).trim_start_matches('+'), money(self.total).trim_start_matches('+'));
        Ok(self.lines.iter().map(|l| Part { category: l.category.clone(), memo: l.memo.clone(), amount_cents: self.sign * l.cents }).collect())
    }
}

fn push_all(app: &AppWindow, st: &AppState) {
    st.parts.model.set_vec(st.parts.lines.iter().map(row).collect::<Vec<_>>());
    push_left(app, st);
}

/// Updates one line on screen without rebuilding the others (a field being typed in keeps its
/// cursor).
fn push_line(app: &AppWindow, st: &AppState, i: usize) {
    if let Some(line) = st.parts.lines.get(i) {
        st.parts.model.set_row_data(i, row(line));
    }
    push_left(app, st);
}

fn push_left(app: &AppWindow, st: &AppState) {
    let p = &st.parts;
    let left = p.left();
    let (text, ok) = if left == 0 && p.lines.iter().all(|l| l.cents > 0) {
        ("The lines add up to the transaction.".to_string(), true)
    } else if left > 0 {
        (format!("{} left to assign.", money(left).trim_start_matches('+')), false)
    } else if left < 0 {
        (format!("The lines are {} over the transaction.", money(-left).trim_start_matches('+')), false)
    } else {
        ("Every line needs an amount.".to_string(), false)
    };
    app.set_parts_left(text.into());
    app.set_parts_left_ok(ok);
}

pub fn start(app: &AppWindow, st: &mut AppState, index: usize) {
    let Some(mut tx) = st.register.tx_at(index).cloned() else { return };
    // A part opens the split it belongs to.
    if let Some(parent) = st.register.split_parent(&tx.id).map(str::to_string) {
        match st.register.by_id().get(parent.as_str()) {
            Some(p) => tx = (*p).clone(),
            None => return,
        }
    }
    if st.register.link_of(&tx.id).is_some() {
        crate::notice::show(&app, "A linked transfer cannot be split; give it another category first.".into());
        return;
    }
    if tx.amount_cents == 0 {
        crate::notice::show(&app, "A $0.00 transaction has nothing to split.".into());
        return;
    }
    let existing = match st.db.split_parts(&tx.id) {
        Ok(p) => p,
        Err(e) => return crate::notice::show(&app, format!("Could not read the split: {e:#}").into()),
    };
    if existing.is_empty() && tx.category.eq_ignore_ascii_case(SPLIT) {
        crate::notice::show(&app, "This split came from an older import; its parts are separate rows already.".into());
        return;
    }
    let total = tx.amount_cents.abs();
    let lines = if existing.is_empty() {
        // The row's own category starts the first line, unless it cannot hold a part.
        let own = if tx.category.is_empty() || is_built_in(&tx.category) || !st.picker.contains(&tx.category) { String::new() } else { tx.category.clone() };
        vec![Line { category: own, ..Line::default() }, Line::default()]
    } else {
        existing.into_iter().map(|p| Line { category: p.category, memo: p.memo, cents: p.amount_cents.abs() }).collect()
    };
    let has_parts = lines.iter().any(|l| l.cents != 0);
    st.parts.tx_id = Some(tx.id.clone());
    st.parts.total = total;
    st.parts.sign = tx.amount_cents.signum();
    st.parts.lines = lines;
    st.parts.auto_last = !has_parts;
    st.parts.settle();
    app.set_parts_title(format!("Split \"{}\"", if tx.payee.is_empty() { "transaction" } else { tx.payee.as_str() }).into());
    let direction = if tx.amount_cents < 0 { "money out" } else { "money in" };
    app.set_parts_subtitle(format!("{} · {} · {} ({direction})", pretty_date(&tx.date), tx.account, money(tx.amount_cents)).into());
    app.set_parts_existing(has_parts);
    app.set_parts_message("".into());
    app.set_parts_line(-1);
    push_all(app, st);
    app.set_parts_open(true);
}

pub fn amount_edited(app: &AppWindow, st: &mut AppState, i: usize, text: &str) {
    let Some(_) = st.parts.lines.get(i) else { return };
    let cents = match parse_cents(&text.replace(['−', '-', '+'], "")) {
        Ok(c) => c.abs(),
        Err(_) => {
            app.set_parts_message(format!("\"{text}\" is not an amount like 9.09.").into());
            return;
        }
    };
    app.set_parts_message("".into());
    let last = st.parts.lines.len() - 1;
    if i == last {
        st.parts.auto_last = false;
    }
    st.parts.lines[i].cents = cents;
    st.parts.settle();
    if st.parts.auto_last {
        push_line(app, st, last);
    } else {
        push_left(app, st);
    }
}

pub fn memo_edited(st: &mut AppState, i: usize, text: &str) {
    if let Some(l) = st.parts.lines.get_mut(i) {
        l.memo = text.to_string();
    }
}

pub fn category_picked(app: &AppWindow, st: &mut AppState, i: usize, name: &str) {
    if name.is_empty() || is_built_in(name) {
        app.set_parts_message("A line needs a category of its own (not a transfer).".into());
        return;
    }
    if let Some(l) = st.parts.lines.get_mut(i) {
        l.category = name.to_string();
        app.set_parts_message("".into());
        push_line(app, st, i);
    }
}

pub fn add_line(app: &AppWindow, st: &mut AppState) {
    // The line that followed the rest keeps what it has; the new one takes the rest now.
    let left = st.parts.left().max(0);
    st.parts.lines.push(Line { cents: left, ..Line::default() });
    st.parts.auto_last = true;
    st.parts.settle();
    push_all(app, st);
}

pub fn remove_line(app: &AppWindow, st: &mut AppState, i: usize) {
    if st.parts.lines.len() <= 2 || i >= st.parts.lines.len() {
        return;
    }
    st.parts.lines.remove(i);
    st.parts.auto_last = true;
    st.parts.settle();
    push_all(app, st);
}

pub fn save(app: &AppWindow, st: &mut AppState) {
    let Some(id) = st.parts.tx_id.clone() else { return };
    let result = st.parts.parts().and_then(|parts| {
        let n = parts.len();
        st.db.split_transaction(&id, &parts).map(|_| n)
    });
    match result {
        Ok(n) => {
            app.set_parts_open(false);
            st.parts.tx_id = None;
            after_import(app, st);
            reselect(app, st, &id);
            crate::notice::show(&app, format!("Split into {n} parts.").into());
        }
        Err(e) => app.set_parts_message(logged(format!("{e:#}")).into()),
    }
}

pub fn unsplit(app: &AppWindow, st: &mut AppState) {
    let Some(id) = st.parts.tx_id.clone() else { return };
    match st.db.unsplit_transaction(&id) {
        Ok(()) => {
            app.set_parts_open(false);
            st.parts.tx_id = None;
            after_import(app, st);
            reselect(app, st, &id);
            crate::notice::show(&app, "No longer split; it has no category now.".into());
        }
        Err(e) => app.set_parts_message(logged(format!("{e:#}")).into()),
    }
}

/// The category a line has, for the picker to tick.
pub fn line_category(st: &AppState, i: usize) -> String {
    st.parts.lines.get(i).map(|l| l.category.clone()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(total: i64, lines: &[i64]) -> PartsEdit {
        PartsEdit {
            total,
            lines: lines.iter().map(|&c| Line { category: "X".into(), cents: c, ..Line::default() }).collect(),
            ..PartsEdit::default()
        }
    }

    #[test]
    fn the_last_line_takes_the_rest_until_typed_into() {
        let mut p = edit(3_126, &[1_027, 0]);
        p.settle();
        assert_eq!(p.lines[1].cents, 2_099);
        assert_eq!(p.parts().unwrap().iter().map(|x| x.amount_cents).collect::<Vec<_>>(), [-1_027, -2_099]);
        p.auto_last = false;
        p.lines[1].cents = 2_000;
        p.settle();
        assert_eq!(p.left(), 99);
        assert!(p.parts().is_err(), "does not add up");
    }

    #[test]
    fn plain_amounts_have_two_decimals() {
        assert_eq!(plain(1_027), "10.27");
        assert_eq!(plain(5), "0.05");
    }
}
