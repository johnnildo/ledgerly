//! Labels in the window: the picker that puts them on Register rows, the Register filtered on
//! one, Reports → Labels, renaming and deleting, and the Budget's labels left out.

use crate::applog::logged;
use crate::controller::{AppState, Shared};
use crate::register::{money, pretty_date};
use crate::{AppWindow, LabelLine, LabelPart, LabelPick, LabelsUi};
use chrono::NaiveDate;
use ledgerly_core::labels::Summary;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::collections::HashMap;

#[derive(Default)]
pub struct LabelsState {
    /// The transactions the picker acts on.
    targets: Vec<String>,
    /// The label picked on Reports → Labels.
    selected: Option<i64>,
}

/// "12 Mar – 30 Sep 2026", "28 Dec 2025 – 4 Jan 2026", "12 Mar 2026".
pub fn span(first: Option<&str>, last: Option<&str>) -> String {
    let parse = |d: Option<&str>| d.and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
    match (parse(first), parse(last)) {
        (Some(a), Some(b)) if a == b => pretty_date(&a.to_string()),
        (Some(a), Some(b)) if a.format("%Y").to_string() == b.format("%Y").to_string() => {
            format!("{} – {}", a.format("%-d %b"), b.format("%-d %b %Y"))
        }
        (Some(a), Some(b)) => format!("{} – {}", a.format("%-d %b %Y"), b.format("%-d %b %Y")),
        _ => "no transactions".into(),
    }
}

fn rows_text(n: usize) -> String {
    if n == 1 { "1 transaction".into() } else { format!("{n} transactions") }
}

/// Labels in the report's order: the most recent first, each followed by the labels inside it.
fn ordered(all: &[Summary]) -> Vec<(usize, &Summary)> {
    let mut children: HashMap<Option<i64>, Vec<&Summary>> = HashMap::new();
    for s in all {
        children.entry(s.inside).or_default().push(s);
    }
    for list in children.values_mut() {
        list.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    }
    fn walk<'a>(at: Option<i64>, depth: usize, children: &HashMap<Option<i64>, Vec<&'a Summary>>, out: &mut Vec<(usize, &'a Summary)>) {
        for s in children.get(&at).into_iter().flatten() {
            out.push((depth, s));
            walk(Some(s.id), depth + 1, children, out);
        }
    }
    let mut out = Vec::new();
    walk(None, 0, &children, &mut out);
    // Each label's rows are never all inside itself, so nothing is missed; but should two labels
    // ever point at each other, list them anyway.
    for s in all {
        if !out.iter().any(|(_, o)| o.id == s.id) {
            out.push((0, s));
        }
    }
    out
}

fn parts(list: Vec<(String, i64)>) -> Vec<LabelPart> {
    let most = list.iter().map(|(_, c)| c.abs()).max().unwrap_or(0).max(1);
    list.into_iter()
        .map(|(name, c)| LabelPart { name: name.into(), amount: money(c).into(), share: c.abs() as f32 / most as f32, positive: c > 0 })
        .collect()
}

/// Reports → Labels, read again.
pub fn push_report(app: &AppWindow, st: &mut AppState) {
    let ui = app.global::<LabelsUi>();
    let all = match st.db.label_summaries() {
        Ok(all) => all,
        Err(e) => {
            ui.set_subtitle(logged(format!("Could not read the labels: {e:#}")).into());
            return;
        }
    };
    if st.labels.selected.is_some_and(|id| !all.iter().any(|s| s.id == id)) {
        st.labels.selected = None;
    }
    let lines: Vec<LabelLine> = ordered(&all)
        .into_iter()
        .map(|(depth, s)| LabelLine {
            id: s.id as i32,
            name: s.name.as_str().into(),
            depth: depth.min(3) as i32,
            dates: span(s.first.as_deref(), s.last.as_deref()).into(),
            rows: s.rows.to_string().into(),
            total: money(s.total).into(),
            positive: s.total > 0,
            excluded: s.excluded,
        })
        .collect();
    let n = all.len();
    ui.set_subtitle(match n {
        0 => "Group transactions by trip or event, across categories".into(),
        1 => "1 label".into(),
        _ => format!("{n} labels").into(),
    });
    ui.set_lines(ModelRc::new(VecModel::from(lines)));
    ui.set_selected(st.labels.selected.map_or(-1, |id| id as i32));
    let Some(s) = st.labels.selected.and_then(|id| all.iter().find(|s| s.id == id)) else { return };
    ui.set_d_name(s.name.as_str().into());
    ui.set_d_dates(span(s.first.as_deref(), s.last.as_deref()).into());
    ui.set_d_rows(rows_text(s.rows).into());
    ui.set_d_total(money(s.total).into());
    ui.set_d_positive(s.total > 0);
    ui.set_d_excluded(s.excluded);
    let b = st.db.label_breakdown(s.id).unwrap_or_default();
    let categories = b.categories.into_iter().map(|(c, v)| (if c.is_empty() { "Uncategorised".into() } else { c.replace(':', " · ") }, v)).collect();
    ui.set_d_categories(ModelRc::new(VecModel::from(parts(categories))));
    ui.set_d_months(ModelRc::new(VecModel::from(parts(b.months.into_iter().map(|(m, v)| (m.label(), v)).collect()))));
}

/// The picker's rows for the current targets and search.
fn push_pick(app: &AppWindow, st: &AppState) {
    let ui = app.global::<LabelsUi>();
    let typed = ui.get_pick_filter().split_whitespace().collect::<Vec<_>>().join(" ");
    let needle = typed.to_lowercase();
    let labels = st.db.labels().unwrap_or_default();
    let rows: Vec<LabelPick> = labels
        .iter()
        .filter(|l| needle.is_empty() || l.name.to_lowercase().contains(&needle))
        .map(|l| {
            let on = st.labels.targets.iter().filter(|t| st.register.own_labels(t).contains(&l.id)).count();
            let state = if on == 0 { 0 } else if on == st.labels.targets.len() { 2 } else { 1 };
            LabelPick { id: l.id as i32, name: l.name.as_str().into(), state }
        })
        .collect();
    let exists = labels.iter().any(|l| l.name.eq_ignore_ascii_case(&typed));
    ui.set_pick_create(if typed.is_empty() || exists { "".into() } else { typed.into() });
    ui.set_pick_rows(ModelRc::new(VecModel::from(rows)));
}

/// After labels changed: the Register's rows and filter, and the picker if it is open.
fn after_change(app: &AppWindow, st: &mut AppState) {
    match st.register.reload(&st.db) {
        Ok(took) => crate::controller::push_register(app, st, took),
        Err(e) => crate::notice::show(app, logged(format!("Could not reload: {e:#}")).into()),
    }
    app.global::<LabelsUi>().set_reg_filter(st.register.label_name().unwrap_or("").into());
    if app.global::<LabelsUi>().get_pick_open() {
        push_pick(app, st);
    }
}

/// Puts the label on every target, or takes it off when they all have it.
fn toggle(app: &AppWindow, st: &mut AppState, id: i64, force_on: bool) {
    let targets = st.labels.targets.clone();
    let all = !targets.is_empty() && targets.iter().all(|t| st.register.own_labels(t).contains(&id));
    let on = force_on || !all;
    let name = st.db.labels().unwrap_or_default().into_iter().find(|l| l.id == id).map(|l| l.name).unwrap_or_default();
    let message = match st.db.set_label(&targets, id, on) {
        Ok(_) if on => format!("\"{name}\" on {}.", rows_text(targets.len())),
        Ok(_) => format!("\"{name}\" taken off {}.", rows_text(targets.len())),
        Err(e) => logged(format!("Could not change the label: {e:#}")),
    };
    after_change(app, st);
    crate::notice::show(app, message.into());
}

fn create(app: &AppWindow, st: &mut AppState) {
    let ui = app.global::<LabelsUi>();
    let name = ui.get_pick_create().to_string();
    match st.db.add_label(&name) {
        Ok(id) => {
            ui.set_pick_filter("".into());
            toggle(app, st, id, true);
        }
        Err(e) => crate::notice::show(app, logged(format!("Could not add the label: {e:#}")).into()),
    }
}

/// Shows only the rows of this label on the Register (None: every row).
pub fn filter_register(app: &AppWindow, st: &mut AppState, label: Option<i64>) {
    st.register.label = label;
    let took = st.register.refresh();
    crate::controller::push_register(app, st, took);
    app.global::<LabelsUi>().set_reg_filter(st.register.label_name().unwrap_or("").into());
}

/// After the labels left out of the budget changed.
fn budget_changed(app: &AppWindow, st: &mut AppState) {
    match st.db.budget_data() {
        Ok(d) => st.budget.data = d,
        Err(e) => crate::notice::show(app, logged(format!("Could not read the budget: {e:#}")).into()),
    }
    crate::controller::push_budget(app, st);
}

pub fn wire(app: &AppWindow, state: &Shared) {
    let ui = app.global::<LabelsUi>();

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_pick_start(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let marked = st.register.marked_txs();
        let txs = if marked.len() >= 2 {
            marked
        } else {
            usize::try_from(app.get_selected()).ok().and_then(|i| st.register.tx_at(i)).cloned().into_iter().collect()
        };
        let ui = app.global::<LabelsUi>();
        let Some(first) = txs.first() else {
            crate::notice::show(&app, "Pick a transaction first.".into());
            return;
        };
        ui.set_pick_title(if txs.len() == 1 { first.payee.as_str().into() } else { rows_text(txs.len()).into() });
        st.labels.targets = txs.into_iter().map(|t| t.id).collect();
        ui.set_pick_filter("".into());
        push_pick(&app, st);
        ui.set_pick_open(true);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_pick_filter_changed(move |_| {
        let Some(app) = weak.upgrade() else { return };
        push_pick(&app, &s.borrow());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_pick_toggle(move |id| {
        let Some(app) = weak.upgrade() else { return };
        toggle(&app, &mut s.borrow_mut(), id as i64, false);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_pick_create_clicked(move || {
        let Some(app) = weak.upgrade() else { return };
        create(&app, &mut s.borrow_mut());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_pick_accept(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let ui = app.global::<LabelsUi>();
        if ui.get_pick_create() != "" {
            create(&app, &mut st);
        } else if let Some(only) = Some(ui.get_pick_rows()).filter(|r| slint::Model::row_count(r) == 1).and_then(|r| slint::Model::row_data(&r, 0)) {
            toggle(&app, &mut st, only.id as i64, false);
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_reg_filter_set(move |name| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let id = st.register.label_id(&name);
        filter_register(&app, &mut st, id);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_reg_filter_clear(move || {
        let Some(app) = weak.upgrade() else { return };
        filter_register(&app, &mut s.borrow_mut(), None);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_shown(move || {
        let Some(app) = weak.upgrade() else { return };
        push_report(&app, &mut s.borrow_mut());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_select(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.labels.selected = Some(id as i64);
        push_report(&app, &mut st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_show_in_register(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(id) = st.labels.selected else { return };
        // Every row of the label: no search, no account picked, categorised or not.
        st.register.accounts = None;
        st.register.uncategorised_only = false;
        app.set_reg_search("".into());
        st.register.set_filter("");
        st.register.clear_marks();
        filter_register(&app, st, Some(id));
        crate::controller::push_side_accounts(&app, st);
        app.set_selected(-1);
        app.set_page(0);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_exclude_toggled(move |on| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(id) = st.labels.selected else { return };
        let mut ids: Vec<i64> = st.db.excluded_labels().unwrap_or_default().into_iter().filter(|&l| l != id).collect();
        if on {
            ids.push(id);
        }
        if let Err(e) = st.db.set_excluded_labels(&ids) {
            crate::notice::show(&app, logged(format!("Could not save it: {e:#}")).into());
        }
        budget_changed(&app, st);
        push_report(&app, st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_rename_start(move || {
        let Some(app) = weak.upgrade() else { return };
        let st = s.borrow();
        let ui = app.global::<LabelsUi>();
        let Some(id) = st.labels.selected else { return };
        let name = st.db.labels().unwrap_or_default().into_iter().find(|l| l.id == id).map(|l| l.name).unwrap_or_default();
        ui.set_edit_name(name.into());
        ui.set_dialog_message("".into());
        ui.set_delete_pending(false);
        ui.set_dialog_open(true);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_rename(move |name| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let ui = app.global::<LabelsUi>();
        let Some(id) = st.labels.selected else { return };
        match st.db.rename_label(id, &name) {
            Ok(()) => {
                ui.set_dialog_open(false);
                after_change(&app, st);
                budget_changed(&app, st);
                push_report(&app, st);
                crate::notice::show(&app, "Label renamed.".into());
            }
            Err(e) => ui.set_dialog_message(format!("{}.", capitalise(&format!("{e:#}"))).into()),
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_delete_start(move || {
        let Some(app) = weak.upgrade() else { return };
        let st = s.borrow();
        let ui = app.global::<LabelsUi>();
        let Some(id) = st.labels.selected else { return };
        let rows = st.db.label_summaries().unwrap_or_default().into_iter().find(|l| l.id == id).map_or(0, |l| l.rows);
        if !ui.get_dialog_open() {
            let name = st.db.labels().unwrap_or_default().into_iter().find(|l| l.id == id).map(|l| l.name).unwrap_or_default();
            ui.set_edit_name(name.into());
            ui.set_dialog_open(true);
        }
        ui.set_delete_pending(true);
        ui.set_dialog_message(format!("It comes off {}; they keep their categories.", rows_text(rows)).into());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_delete_confirm(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let ui = app.global::<LabelsUi>();
        let Some(id) = st.labels.selected.take() else { return };
        let message = match st.db.delete_label(id) {
            Ok(n) => format!("Label deleted; it came off {}.", rows_text(n)),
            Err(e) => logged(format!("Could not delete the label: {e:#}")),
        };
        ui.set_dialog_open(false);
        ui.set_delete_pending(false);
        after_change(&app, st);
        budget_changed(&app, st);
        push_report(&app, st);
        crate::notice::show(&app, message.into());
    });

    let weak = app.as_weak();
    ui.on_dialog_close(move || {
        let Some(app) = weak.upgrade() else { return };
        let ui = app.global::<LabelsUi>();
        ui.set_dialog_open(false);
        ui.set_delete_pending(false);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_budget_include_all(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        if let Err(e) = st.db.set_excluded_labels(&[]) {
            crate::notice::show(&app, logged(format!("Could not save it: {e:#}")).into());
        }
        budget_changed(&app, st);
        crate::notice::show(&app, "Every label counts in the budget again.".into());
    });
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(id: i64, name: &str, last: &str, inside: Option<i64>) -> Summary {
        Summary { id, name: name.into(), rows: 1, first: Some(last.into()), last: Some(last.into()), total: 0, inside, excluded: false }
    }

    #[test]
    fn spans_read_well() {
        assert_eq!(span(Some("2026-03-12"), Some("2026-09-30")), "12 Mar – 30 Sep 2026");
        assert_eq!(span(Some("2025-12-28"), Some("2026-01-04")), "28 Dec 2025 – 4 Jan 2026");
        assert_eq!(span(Some("2026-03-12"), Some("2026-03-12")), "12 Mar 2026");
        assert_eq!(span(None, None), "no transactions");
    }

    #[test]
    fn labels_inside_others_follow_them() {
        let all = [
            summary(1, "Mom 2026", "2026-09-30", None),
            summary(2, "Mom's emergency trip", "2026-04-02", Some(1)),
            summary(3, "Mom's final days", "2026-09-30", Some(1)),
            summary(4, "Las Vegas wedding", "2025-06-09", None),
        ];
        let order: Vec<(usize, i64)> = ordered(&all).into_iter().map(|(d, s)| (d, s.id)).collect();
        assert_eq!(order, vec![(0, 1), (1, 3), (1, 2), (0, 4)]);
    }
}
