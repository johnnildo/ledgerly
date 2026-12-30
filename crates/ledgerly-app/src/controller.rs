//! Connects the Slint window to the database: owns the app state, pushes it into the UI and
//! handles every callback. The UI never talks to SQLite directly.

use crate::AppWindow;
use crate::applog::logged;
use crate::accounts::{Accounts, balance};
use crate::budget::{Budget, Detail, Move};
use crate::{BillsUi, BudgetUi, CashflowUi, ImportUi};
use crate::categories::{Categories, PendingMerge, split_name};
use crate::picker::Picker;
use crate::register::{Register, format_count, money};
use ledgerly_core::{Db, Kind, Month, NewBill, Rename, Tx, UNCATEGORISED};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{cell::RefCell, collections::HashMap, path::{Path, PathBuf}, rc::Rc, time::Duration};

pub struct AppState {
    pub db: Db,
    pub register: Register,
    pub categories: Categories,
    pub picker: Picker,
    pub accounts: Accounts,
    /// Folder holding attachment files.
    pub attachments_dir: PathBuf,
    /// Transaction whose attachments panel is open.
    pub att_tx: Option<String>,
    /// Rendered PDF pages for previews and thumbnails.
    pub previews_dir: PathBuf,
    /// Attachments page: search words (lower case) and sort direction by transaction date.
    pub all_filter: String,
    pub all_ascending: bool,
    /// Attachments page: only files on no transaction.
    pub all_unattached: bool,
    /// The Attachments page's transaction picker: search words (lower case).
    pub tx_pick_filter: String,
    /// A background thread is rendering PDF thumbnails for the Attachments page.
    pub thumbs_running: bool,
    pub budget: Budget,
    /// The bill editor's account and category choices, as listed.
    pub bill_accounts: Vec<String>,
    pub bill_categories: Vec<String>,
    /// Zoom on top of the desktop's scale (1.0 = 100%).
    pub zoom: f32,
    /// Where the zoom is remembered; None in the headless check, so it never touches yours.
    pub zoom_file: Option<PathBuf>,
    /// Cashflow page: the account shown, the accounts offered, the period (index into HORIZONS).
    pub cashflow_account: String,
    pub cashflow_accounts: Vec<String>,
    pub cashflow_horizon: usize,
    /// Bill editor: the accounts a settle-up can pay out (after "Fixed amount"), and the
    /// categories offered as shared for the chosen one.
    /// What each "Amount is" choice means: (0 fixed / 1 settles / 2 pays the statement of, account).
    pub bill_kinds: Vec<(i32, String)>,
    pub bill_shared: Vec<SharedChoice>,
    pub imports: Imports,
    pub splitwise: crate::splitwise_ui::SwState,
    pub sync: crate::sync_ui::SyncState,
    pub reports: crate::reports_ui::ReportsState,
    /// The transaction the delete confirmation is about.
    pub delete_tx: Option<String>,
    /// The picked rows being deleted together, instead of `delete_tx`.
    pub delete_many: Vec<String>,
    /// The transaction being edited.
    pub edit_tx: Option<String>,
    /// A transfer waiting for its other side to be picked: (row, account, candidate ids).
    pub link_pending: Option<(String, String, Vec<String>)>,
    /// The category the delete confirmation is about.
    pub delete_category: Option<i64>,
    /// An account rename that would merge it into another: (id, from, new name, into).
    pub account_merge: Option<(i64, String, String, String)>,
    /// The Split dialog's lines.
    pub parts: crate::parts_ui::PartsEdit,
    pub labels: crate::labels_ui::LabelsState,
    pub links: crate::links_ui::LinksState,
}

/// One line of the bill editor's shared categories.
pub struct SharedChoice {
    pub category_id: i64,
    pub name: String,
    pub shared: bool,
    pub auto: i64,
    pub usual: String,
}

pub type Shared = Rc<RefCell<AppState>>;

fn transactions(n: i64) -> String {
    if n == 1 { "1 transaction".into() } else { format!("{n} transactions") }
}

/// Creates the window and wires it to the database; shared by the real and headless runs.
pub fn build(db_path: &Path, attachments_dir: &Path) -> anyhow::Result<(AppWindow, Shared)> {
    let state: Shared = Rc::new(RefCell::new(AppState {
        db: Db::open(db_path)?,
        register: Register::new(),
        categories: Categories::new(),
        picker: Picker::new(),
        accounts: Accounts::new(),
        attachments_dir: attachments_dir.to_path_buf(),
        att_tx: None,
        previews_dir: ledgerly_core::paths::cache_dir()?.join("previews"),
        all_filter: String::new(),
        all_ascending: false,
        all_unattached: false,
        tx_pick_filter: String::new(),
        thumbs_running: false,
        budget: Budget::new(Month::today()),
        bill_accounts: Vec::new(),
        bill_categories: Vec::new(),
        zoom: 1.0,
        zoom_file: None,
        cashflow_account: String::new(),
        cashflow_accounts: Vec::new(),
        cashflow_horizon: 1,
        bill_kinds: Vec::new(),
        bill_shared: Vec::new(),
        imports: Imports::default(),
        splitwise: Default::default(),
        sync: crate::sync_ui::SyncState { db_path: db_path.to_path_buf(), attachments_dir: attachments_dir.to_path_buf(), ..Default::default() },
        reports: Default::default(),
        delete_tx: None,
        delete_many: Vec::new(),
        edit_tx: None,
        link_pending: None,
        delete_category: None,
        account_merge: None,
        parts: Default::default(),
        labels: Default::default(),
        links: Default::default(),
    }));
    let app = AppWindow::new()?;
    {
        let mut guard = state.borrow_mut();
        let st = &mut *guard;
        let took = reload_all(st)?;
        app.set_rows(ModelRc::from(st.register.model.clone()));
        app.set_cat_rows(ModelRc::from(st.categories.model.clone()));
        app.set_picker_rows(ModelRc::from(st.picker.model.clone()));
        app.set_acc_rows(ModelRc::from(st.accounts.model.clone()));
        push_accounts(&app, st);
        push_register(&app, st, took);
        push_categories(&app, st);
        st.budget.data = st.db.budget_data()?;
        app.global::<BudgetUi>().set_month_labels(ModelRc::new(VecModel::from(Budget::month_labels())));
        app.global::<BillsUi>().set_repeats(ModelRc::new(VecModel::from(
            crate::bills::REPEATS.iter().map(|(l, _, _)| slint::SharedString::from(*l)).collect::<Vec<_>>(),
        )));
        push_upcoming(&app, st);
        // The window opens on the Budget page; `changed page` only fires on later switches.
        push_budget(&app, st);
    }
    wire_register(&app, &state);
    wire_categories(&app, &state);
    wire_picker(&app, &state);
    wire_accounts(&app, &state);
    wire_attachments(&app, &state);
    wire_budget(&app, &state);
    wire_bills(&app, &state);
    wire_cashflow(&app, &state);
    wire_imports(&app, &state);
    wire_splitwise(&app, &state);
    wire_reports(&app, &state);
    wire_delete(&app, &state);
    wire_marks(&app, &state);
    wire_transfers(&app, &state);
    wire_edit(&app, &state);
    wire_parts(&app, &state);
    wire_link(&app, &state);
    crate::labels_ui::wire(&app, &state);
    crate::links_ui::wire(&app, &state);
    crate::splitwise_ui::push_ready(&app, &state.borrow());
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_zoom(move |step| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let z = if step == 0 { 1.0 } else { ((st.zoom + 0.1 * step as f32) * 10.0).round() / 10.0 };
        set_zoom(&app, &mut st, z);
    });
    Ok((app, state))
}

/// Re-reads everything that depends on the categories table; returns the register's refresh time.
fn reload_all(st: &mut AppState) -> anyhow::Result<Duration> {
    st.categories.reload(&st.db)?;
    let took = st.register.reload(&st.db)?;
    st.picker.set_categories(st.register.active_names(), st.db.ordering()?);
    st.picker.set_accounts(st.db.accounts()?.into_iter().filter(|a| !a.archived).map(|a| a.name).collect());
    st.accounts.reload(&st.db)?;
    Ok(took)
}

/// After transactions came in from outside the Register (an import, a split): every page that
/// shows them.
pub fn after_import(app: &AppWindow, st: &mut AppState) {
    match reload_all(st) {
        Ok(took) => push_register(app, st, took),
        Err(e) => crate::notice::show(&app, format!("Could not reload: {e:#}").into()),
    }
    push_categories(app, st);
    push_accounts(app, st);
    push_upcoming(app, st);
    crate::splitwise_ui::push_ready(app, st);
}

/// After the database itself was swapped or reopened (Dropbox): everything is read again.
pub fn reload_pages(app: &AppWindow, st: &mut AppState) {
    after_import(app, st);
    if let Ok(d) = st.db.budget_data() {
        st.budget.data = d;
    }
    push_budget(app, st);
}

pub(crate) fn push_register(app: &AppWindow, st: &AppState, took: Duration) {
    let s = st.register.stats();
    app.set_sort_column(st.register.sort_column);
    app.set_sort_ascending(st.register.sort_ascending);
    app.set_subtitle(st.register.subtitle().into());
    app.set_shown(format!("{} of {}", format_count(s.shown), format_count(s.total)).into());
    app.set_stat_count(format_count(s.shown).into());
    app.set_stat_in(money(s.money_in).into());
    app.set_stat_out(money(s.money_out).into());
    app.set_stat_net(money(s.money_in + s.money_out).into());
    app.set_stat_net_positive(s.money_in + s.money_out >= 0);
    app.set_uncategorised_count(st.register.uncategorised() as i32);
    app.set_reg_uncategorised_only(st.register.uncategorised_only);
    app.set_perf(format!("refreshed in {:.1} ms", took.as_secs_f64() * 1000.0).into());
    push_marks(app, st);
}

/// How many rows are picked and what they add up to.
fn push_marks(app: &AppWindow, st: &AppState) {
    let txs = st.register.marked_txs();
    let total: i64 = txs.iter().map(|t| t.amount_cents).sum();
    app.set_mark_count(txs.len() as i32);
    app.set_mark_total(money(total).into());
    app.set_mark_positive(total > 0);
}

fn push_accounts(app: &AppWindow, st: &AppState) {
    let t = st.accounts.totals();
    app.set_acc_summary(format!("{} open · {} archived", t.open, t.archived).into());
    app.set_acc_assets(balance(t.assets).into());
    app.set_acc_debts(balance(t.debts).into());
    app.set_acc_net(balance(t.assets + t.debts).into());
    app.set_acc_net_positive(t.assets + t.debts >= 0);
    app.set_acc_sort_column(st.accounts.sort_column);
    app.set_acc_sort_ascending(st.accounts.sort_ascending);
    push_side_accounts(app, st);
}

pub(crate) fn push_side_accounts(app: &AppWindow, st: &AppState) {
    let picked = st.register.accounts.as_ref();
    app.set_side_accounts(ModelRc::new(VecModel::from(st.accounts.side_rows(picked, app.get_side_show_archived()))));
    app.set_side_all(picked.is_none());
    app.set_side_archived_count(st.accounts.archived_count() as i32);
}

/// After the sidebar's account selection changed: the register shows those accounts.
fn after_account_pick(app: &AppWindow, st: &mut AppState) {
    let took = st.register.refresh();
    app.set_selected(-1);
    app.set_list_viewport_y(0.0);
    push_register(app, st, took);
    push_side_accounts(app, st);
}

fn push_categories(app: &AppWindow, st: &AppState) {
    app.set_cat_summary(st.categories.summary().into());
}

/// After any change to categories: reload both pages, keep `select` selected, show `message`.
fn after_category_change(app: &AppWindow, st: &mut AppState, select: Option<i64>, mut message: String) {
    st.categories.pending_merge = None;
    st.delete_category = None;
    app.set_cat_delete_pending(false);
    match reload_all(st) {
        Ok(took) => {
            push_register(app, st, took);
            push_categories(app, st);
        }
        Err(e) => message = logged(format!("Could not reload: {e:#}")),
    }
    let row = select.and_then(|id| st.categories.row_of(id));
    app.set_cat_selected(row.map_or(-1, |r| r as i32));
    let name = select.and_then(|id| st.categories.get(id)).map(|c| c.name.clone()).unwrap_or_default();
    app.set_cat_edit_name(if row.is_some() { name.into() } else { "".into() });
    app.set_selected(-1);
    app.set_cat_message("".into());
    app.set_cat_merge_pending(false);
    // Done: the dialog closes and the toast says what changed. The budget lists categories too.
    app.set_cat_dialog_open(false);
    after_budget_change(app, st, Ok(String::new()));
    if !message.is_empty() {
        crate::notice::show(app, message.into());
    }
}

/// Opens the New category dialog, from the Categories page or a group on the Budget.
pub fn open_new_category(app: &AppWindow, st: &mut AppState, group: &str) {
    st.categories.pending_merge = None;
    st.delete_category = None;
    app.set_cat_delete_pending(false);
    app.set_cat_merge_pending(false);
    app.set_cat_selected(-1);
    app.set_cat_edit_name(if group.is_empty() { "".into() } else { format!("{group}:").into() });
    app.set_cat_message("".into());
    app.set_cat_dialog_open(true);
}

fn wire_register(app: &AppWindow, state: &Shared) {
    use ledgerly_core::export::Format;
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_filter_changed(move |text| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let took = st.register.set_filter(&text);
        app.set_selected(-1);
        app.set_list_viewport_y(0.0);
        push_register(&app, &st, took);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_export_copy(move || {
        let Some(app) = weak.upgrade() else { return };
        let done = s.borrow().register.export(Format::Tabs).and_then(|(text, n)| crate::clipboard::copy(text).map(|()| n));
        crate::notice::show(&app, match done {
            Ok(n) => format!("Copied {}. Paste into a spreadsheet.", transactions(n as i64)).into(),
            Err(e) => logged(format!("Not copied: {e:#}")).into(),
        });
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_export_file(move || {
        let name = s.borrow().register.csv_name(chrono::Local::now().date_naive());
        let weak = weak.clone();
        // The file chooser blocks, so it runs on its own thread (as for attachments).
        std::thread::spawn(move || {
            let Some(path) = rfd::FileDialog::new().set_title("Export the transactions shown").set_file_name(name).add_filter("CSV", &["csv"]).save_file() else { return };
            let _ = weak.upgrade_in_event_loop(move |app| app.invoke_export_picked(path.to_string_lossy().as_ref().into()));
        });
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_export_picked(move |path| {
        let Some(app) = weak.upgrade() else { return };
        let path = PathBuf::from(path.as_str());
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let done = s.borrow().register.export(Format::Csv).and_then(|(text, n)| {
            ledgerly_core::export::save(&path, &text)?;
            Ok(n)
        });
        crate::notice::show(&app, match done {
            Ok(n) => format!("Exported {} to {name}.", transactions(n as i64)).into(),
            Err(e) => logged(format!("{name} was not exported: {e:#}")).into(),
        });
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_sort_by(move |column| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let took = st.register.sort_by(column);
        app.set_selected(-1);
        app.set_list_viewport_y(0.0);
        push_register(&app, &st, took);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_category_picked(move |row, category| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(tx) = st.register.tx_at(row.max(0) as usize).cloned() else { return };
        // A transfer with an account: find or create its other side there.
        if let Some(account) = category.strip_prefix(crate::picker::TRANSFER_TO) {
            match st.db.transfer_candidates(&tx.id, account) {
                Ok(c) if !c.is_empty() => {
                    open_link_dialog(&app, st, &tx, account, c);
                    return;
                }
                Ok(_) => {}
                Err(e) => {
                    crate::notice::show(&app, format!("Could not link the transfer: {e:#}").into());
                    return;
                }
            }
            let message = match st.db.link_transfer(&tx.id, account) {
                Ok(ledgerly_core::transfers::Linked::Matched { date, .. }) => {
                    format!("Linked with the {} on {} in {account}.", money(-tx.amount_cents), crate::register::pretty_date(&date))
                }
                Ok(ledgerly_core::transfers::Linked::Created { .. }) => {
                    format!("Nothing matched in {account}, so the other side was added there: {} on {}.", money(-tx.amount_cents), crate::register::pretty_date(&tx.date))
                }
                Err(e) => logged(format!("Could not link the transfer: {e:#}")),
            };
            after_import(&app, st);
            reselect(&app, st, &tx.id);
            crate::notice::show(&app, message.into());
            return;
        }
        // No category: cleared, and a transfer link undone with it.
        if category.is_empty() {
            let result = match st.register.link_of(&tx.id) {
                Some(_) => st.db.unlink_transfer(&tx.id).map(|_| ()),
                None => Ok(()),
            }
            .and_then(|_| st.db.clear_transaction_category(&tx.id));
            after_import(&app, st);
            reselect(&app, st, &tx.id);
            crate::notice::show(&app, match result {
                Ok(()) => "No category now.".to_string(),
                Err(e) => logged(format!("Could not clear the category: {e:#}")),
            }
            .into());
            return;
        }
        // Another category takes a split apart.
        if st.register.is_split(&tx.id) {
            let result = st.categories_id(&category).and_then(|id| st.db.set_transaction_category(&tx.id, id));
            after_import(&app, st);
            reselect(&app, st, &tx.id);
            crate::notice::show(&app, match result {
                Ok(()) => format!("No longer split: all of it is under {category} now."),
                Err(e) => logged(format!("Could not change the category: {e:#}")),
            }
            .into());
            return;
        }
        // Another category undoes a transfer link; an other side Ledgerly created goes with it.
        if st.register.link_of(&tx.id).is_some() {
            let result = st.db.unlink_transfer(&tx.id).and_then(|removed| {
                let id = st.categories_id(&category)?;
                st.db.set_transaction_category(&tx.id, id)?;
                Ok(removed)
            });
            after_import(&app, st);
            reselect(&app, st, &tx.id);
            match result {
                Ok(true) => crate::notice::show(&app, "Not a transfer any more; the other side Ledgerly had added is gone.".into()),
                Ok(false) => crate::notice::show(&app, "Not a transfer any more; the other side stays, unlinked.".into()),
                Err(e) => crate::notice::show(&app, format!("Could not change the category: {e:#}").into()),
            }
            return;
        }
        let result = st
            .register
            .set_category(&st.db, row as usize, &category)
            // Counts on the Categories page changed too.
            .and_then(|_| st.categories.reload(&st.db));
        match result {
            Ok(()) => {
                push_categories(&app, st);
                app.set_uncategorised_count(st.register.uncategorised() as i32);
            }
            Err(e) => crate::notice::show(&app, format!("Could not change the category: {e:#}").into()),
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_side_account_only(move |name| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let name = name.to_string();
        // Clicking the only account shown goes back to all of them.
        let only_this = st.register.accounts.as_ref().is_some_and(|p| p.len() == 1 && p.contains(&name));
        st.register.accounts = if only_this { None } else { Some(std::iter::once(name).collect()) };
        after_account_pick(&app, &mut st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_side_account_toggle(move |name| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let mut picked = st.register.accounts.take().unwrap_or_default();
        if !picked.remove(name.as_str()) {
            picked.insert(name.to_string());
        }
        st.register.accounts = if picked.is_empty() { None } else { Some(picked) };
        after_account_pick(&app, &mut st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_side_accounts_all(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.register.accounts = None;
        after_account_pick(&app, &mut st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_side_refresh(move || {
        let Some(app) = weak.upgrade() else { return };
        push_side_accounts(&app, &s.borrow());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_reg_uncategorised_toggled(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.register.uncategorised_only = app.get_reg_uncategorised_only();
        let took = st.register.refresh();
        app.set_selected(-1);
        app.set_list_viewport_y(0.0);
        push_register(&app, &st, took);
    });
}

fn wire_categories(app: &AppWindow, state: &Shared) {
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_cat_select(move |row| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.categories.pending_merge = None;
        let id = usize::try_from(row).ok().and_then(|r| st.categories.id_at(r));
        let name = id.and_then(|id| st.categories.get(id)).map(|c| c.name.clone()).unwrap_or_default();
        app.set_cat_selected(if id.is_some() { row } else { -1 });
        app.set_cat_edit_name(name.into());
        app.set_cat_message("".into());
        app.set_cat_merge_pending(false);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_cat_filter_changed(move |text| {
        let Some(app) = weak.upgrade() else { return };
        s.borrow_mut().categories.set_filter(&text);
        app.set_cat_selected(-1);
        app.set_cat_edit_name("".into());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_cat_refresh(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.categories.show_archived = app.get_cat_show_archived();
        st.categories.refresh();
        app.set_cat_selected(-1);
        app.set_cat_edit_name("".into());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_cat_add(move |name| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        match st.db.add_category(&name) {
            Ok(id) => {
                let (parent, leaf) = split_name(name.trim());
                after_category_change(&app, st, Some(id), format!("Added \"{leaf}\" to {parent}. It is in the category dropdown now."))
            }
            Err(e) => app.set_cat_message(logged(format!("{e:#}")).into()),
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_cat_rename(move |id, new_name| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let id = i64::from(id);
        let old = st.categories.get(id).map(|c| c.name.clone()).unwrap_or_default();
        match st.db.rename_category(id, &new_name, false) {
            Ok(Rename::Done) => {
                let new = new_name.trim();
                let message = if old == new {
                    String::new()
                } else if old.eq_ignore_ascii_case(new) {
                    format!("Renamed \"{old}\" to \"{new}\".")
                } else {
                    format!("Renamed \"{old}\" to \"{new}\". Imports that still say \"{old}\" will land here.")
                };
                after_category_change(&app, st, Some(id), message);
            }
            Ok(Rename::WouldMerge { into_id, into_name, moving }) => {
                app.set_cat_message(
                    format!(
                        "\"{into_name}\" already exists. Merge \"{old}\" ({}) into it? \"{old}\" disappears and becomes an old name of \"{into_name}\".",
                        transactions(moving)
                    )
                    .into(),
                );
                app.set_cat_merge_pending(true);
                st.categories.pending_merge =
                    Some(PendingMerge { id, from_name: old, new_name: new_name.to_string(), into_id, into_name });
            }
            Err(e) => app.set_cat_message(logged(format!("{e:#}")).into()),
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_cat_merge_confirm(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(m) = st.categories.pending_merge.take() else { return };
        match st.db.rename_category(m.id, &m.new_name, true) {
            Ok(_) => after_category_change(&app, st, Some(m.into_id), format!("Merged \"{}\" into \"{}\".", m.from_name, m.into_name)),
            Err(e) => {
                app.set_cat_message(logged(format!("{e:#}")).into());
                app.set_cat_merge_pending(false);
            }
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_cat_merge_cancel(move || {
        let Some(app) = weak.upgrade() else { return };
        app.set_cat_delete_pending(false);
        s.borrow_mut().categories.pending_merge = None;
        app.set_cat_message("".into());
        app.set_cat_merge_pending(false);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_cat_delete_start(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let id = i64::from(id);
        let Some((name, count)) = st.categories.get(id).map(|c| (c.name.clone(), c.tx_count)) else { return };
        if ledgerly_core::is_built_in(&name) {
            app.set_cat_message(format!("\"{name}\" is built in and cannot be deleted.").into());
            return;
        }
        st.categories.pending_merge = None;
        app.set_cat_merge_pending(false);
        st.delete_category = Some(id);
        app.set_cat_delete_pending(true);
        let what = if count == 0 { "It has no transactions.".to_string() } else { format!("Its {} become uncategorised.", transactions(count)) };
        app.set_cat_message(format!("Delete \"{name}\"? {what} Its budget amounts and notes go too. This cannot be undone.").into());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_cat_delete_confirm(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(id) = st.delete_category.take() else { return };
        let name = st.categories.get(id).map(|c| c.name.clone()).unwrap_or_default();
        match st.db.delete_category(id) {
            Ok(n) => {
                let message = if n == 0 { format!("Deleted \"{name}\".") } else { format!("Deleted \"{name}\"; its {} are uncategorised now.", transactions(n as i64)) };
                after_category_change(&app, st, None, message);
                push_upcoming(&app, st);
            }
            Err(e) => {
                app.set_cat_delete_pending(false);
                app.set_cat_message(logged(format!("{e:#}")).into());
            }
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_cat_set_archived(move |id, archived| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let id = i64::from(id);
        let (name, count) = st.categories.get(id).map(|c| (c.name.clone(), c.tx_count)).unwrap_or_default();
        match st.db.set_archived(id, archived) {
            Ok(()) => {
                let message = if archived {
                    format!("Archived \"{name}\": it no longer appears in the category dropdown. Its {} keep it.", transactions(count))
                } else {
                    format!("\"{name}\" is back in the category dropdown.")
                };
                after_category_change(&app, st, Some(id), message);
            }
            Err(e) => crate::notice::show(&app, logged(format!("{e:#}")).into()),
        }
    });
}

fn wire_picker(app: &AppWindow, state: &Shared) {
    // Opening and typing both rebuild the list; the transaction's current category is ticked.
    let filter = |app: &AppWindow, st: &mut AppState, query: &str| {
        // A line of the Split dialog: categories only.
        st.picker.plain = app.get_parts_line() >= 0;
        if st.picker.plain {
            let current = crate::parts_ui::line_category(st, app.get_parts_line() as usize);
            let highlight = st.picker.filter(query, &current);
            app.set_picker_highlight(highlight);
            return;
        }
        let tx = usize::try_from(app.get_selected()).ok().and_then(|r| st.register.tx_at(r)).cloned();
        let current = match &tx {
            Some(t) => match st.register.link_of(&t.id) {
                Some((_, account)) => format!("{}{account}", crate::picker::TRANSFER_TO),
                None => t.category.clone(),
            },
            None => String::new(),
        };
        st.picker.own_account = tx.map(|t| t.account).unwrap_or_default();
        let highlight = if app.get_picker_transfer_mode() { st.picker.filter_transfer(query, &current) } else { st.picker.filter(query, &current) };
        app.set_picker_highlight(highlight);
    };

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_picker_opened(move || {
        let Some(app) = weak.upgrade() else { return };
        app.set_picker_transfer_mode(false);
        filter(&app, &mut s.borrow_mut(), "");
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_picker_transfer_step(move || {
        let Some(app) = weak.upgrade() else { return };
        filter(&app, &mut s.borrow_mut(), "");
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_picker_filter_changed(move |query| {
        let Some(app) = weak.upgrade() else { return };
        filter(&app, &mut s.borrow_mut(), &query);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_picker_step(move |delta| {
        let Some(app) = weak.upgrade() else { return };
        app.set_picker_highlight(s.borrow().picker.step(app.get_picker_highlight(), delta));
    });
}

fn wire_accounts(app: &AppWindow, state: &Shared) {
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_acc_sort_by(move |column| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.accounts.sort_by(column);
        push_accounts(&app, &st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_acc_refresh(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.accounts.show_archived = app.get_acc_show_archived();
        st.accounts.refresh();
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_acc_add(move |name| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        match new_account(st, &name) {
            Ok(got) => {
                after_import(&app, st);
                app.set_acc_dialog_open(false);
                crate::notice::show(&app, format!("Added \"{got}\". Import a bank file into it, or add transactions on the Register.").into());
            }
            Err(text) => app.set_acc_dialog_message(text.into()),
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_acc_edit(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let Some(account) = st.accounts.get(i64::from(id)).cloned() else { return };
        st.account_merge = None;
        app.set_acc_merge_pending(false);
        app.set_acc_dialog_id(id);
        app.set_acc_edit_name(account.name.as_str().into());
        app.set_acc_dialog_message("".into());
        app.set_acc_dialog_open(true);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_acc_rename(move |id, new_name| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let id = i64::from(id);
        let old = st.accounts.get(id).map(|a| a.name.clone()).unwrap_or_default();
        let new = new_name.trim().to_string();
        if new.is_empty() {
            return app.set_acc_dialog_message("Name the account first.".into());
        }
        match st.db.rename_account(id, &new, false) {
            Ok(Rename::Done) => {
                after_import(&app, st);
                app.set_acc_dialog_open(false);
                if old != new {
                    crate::notice::show(&app, format!("Renamed \"{old}\" to \"{new}\". Imports that still say \"{old}\" will land here.").into());
                }
            }
            Ok(Rename::WouldMerge { into_name, moving, .. }) => {
                app.set_acc_dialog_message(
                    format!("\"{into_name}\" already exists. Merge \"{old}\" ({}) into it? \"{old}\" disappears and becomes an old name of \"{into_name}\".", transactions(moving)).into(),
                );
                app.set_acc_merge_pending(true);
                st.account_merge = Some((id, old, new, into_name));
            }
            Err(e) => app.set_acc_dialog_message(logged(format!("{e:#}")).into()),
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_acc_merge_confirm(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some((id, from, new, into)) = st.account_merge.take() else { return };
        app.set_acc_merge_pending(false);
        match st.db.rename_account(id, &new, true) {
            Ok(_) => {
                after_import(&app, st);
                app.set_acc_dialog_open(false);
                crate::notice::show(&app, format!("Merged \"{from}\" into \"{into}\".").into());
            }
            Err(e) => app.set_acc_dialog_message(logged(format!("{e:#}")).into()),
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_acc_dialog_close(move || {
        let Some(app) = weak.upgrade() else { return };
        s.borrow_mut().account_merge = None;
        app.set_acc_merge_pending(false);
        app.set_acc_dialog_open(false);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_acc_set_archived(move |id, archived| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let id = i64::from(id);
        let Some(account) = st.accounts.get(id).cloned() else { return };
        let message = match st.db.set_account_archived(id, archived).and_then(|_| st.accounts.reload(&st.db)) {
            Ok(()) if archived => format!("Archived \"{}\". Its transactions stay in the register.", account.name),
            Ok(()) => format!("\"{}\" is open again and counted in the totals.", account.name),
            Err(e) => logged(format!("{e:#}")),
        };
        push_accounts(&app, st);
        crate::notice::show(&app, message.into());
    });

    // Right-click → Adjust balance: a row today for the difference to the balance typed.
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_acc_adjust_balance(move |name, text| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let text = text.replace('−', "-");
        let target = match ledgerly_core::money::parse_cents(&text) {
            Ok(c) if !text.trim().is_empty() => c,
            _ => return crate::notice::show(&app, format!("\"{text}\" is not a balance like 1,234.56.").into()),
        };
        let today = chrono::Local::now().date_naive().format("%Y-%m-%d").to_string();
        let message = match st.db.adjust_balance(&name, &today, target) {
            Ok(None) => format!("{name} is already at {}.", balance(target)),
            Ok(Some(a)) => {
                after_import(&app, st);
                let filed = match &a.category {
                    Some(c) => format!("filed under {c}"),
                    None => "pick its category in the register".to_string(),
                };
                format!("{name} is now {}: a balance adjustment of {} today, {filed}.", balance(target), money(a.amount_cents))
            }
            Err(e) => logged(format!("{e:#}")),
        };
        crate::notice::show(&app, message.into());
    });
}

/// Refreshes the attachments panel for `st.att_tx`.
fn push_attachments(app: &AppWindow, st: &mut AppState, message: String) {
    let Some(tx_id) = st.att_tx.clone() else { return };
    match st.db.attachments(&tx_id) {
        Ok(list) => {
            st.register.set_attachment_count(&tx_id, list.len() as i64);
            app.set_att_rows(ModelRc::new(VecModel::from(crate::attachments::rows(&list, &st.attachments_dir, &st.previews_dir))));
            app.set_att_message(message.into());
            // Keep the previewed file if it is still here, else preview the first one.
            let current = i64::from(app.get_preview().id);
            if !list.iter().any(|a| a.id == current) {
                set_preview(app, st, list.first().map_or(-1, |a| a.id));
            }
        }
        Err(e) => app.set_att_message(logged(format!("Could not read the attachments: {e:#}")).into()),
    }
}

/// Counts the register's paperclips again for these transactions.
fn recount(st: &mut AppState, tx_ids: &[String]) {
    for t in tx_ids {
        let n = st.db.attachments(t).map_or(0, |l| l.len());
        st.register.set_attachment_count(t, n as i64);
    }
}

/// The panel's picker: stored files not on its transaction yet, unattached ones first.
fn push_file_picker(app: &AppWindow, st: &AppState, text: &str, unattached_only: bool) {
    let Some(tx_id) = st.att_tx.as_deref() else { return };
    let list = match st.db.all_attachments() {
        Ok(l) => l,
        Err(e) => {
            app.set_att_message(logged(format!("Could not read the attachments: {e:#}")).into());
            return;
        }
    };
    let txs = st.register.by_id();
    let words: Vec<String> = text.to_lowercase().split_whitespace().map(str::to_string).collect();
    let mut shown: Vec<&ledgerly_core::Attachment> = list
        .iter()
        .filter(|a| !a.tx_ids.iter().any(|t| t == tx_id))
        .filter(|a| !unattached_only || a.tx_ids.is_empty())
        .filter(|a| {
            let hay = std::iter::once(a.name.to_lowercase())
                .chain(a.tx_ids.iter().filter_map(|t| txs.get(t.as_str())).map(|t| format!("{} {}", t.payee, t.account).to_lowercase()))
                .collect::<Vec<_>>()
                .join(" ");
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .collect();
    shown.sort_by(|a, b| b.tx_ids.is_empty().cmp(&a.tx_ids.is_empty()).then_with(|| b.id.cmp(&a.id)));
    let rows = crate::attachments::pick_rows(&shown, &txs, &st.attachments_dir, &st.previews_dir);
    app.set_att_pick_rows(ModelRc::new(VecModel::from(rows)));
}

/// Copies files into Ledgerly without a transaction; returns the message and the last file.
fn store_files(st: &mut AppState, paths: &[PathBuf]) -> (String, Option<i64>) {
    let before: std::collections::HashSet<i64> = st.db.all_attachments().unwrap_or_default().into_iter().map(|a| a.id).collect();
    let (mut added, mut had, mut failed, mut last) = (0, 0, Vec::new(), None);
    for p in paths {
        match st.db.store_file(&st.attachments_dir, p) {
            Ok(a) => {
                if before.contains(&a.id) { had += 1 } else { added += 1 }
                last = Some(a.id);
            }
            Err(e) => failed.push(logged(format!("{e:#}"))),
        }
    }
    let mut text = match added {
        0 => String::new(),
        1 => "Added 1 file. Attach it to its transaction once that is in Ledgerly.".to_string(),
        n => format!("Added {n} files. Attach them to their transactions once those are in Ledgerly."),
    };
    if had > 0 {
        text = format!("{text} {} already in Ledgerly.", if had == 1 { "1 file was".to_string() } else { format!("{had} files were") });
    }
    if !failed.is_empty() {
        text = format!("{text} Could not add {}: {}", failed.len(), failed.join("; "));
    }
    (text.trim().to_string(), last)
}

/// The Attachments page after files were added there: lists them, previews the last one.
fn after_store(app: &AppWindow, st: &mut AppState, (message, last): (String, Option<i64>)) {
    push_all_attachments(app, st);
    if let Some(id) = last {
        set_preview(app, st, id);
    }
    app.set_all_att_message(message.into());
}

fn wire_attachments(app: &AppWindow, state: &Shared) {
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_att_opened(move |row| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(tx) = usize::try_from(row).ok().and_then(|r| st.register.tx_at(r)).cloned() else { return };
        app.set_att_title(if tx.payee.is_empty() { "(no payee)".into() } else { tx.payee.as_str().into() });
        app.set_att_subtitle(
            format!("{} · {} · {}", crate::register::pretty_date(&tx.date), tx.account, money(tx.amount_cents)).into(),
        );
        app.set_att_picking(false);
        st.att_tx = Some(tx.id);
        push_attachments(&app, st, String::new());
    });

    // The desktop's file chooser (through the XDG portal) blocks, so it runs on its own thread
    // and hands the chosen paths back to the UI thread.
    let weak = app.as_weak();
    app.on_att_add(move || {
        let weak = weak.clone();
        std::thread::spawn(move || {
            let Some(paths) = rfd::FileDialog::new().set_title("Attach files").pick_files() else { return };
            let list: Vec<slint::SharedString> = paths.iter().map(|p| p.to_string_lossy().as_ref().into()).collect();
            let _ = weak.upgrade_in_event_loop(move |app| app.invoke_att_files_picked(ModelRc::new(VecModel::from(list))));
        });
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_att_files_picked(move |paths| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let paths: Vec<PathBuf> = paths.iter().map(|p| PathBuf::from(p.as_str())).collect();
        let message = attach_files(&mut guard, &paths);
        app.set_att_picking(false);
        push_attachments(&app, &mut guard, message);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_att_paste(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let scratch = std::env::temp_dir().join("ledgerly-paste");
        let message = match crate::clipboard::paste(&scratch) {
            Ok(paths) => attach_files(&mut guard, &paths),
            Err(e) => logged(format!("{e:#}")),
        };
        let _ = std::fs::remove_dir_all(&scratch);
        app.set_att_picking(false);
        push_attachments(&app, &mut guard, message);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_att_pick_filter(move |text, unattached| {
        let Some(app) = weak.upgrade() else { return };
        push_file_picker(&app, &s.borrow(), &text, unattached);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_att_pick(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(tx_id) = st.att_tx.clone() else { return };
        let message = match st.db.link_attachment(i64::from(id), &tx_id).and_then(|_| st.db.attachment(i64::from(id))) {
            Ok(Some(a)) => format!("Attached \"{}\".", a.name),
            Ok(None) => String::new(),
            Err(e) => logged(format!("{e:#}")),
        };
        app.set_att_picking(false);
        set_preview(&app, st, i64::from(id));
        push_attachments(&app, st, message);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_preview_select(move |id| {
        let Some(app) = weak.upgrade() else { return };
        set_preview(&app, &s.borrow(), i64::from(id));
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_preview_open(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let st = s.borrow();
        let Ok(Some(a)) = st.db.attachment(i64::from(id)) else { return };
        let path = st.attachments_dir.join(&a.file);
        if let Err(e) = crate::platform::open_path(&path) {
            let message = logged(format!("Could not open {}: {e}", a.name));
            if app.get_att_open() { app.set_att_message(message.into()) } else { app.set_all_att_message(message.into()) }
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_page_shown(move |page| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        match page {
            3 => {
                app.set_all_att_message("".into());
                push_all_attachments(&app, st);
                set_preview(&app, st, i64::from(app.get_preview().id));
            }
            7 => crate::splitwise_ui::show_settings(&app, st),
            8 => {
                show_reports(&app, st);
                if app.global::<crate::ReportsUi>().get_report() == 1 {
                    crate::labels_ui::push_report(&app, st);
                }
            }
            6 => {
                if let Ok(d) = st.db.budget_data() {
                    st.budget.data = d;
                }
                push_cashflow(&app, st);
            }
            4 | 5 => {
                // Categories or transactions may have changed since the page was last shown.
                if let Err(e) = st.db.budget_data().map(|d| st.budget.data = d) {
                    app.global::<BudgetUi>().set_message(logged(format!("Could not read the budget: {e:#}")).into());
                }
                if page == 4 { push_budget(&app, st) } else { push_bills(&app, st) }
            }
            _ => {}
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_all_att_filter(move |text, unattached| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.all_filter = text.trim().to_lowercase();
        st.all_unattached = unattached;
        push_all_attachments(&app, &mut st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_all_att_sort(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.all_ascending = !st.all_ascending;
        push_all_attachments(&app, &mut st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_all_att_thumbs_ready(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.thumbs_running = false;
        push_all_attachments(&app, &mut st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_all_att_goto(move |tx_id| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        if st.register.visible_index_of(&tx_id).is_none() {
            // Hidden by the register's search, account pick or uncategorised filter: clear them.
            app.set_reg_search("".into());
            st.register.accounts = None;
            st.register.uncategorised_only = false;
            let took = st.register.set_filter("");
            push_register(&app, st, took);
            push_side_accounts(&app, st);
        }
        let Some(row) = st.register.visible_index_of(&tx_id) else { return };
        app.set_page(0);
        app.set_selected(row as i32);
        app.set_list_viewport_y(-(row.saturating_sub(3) as f32 * REGISTER_ROW_HEIGHT));
    });

    let weak = app.as_weak();
    app.on_all_att_add(move || {
        let weak = weak.clone();
        std::thread::spawn(move || {
            let Some(paths) = rfd::FileDialog::new().set_title("Add files").pick_files() else { return };
            let list: Vec<slint::SharedString> = paths.iter().map(|p| p.to_string_lossy().as_ref().into()).collect();
            let _ = weak.upgrade_in_event_loop(move |app| app.invoke_all_att_files_picked(ModelRc::new(VecModel::from(list))));
        });
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_all_att_files_picked(move |paths| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let paths: Vec<PathBuf> = paths.iter().map(|p| PathBuf::from(p.as_str())).collect();
        let stored = store_files(&mut guard, &paths);
        after_store(&app, &mut guard, stored);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_all_att_paste(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let scratch = std::env::temp_dir().join("ledgerly-paste");
        let stored = match crate::clipboard::paste(&scratch) {
            Ok(paths) => store_files(&mut guard, &paths),
            Err(e) => (logged(format!("{e:#}")), None),
        };
        let _ = std::fs::remove_dir_all(&scratch);
        after_store(&app, &mut guard, stored);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_all_att_unlink(move |id, tx_id| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let message = match st.db.unlink_attachment(i64::from(id), &tx_id) {
            Ok(a) => {
                let payee = st.register.by_id().get(tx_id.as_str()).map(|t| t.payee.clone()).filter(|p| !p.is_empty());
                let off = payee.map_or_else(|| "its transaction".to_string(), |p| format!("\"{p}\""));
                format!("Took \"{}\" off {off}.{}", a.name, if a.tx_ids.is_empty() { " It stays here, unattached." } else { "" })
            }
            Err(e) => logged(format!("{e:#}")),
        };
        recount(st, &[tx_id.to_string()]);
        push_all_attachments(&app, st);
        set_preview(&app, st, i64::from(id));
        app.set_all_att_message(message.into());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_all_att_delete(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let message = match st.db.delete_attachment(&st.attachments_dir, i64::from(id)) {
            Ok(a) => {
                recount(st, &a.tx_ids);
                format!("Deleted \"{}\".", a.name)
            }
            Err(e) => logged(format!("{e:#}")),
        };
        push_all_attachments(&app, st);
        set_preview(&app, st, -1);
        app.set_all_att_message(message.into());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_all_att_tx_filter(move |text| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.tx_pick_filter = text.trim().to_lowercase();
        push_tx_picker(&app, &st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_all_att_tx_toggle(move |tx_id| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let id = i64::from(app.get_preview().id);
        let Ok(Some(a)) = st.db.attachment(id) else { return };
        let result = if a.tx_ids.iter().any(|t| t.as_str() == tx_id.as_str()) {
            st.db.unlink_attachment(id, &tx_id).map(|_| ())
        } else {
            st.db.link_attachment(id, &tx_id).map(|_| ())
        };
        if let Err(e) = result {
            app.set_all_att_message(logged(format!("{e:#}")).into());
        }
        recount(st, &[tx_id.to_string()]);
        push_all_attachments(&app, st);
        set_preview(&app, st, id);
        push_tx_picker(&app, st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_att_remove(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(tx_id) = st.att_tx.clone() else { return };
        let message = match st.db.unlink_attachment(i64::from(id), &tx_id) {
            Ok(a) if a.tx_ids.is_empty() => format!("Took \"{}\" off this transaction. It stays on the Attachments page, unattached.", a.name),
            Ok(a) => format!("Took \"{}\" off this transaction.", a.name),
            Err(e) => logged(format!("{e:#}")),
        };
        push_attachments(&app, st, message);
    });
}

/// Attaches files to the transaction whose panel is open; returns the message to show.
fn attach_files(st: &mut AppState, paths: &[PathBuf]) -> String {
    let Some(tx_id) = st.att_tx.clone() else { return "Select a transaction first.".into() };
    let (mut added, mut failed) = (0, Vec::new());
    for p in paths {
        match st.db.add_attachment(&st.attachments_dir, &tx_id, p) {
            Ok(_) => added += 1,
            Err(e) => failed.push(logged(format!("{e:#}"))),
        }
    }
    match (added, failed.is_empty()) {
        (_, false) => format!("Could not add {}: {}", failed.len(), failed.join("; ")),
        (1, true) => "Added 1 file.".to_string(),
        (n, true) => format!("Added {n} files."),
    }
}

/// Register row height in logical pixels (Theme.row-height), to scroll a row into view.
pub const REGISTER_ROW_HEIGHT: f32 = 50.0;

/// Shows attachment `id` in the preview (the panel and the Attachments page share it), with the
/// transactions it is on; -1 clears it.
fn set_preview(app: &AppWindow, st: &AppState, id: i64) {
    use crate::preview::{Kind, image_for, kind, text_for};
    use crate::Preview;
    let Ok(Some(a)) = st.db.attachment(id) else {
        app.set_preview(Preview { id: -1, ..Default::default() });
        app.set_all_att_links(ModelRc::default());
        return;
    };
    let mut p = Preview { id: a.id as i32, name: a.name.as_str().into(), detail: crate::attachments::detail(&a).into(), ..Default::default() };
    if !st.attachments_dir.join(&a.file).is_file() {
        p.mode = "missing".into();
    } else {
        match kind(&a.name) {
            Kind::Image | Kind::Pdf => match image_for(&a, &st.attachments_dir, &st.previews_dir, 1100) {
                Some(path) => {
                    p.mode = "image".into();
                    p.picture = slint::Image::load_from_path(&path).unwrap_or_default();
                }
                None => p.mode = "none".into(),
            },
            Kind::Text => {
                p.mode = "text".into();
                p.text = text_for(&a, &st.attachments_dir).into();
            }
            Kind::Other => p.mode = "none".into(),
        }
    }
    app.set_preview(p);
    let txs = st.register.by_id();
    let links: Vec<crate::TxLinkRow> = a
        .tx_ids
        .iter()
        .map(|t| match txs.get(t.as_str()) {
            Some(tx) => crate::attachments::link_row(tx, true),
            None => crate::TxLinkRow {
                tx_id: t.as_str().into(),
                title: "Transaction not found".into(),
                detail: "Its source was re-imported without it".into(),
                ..Default::default()
            },
        })
        .collect();
    app.set_all_att_links(ModelRc::new(VecModel::from(links)));
}

/// The transaction picker for the previewed file: the transactions it is on, then the newest
/// matches of the search.
fn push_tx_picker(app: &AppWindow, st: &AppState) {
    const SHOWN: usize = 200;
    let Ok(Some(a)) = st.db.attachment(i64::from(app.get_preview().id)) else { return };
    let words: Vec<&str> = st.tx_pick_filter.split_whitespace().collect();
    let on: Vec<&ledgerly_core::Tx> = {
        let txs = st.register.by_id();
        a.tx_ids.iter().filter_map(|t| txs.get(t.as_str()).copied()).collect()
    };
    let rows: Vec<crate::TxLinkRow> = on
        .iter()
        .map(|t| crate::attachments::link_row(t, true))
        .chain(
            st.register
                .transactions()
                .filter(|t| !a.tx_ids.contains(&t.id))
                .filter(|t| {
                    let hay = crate::attachments::tx_search_text(t);
                    words.iter().all(|w| hay.contains(w))
                })
                .take(SHOWN)
                .map(|t| crate::attachments::link_row(t, false)),
        )
        .collect();
    app.set_all_att_tx_rows(ModelRc::new(VecModel::from(rows)));
}

/// Fills the Attachments page: unattached files first, then by transaction date. PDF
/// thumbnails not rendered yet are drawn on a background thread, which calls back when done.
fn push_all_attachments(app: &AppWindow, st: &mut AppState) {
    use crate::preview::{Kind, cached_pdf, kind};
    let list = match st.db.all_attachments() {
        Ok(l) => l,
        Err(e) => {
            app.set_all_att_summary(logged(format!("Could not read the attachments: {e:#}")).into());
            return;
        }
    };
    let txs = st.register.by_id();
    let words: Vec<&str> = st.all_filter.split_whitespace().collect();
    // Each file with the transactions it is on that still exist, the latest first.
    let mut shown: Vec<(&ledgerly_core::Attachment, Vec<&ledgerly_core::Tx>)> = list
        .iter()
        .filter(|a| !st.all_unattached || a.tx_ids.is_empty())
        .map(|a| {
            let mut on: Vec<&ledgerly_core::Tx> = a.tx_ids.iter().filter_map(|t| txs.get(t.as_str()).copied()).collect();
            on.sort_by(|x, y| y.date.cmp(&x.date));
            (a, on)
        })
        .filter(|(a, on)| {
            let hay = std::iter::once(a.name.clone())
                .chain(on.iter().map(|t| format!("{} {}", t.payee, t.account)))
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            words.iter().all(|w| hay.contains(w))
        })
        .collect();
    let ascending = st.all_ascending;
    shown.sort_by(|(a1, t1), (a2, t2)| {
        let unattached = a2.tx_ids.is_empty().cmp(&a1.tx_ids.is_empty());
        let (d1, d2) = (t1.first().map(|t| t.date.as_str()), t2.first().map(|t| t.date.as_str()));
        let by_date = match (d1, d2) {
            (Some(x), Some(y)) if ascending => x.cmp(y),
            (Some(x), Some(y)) => y.cmp(x),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            // Unattached files: the newest added first.
            (None, None) => a2.id.cmp(&a1.id),
        };
        unattached.then(by_date).then_with(|| a1.name.cmp(&a2.name))
    });

    let mut to_render = Vec::new();
    let rows: Vec<crate::AllAttRow> = shown
        .iter()
        .map(|(a, on)| {
            let file = st.attachments_dir.join(&a.file);
            let thumb_path = match kind(&a.name) {
                Kind::Image => file.is_file().then(|| file.clone()),
                Kind::Pdf => {
                    let cached = cached_pdf(a, &st.previews_dir, 160);
                    if cached.is_none() && file.is_file() && !crate::preview::render_failed(a, &st.previews_dir, 160) {
                        to_render.push((*a).clone());
                    }
                    cached
                }
                _ => None,
            };
            let thumb = thumb_path.as_ref().and_then(|p| slint::Image::load_from_path(p).ok());
            let t = on.first();
            let more = a.tx_ids.len().saturating_sub(1);
            let tx_detail = match t {
                _ if a.tx_ids.is_empty() => "Not on a transaction yet".to_string(),
                Some(t) if more > 0 => format!("{} · and {more} more", t.account),
                Some(t) => format!("{} · {}", t.account, if t.category.is_empty() { "Uncategorised" } else { &t.category }),
                None => String::new(),
            };
            crate::AllAttRow {
                id: a.id as i32,
                name: a.name.as_str().into(),
                detail: crate::attachments::detail(a).into(),
                kind: crate::attachments::kind_label(a).into(),
                has_thumb: thumb.is_some(),
                thumb: thumb.unwrap_or_default(),
                tx_date: t.map(|t| crate::register::pretty_date(&t.date)).unwrap_or_default().into(),
                tx_payee: t.map(|t| t.payee.clone()).unwrap_or_default().into(),
                tx_detail: tx_detail.into(),
                tx_amount: t.map(|t| money(t.amount_cents)).unwrap_or_default().into(),
                positive: t.is_some_and(|t| t.amount_cents > 0),
                has_tx: t.is_some(),
                unattached: a.tx_ids.is_empty(),
            }
        })
        .collect();
    let bytes: i64 = list.iter().map(|a| a.bytes).sum();
    let tx_count = list.iter().flat_map(|a| a.tx_ids.iter()).collect::<std::collections::HashSet<_>>().len();
    let unattached = list.iter().filter(|a| a.tx_ids.is_empty()).count();
    app.set_all_att_summary(
        format!(
            "{} on {}{} · {}",
            if list.len() == 1 { "1 attachment".to_string() } else { format!("{} attachments", list.len()) },
            transactions(tx_count as i64),
            if unattached > 0 { format!(" · {unattached} unattached") } else { String::new() },
            crate::attachments::human_bytes(bytes)
        )
        .into(),
    );
    app.set_all_att_sort_ascending(ascending);
    app.set_all_att_rows(ModelRc::new(VecModel::from(rows)));

    if !to_render.is_empty() && !st.thumbs_running {
        st.thumbs_running = true;
        let (store, cache, weak) = (st.attachments_dir.clone(), st.previews_dir.clone(), app.as_weak());
        std::thread::spawn(move || {
            for a in &to_render {
                crate::preview::image_for(a, &store, &cache, 160);
            }
            let _ = weak.upgrade_in_event_loop(|app| app.invoke_all_att_thumbs_ready());
        });
    }
}

/// Zoom levels between half size and one and a half times.
pub fn set_zoom(app: &AppWindow, st: &mut AppState, zoom: f32) {
    // The desktop's own scale, without the zoom applied so far.
    let desktop = app.window().scale_factor() / st.zoom;
    apply_zoom(app, st, zoom, desktop);
}

/// Applies the zoom on top of `desktop`, the scale the desktop gives the window.
pub fn apply_zoom(app: &AppWindow, st: &mut AppState, zoom: f32, desktop: f32) {
    let zoom = zoom.clamp(0.5, 1.5);
    st.zoom = zoom;
    let scale = desktop * zoom;
    app.window().dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: scale });
    // The same pixels now hold more (or less) logical space: lay out for it.
    let px = app.window().size();
    app.window().dispatch_event(slint::platform::WindowEvent::Resized {
        size: slint::LogicalSize::new(px.width as f32 / scale, px.height as f32 / scale),
    });
    let percent = (zoom * 100.0).round() as i32;
    app.set_zoom_label(if percent == 100 { "".into() } else { format!("Zoom {percent}%").into() });
    if let Some(file) = &st.zoom_file {
        let _ = file.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(file, format!("{zoom}\n"));
    }
}

fn today() -> chrono::NaiveDate {
    chrono::Local::now().date_naive()
}

pub(crate) fn push_budget(app: &AppWindow, st: &AppState) {
    app.global::<crate::LabelsUi>().set_budget_excluded(st.budget.data.excluded.join(", ").into());
    let ui = app.global::<BudgetUi>();
    let today = Month::today();
    let b = &st.budget;
    ui.set_view(b.view_index());
    ui.set_title(b.title().into());
    ui.set_year_head(b.year_head().into());
    if b.year_view {
        ui.set_year_rows(ModelRc::new(VecModel::from(b.year_rows(today))));
        ui.set_subtitle(b.subtitle(today, &Default::default()).into());
    } else {
        let (rows, totals) = b.month_rows(today);
        *b.rows.borrow_mut() = rows.clone();
        ui.set_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_month_heads(ModelRc::new(VecModel::from(b.month_heads())));
        ui.set_picked_head(b.picked_block());
        ui.set_subtitle(b.subtitle(today, &totals).into());
        ui.set_month_note(b.data.month_note(b.month).into());
    }
    ui.set_plan_this_year(format!("Plan all of {} (only what has no plan)", b.month.year).into());
    ui.set_plan_next_year(format!("Plan all of {} (only what has no plan)", b.month.year + 1).into());
    // Closing the panel happens in the UI alone, so only refresh it while it is open.
    if ui.get_detail_open() {
        push_detail(app, st, false);
    }
}

/// Fills the side panel. `reset_note` replaces whatever is typed in the note box.
fn push_detail(app: &AppWindow, st: &AppState, reset_note: bool) {
    use crate::budget::amount;
    let ui = app.global::<BudgetUi>();
    let b = &st.budget;
    let today = Month::today();
    match b.detail {
        None => ui.set_detail_open(false),
        Some(Detail::Month) => {
            let (_, t) = b.data.month(b.month);
            ui.set_detail_id(-1);
            ui.set_detail_is_month(true);
            ui.set_detail_plannable(false);
            ui.set_detail_title(b.month.label().into());
            ui.set_detail_subtitle("The month as a whole".into());
            ui.set_detail_summary(
                format!(
                    "Income {} of {} planned. Spent {} of {} planned.",
                    amount(t.income_actual),
                    amount(t.income_plan),
                    amount(t.expense_actual),
                    amount(t.expense_plan)
                )
                .into(),
            );
            if reset_note {
                ui.set_detail_note(b.data.month_note(b.month).into());
            }
            ui.set_detail_suggestions(ModelRc::new(VecModel::<crate::Suggestion>::default()));
            let overs = b.overs();
            ui.set_detail_lines_title(if overs.is_empty() { "".into() } else { "OVER PLAN".into() });
            ui.set_detail_lines(ModelRc::new(VecModel::from(overs)));
            ui.set_detail_open(true);
        }
        Some(Detail::Category(id)) => {
            let l = b.data.line(id, b.month);
            if reset_note {
                ui.set_detail_renaming(false);
            }
            let (group, leaf) = if id == UNCATEGORISED { ("", "Uncategorised") } else { crate::categories::split_name(&l.name) };
            ui.set_detail_id(if id == UNCATEGORISED { -1 } else { id as i32 });
            ui.set_detail_is_month(false);
            ui.set_detail_plannable(id != UNCATEGORISED);
            ui.set_detail_title(leaf.into());
            ui.set_detail_subtitle(if group.is_empty() { b.month.label() } else { format!("{group} · {}", b.month.label()) }.into());
            ui.set_detail_summary(b.line_summary(&l, today).into());
            ui.set_detail_yearly(l.yearly);
            ui.set_detail_year(b.month.year);
            let expected: Vec<crate::ExpectedMonth> = (1..=12)
                .map(|i| Month::new(b.month.year, i))
                .filter(|&m| l.yearly && b.data.plan(m, id) != 0)
                .map(|m| crate::ExpectedMonth {
                    month: m.short().into(),
                    amount: amount(crate::budget::shown(l.kind, b.data.plan(m, id))).into(),
                    flagged: b.data.expected_unspent(id, m, today),
                })
                .collect();
            ui.set_detail_expected(ModelRc::new(VecModel::from(expected)));
            let plan = if l.yearly { crate::budget::plan_text(&ledgerly_core::Line { plan: b.data.year_plan(b.month.year, id), ..l.clone() }) } else { crate::budget::plan_text(&l) };
            ui.set_detail_plan(plan.into());
            ui.set_detail_kind(crate::budget::kind_index(l.kind));
            ui.set_detail_rollover(l.rollover);
            if reset_note {
                ui.set_detail_note(l.note.as_str().into());
            }
            let suggestions = if id == UNCATEGORISED { Vec::new() } else { b.suggestions(id, today) };
            ui.set_detail_suggestions(ModelRc::new(VecModel::from(suggestions)));
            let lines = b.lines_for(st.register.transactions(), id);
            ui.set_detail_lines_title(format!("TRANSACTIONS IN {} · {}", b.month.label().to_uppercase(), lines.len()).into());
            ui.set_detail_lines(ModelRc::new(VecModel::from(lines)));
            ui.set_detail_open(true);
        }
    }
}

/// Re-reads the budget after a change, then redraws the page; errors go to the banner.
fn after_budget_change(app: &AppWindow, st: &mut AppState, result: anyhow::Result<String>) {
    let message = match result.and_then(|m| st.db.budget_data().map(|d| (m, d))) {
        Ok((m, data)) => {
            st.budget.data = data;
            m
        }
        Err(e) => logged(format!("{e:#}")),
    };
    app.global::<BudgetUi>().set_message(message.into());
    push_budget(app, st);
}

/// After groups or categories were added, renamed or moved: every page that lists categories
/// is reloaded, then the budget.
fn after_structure_change(app: &AppWindow, st: &mut AppState, result: anyhow::Result<String>) {
    let result = result.and_then(|m| {
        let took = reload_all(st)?;
        push_register(app, st, took);
        push_categories(app, st);
        Ok(m)
    });
    after_budget_change(app, st, result);
}

fn wire_budget(app: &AppWindow, state: &Shared) {
    let ui = app.global::<BudgetUi>();

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_fit_changed(move |n| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let n = n.max(2) as usize;
        if st.budget.fit != n {
            st.budget.fit = n;
            if !st.budget.year_view {
                push_budget(&app, &st);
            }
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_plan_edited_at(move |block, id, text| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(&month) = st.budget.shown_months().get(block.max(0) as usize) else { return };
        let id = i64::from(id);
        let kind = st.budget.data.categories.iter().find(|c| c.id == id).map_or(Kind::Expense, |c| c.kind);
        let result = crate::budget::parse_plan(kind, &text).and_then(|cents| st.db.set_plan(month, id, cents)).map(|_| String::new());
        after_budget_change(&app, st, result);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_dropped(move |row, dy| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(m) = st.budget.plan_drop(row.max(0) as usize, dy) else { return };
        let result = match m {
            Move::Group { name, to } => st.db.move_group(&name, to).map(|_| String::new()),
            Move::Category { id, group, to } => {
                let before = st.budget.data.categories.iter().find(|c| c.id == id).map(|c| c.name.clone()).unwrap_or_default();
                st.db.move_category(id, &group, to).map(|after| {
                    if ledgerly_core::parent_of(&before).eq_ignore_ascii_case(&group) {
                        String::new()
                    } else {
                        format!("Moved \"{before}\" to {group}: it is \"{after}\" now; imports that say \"{before}\" still land here.")
                    }
                })
            }
        };
        after_structure_change(&app, st, result);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_new_category(move |group| {
        let Some(app) = weak.upgrade() else { return };
        open_new_category(&app, &mut s.borrow_mut(), group.trim());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_cancel_input(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.budget.renaming = None;
        push_budget(&app, &st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_rename_group_start(move |group| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.budget.renaming = Some(group.to_string());
        push_budget(&app, &st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_rename_group(move |old, new| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let result = st.db.rename_group(&old, &new).map(|_| {
            if old.trim() == new.trim() { String::new() } else { format!("Renamed the group \"{}\" to \"{}\".", old.trim(), new.trim()) }
        });
        if result.is_ok() {
            st.budget.renaming = None;
        }
        after_structure_change(&app, st, result);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_remove_group(move |group| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let result = st.db.remove_group(&group).map(|_| format!("Removed the empty group \"{group}\"."));
        after_structure_change(&app, st, result);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_rename_category(move |leaf| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(Detail::Category(id)) = st.budget.detail else { return };
        let Some(old) = st.budget.data.categories.iter().find(|c| c.id == id).map(|c| c.name.clone()) else { return };
        let group = ledgerly_core::parent_of(&old);
        let new = if group.is_empty() { leaf.trim().to_string() } else { format!("{group}:{}", leaf.trim()) };
        let result = match st.db.rename_category(id, &new, false) {
            Ok(ledgerly_core::Rename::Done) => {
                app.global::<BudgetUi>().set_detail_renaming(false);
                Ok(if old == new { String::new() } else { format!("Renamed \"{old}\" to \"{new}\". Imports that still say \"{old}\" land here.") })
            }
            Ok(ledgerly_core::Rename::WouldMerge { into_name, .. }) => {
                Err(anyhow::anyhow!("\"{into_name}\" already exists. To merge the two, rename it on the Categories page."))
            }
            Err(e) => Err(e),
        };
        after_structure_change(&app, st, result);
        push_detail(&app, st, false);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_step(move |delta| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let by = if st.budget.by_year() { 12 * delta } else { delta };
        st.budget.step(by);
        st.budget.detail = None;
        app.global::<BudgetUi>().set_message("".into());
        push_budget(&app, &st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_head_clicked(move |k| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.budget.pick_block(k.max(0) as usize);
        st.budget.detail = None;
        app.global::<BudgetUi>().set_message("".into());
        push_budget(&app, &st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_go_today(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.budget.month = Month::today();
        st.budget.first = None;
        st.budget.detail = None;
        app.global::<BudgetUi>().set_message("".into());
        push_budget(&app, &st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_set_view(move |view| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.budget.set_view(view);
        st.budget.detail = None;
        push_budget(&app, &st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_plan_edited(move |id, text| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let id = i64::from(id);
        let kind = st.budget.data.categories.iter().find(|c| c.id == id).map_or(Kind::Expense, |c| c.kind);
        let month = st.budget.month;
        let yearly = st.budget.data.is_yearly(id);
        let result = crate::budget::parse_plan(kind, &text)
            .and_then(|cents| if yearly { st.db.set_year_plan(month.year, id, cents) } else { st.db.set_plan(month, id, cents) })
            .map(|_| String::new());
        after_budget_change(&app, st, result);
    });

    // The year block: a category's budget for the year (spread over a monthly one's empty months).
    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_year_plan_edited(move |id, text| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let id = i64::from(id);
        let kind = st.budget.data.categories.iter().find(|c| c.id == id).map_or(Kind::Expense, |c| c.kind);
        let year = st.budget.month.year;
        let result = crate::budget::parse_plan(kind, &text).and_then(|cents| {
            st.db.set_year_budget(year, id, cents).map(|spread| {
                if spread { format!("Spread over {year}: {} a month.", crate::budget::amount(ledgerly_core::spread_year(cents)[0])) } else { String::new() }
            })
        });
        after_budget_change(&app, st, result);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_set_yearly(move |on| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(Detail::Category(id)) = st.budget.detail else { return };
        let year = st.budget.month.year;
        let result = st.db.set_yearly(id, on, Month::today()).map(|_| {
            if on { format!("Budgeted for {year} as a whole.") } else { "Budgeted month by month.".into() }
        });
        after_budget_change(&app, st, result);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_open_detail(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.budget.detail = Some(Detail::Category(i64::from(id)));
        push_detail(&app, &st, true);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_open_month_note(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.budget.detail = Some(Detail::Month);
        push_detail(&app, &st, true);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_save_note(move |text| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let month = st.budget.month;
        let target = match st.budget.detail {
            Some(Detail::Month) => Some(0),
            Some(Detail::Category(id)) if id != UNCATEGORISED => Some(id),
            _ => None,
        };
        let Some(target) = target else { return };
        let result =
            st.db.set_note(month, target, &text).map(|_| if text.trim().is_empty() { "Note removed.".into() } else { "Note saved.".into() });
        after_budget_change(&app, st, result);
        push_detail(&app, st, true);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_set_kind(move |index| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(Detail::Category(id)) = st.budget.detail else { return };
        let Some(name) = st.budget.data.categories.iter().find(|c| c.id == id).map(|c| c.name.clone()) else { return };
        let result = if name.eq_ignore_ascii_case(ledgerly_core::INCOME) && index != 0 {
            Err(anyhow::anyhow!("Income is always money in. For money out, use another category."))
        } else {
            st.db.set_budget_kind(&name, crate::budget::kind_from_index(index)).map(|_| String::new())
        };
        after_budget_change(&app, st, result);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_set_rollover(move |on| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(Detail::Category(id)) = st.budget.detail else { return };
        let result = st.db.set_rollover(id, on).map(|_| {
            if on { "Unspent money in this category now carries into the next month, counted from its first plan.".into() } else { String::new() }
        });
        after_budget_change(&app, st, result);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_fill(move |index| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let month = st.budget.month;
        let plans = st.budget.data.fill_month(month, crate::budget::fill_from_index(index), Month::today());
        let source = ["last month's plan", "the same month last year", "the last 3 months' average", "the last 12 months' average", "scheduled bills"]
            [index.clamp(0, 4) as usize];
        let result = st.db.set_plans(&plans).map(|_| match plans.len() {
            0 => format!("Nothing to fill in {}: the categories without a plan have nothing in {source}.", month.label()),
            1 => format!("Planned 1 category in {} from {source}.", month.label()),
            n => format!("Planned {n} categories in {} from {source}.", month.label()),
        });
        st.budget.year_view = false;
        after_budget_change(&app, st, result);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_plan_year(move |which| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let year = st.budget.month.year + which;
        let plans = st.budget.data.plan_year(year, Month::today());
        let amounts = st.budget.data.plan_year_amounts(year);
        let categories = plans.iter().map(|(_, id, _)| *id).collect::<std::collections::HashSet<_>>().len();
        // Then the monthly categories' budgets for the year: their months as just planned.
        let result = st.db.set_plans(&plans).and_then(|_| st.db.set_year_plans(year, &amounts)).and_then(|_| {
            let targets = st.db.budget_data()?.plan_year_targets(year);
            st.db.set_year_plans(year, &targets)
        }).map(|_| {
            let yearly = match amounts.len() {
                0 => String::new(),
                1 => format!(" 1 yearly category from {}.", year - 1),
                n => format!(" {n} yearly categories from {}.", year - 1),
            };
            if plans.is_empty() && amounts.is_empty() {
                format!("{year} already has a plan wherever there is something to go on.")
            } else {
                format!(
                    "Planned {year}: {} monthly amounts in {categories} categories, from bills and your most recent plan.{yearly} What had a plan was left alone.",
                    plans.len()
                )
            }
        });
        let today = Month::today();
        st.budget.month = if year == today.year { today } else { Month::new(year, 1) };
        st.budget.set_view(1);
        after_budget_change(&app, st, result);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_year_cell_clicked(move |id, index| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        // The year grid runs December to January, left to right.
        st.budget.month = Month::new(st.budget.month.year, (12 - index).clamp(1, 12) as u32);
        st.budget.set_view(2);
        st.budget.detail = Some(Detail::Category(i64::from(id)));
        app.global::<BudgetUi>().set_message("".into());
        push_budget(&app, &st);
        push_detail(&app, &st, true);
    });
}

fn push_bills(app: &AppWindow, st: &AppState) {
    let ui = app.global::<BillsUi>();
    let today = today();
    let m = Month::of(today);
    let txs = crate::bills::nearby(st.register.transactions(), m.first_day(), m.last_day());
    let page = crate::bills::page(&st.budget.data.bills, &txs, today, &settle_estimates(st));
    let all = page.rows.len();
    let rows = crate::bills::filtered(page.rows, &ui.get_filter());
    ui.set_summary(if rows.len() == all { page.summary.into() } else { format!("{} of {all} bills match \"{}\"", rows.len(), ui.get_filter().trim()).into() });
    ui.set_rows(ModelRc::new(VecModel::from(rows)));
    ui.set_stats(ModelRc::new(VecModel::from(page.stats)));
}

fn push_upcoming(app: &AppWindow, st: &AppState) {
    let today = today();
    let txs = crate::bills::nearby(st.register.transactions(), today, today);
    app.set_reg_upcoming(crate::bills::upcoming_line(&st.budget.data.bills, &txs, today, &settle_estimates(st)).into());
}

fn wire_bills(app: &AppWindow, state: &Shared) {
    let ui = app.global::<BillsUi>();

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_filter_changed(move |_| {
        let Some(app) = weak.upgrade() else { return };
        push_bills(&app, &s.borrow());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_set_amount(move |bill, due, text, sign| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        set_bill_amount(&app, &mut guard, bill, &due, Some((&text, sign)));
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_clear_amount(move |bill, due| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        set_bill_amount(&app, &mut guard, bill, &due, None);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_edit(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let ui = app.global::<BillsUi>();
        let bill = st.budget.data.bills.iter().find(|b| b.id == i64::from(id)).cloned();
        let mut accounts = vec!["Any account".to_string()];
        accounts.extend(st.db.accounts().unwrap_or_default().into_iter().filter(|a| !a.archived).map(|a| a.name));
        let mut categories = vec!["No category".to_string()];
        categories.extend(st.db.categories().unwrap_or_default().into_iter().filter(|c| !c.archived).map(|c| c.name));
        if let Some(b) = &bill {
            if !b.account.is_empty() && !accounts.contains(&b.account) {
                accounts.push(b.account.clone());
            }
            if !b.category.is_empty() && !categories.contains(&b.category) {
                categories.push(b.category.clone());
            }
        }
        let to_model =
            |v: &[String]| ModelRc::new(VecModel::from(v.iter().map(|x| slint::SharedString::from(x.as_str())).collect::<Vec<_>>()));
        ui.set_accounts(to_model(&accounts));
        ui.set_categories(to_model(&categories));
        let mut kinds = vec![(0, String::new())];
        kinds.extend(accounts[1..].iter().map(|a| (1, a.clone())));
        kinds.extend(accounts[1..].iter().map(|a| (2, a.clone())));
        let choices: Vec<String> = kinds
            .iter()
            .map(|(k, a)| match k {
                1 => format!("Settles {a} (estimated)"),
                2 => format!("Pays the {a} statement"),
                _ => "Fixed amount".to_string(),
            })
            .collect();
        ui.set_settle_choices(to_model(&choices));
        let (kind, of) = match &bill {
            Some(b) if b.is_settle_up() => (1, b.settles.clone()),
            Some(b) if b.is_card() => (2, b.card.clone()),
            _ => (0, String::new()),
        };
        ui.set_e_settles(kinds.iter().position(|(k, a)| *k == kind && a.eq_ignore_ascii_case(&of)).unwrap_or(0) as i32);
        ui.set_e_kind(kind);
        ui.set_e_closing(bill.as_ref().and_then(|b| b.closing_day).map(|d| d.to_string()).unwrap_or_default().into());
        ui.set_e_window(bill.as_ref().and_then(|b| b.window_days).map(|w| w.to_string()).unwrap_or_default().into());
        st.bill_kinds = kinds;
        load_shared(&app, st, if kind == 1 { &of } else { "" });
        let index_of = |list: &[String], name: &str| list.iter().position(|x| x == name).unwrap_or(0) as i32;
        match &bill {
            Some(b) => {
                ui.set_edit_id(id);
                ui.set_e_name(b.name.as_str().into());
                ui.set_e_amount(ledgerly_core::money::format_cents(b.amount_cents.abs()).into());
                ui.set_e_income(b.amount_cents > 0);
                ui.set_e_repeat(crate::bills::repeat_index(b.every, b.interval));
                ui.set_e_start(b.start.format("%Y-%m-%d").to_string().into());
                ui.set_e_until(b.until.map(|u| u.format("%Y-%m-%d").to_string()).unwrap_or_default().into());
                ui.set_e_match(b.matcher.as_str().into());
                ui.set_e_account(index_of(&accounts, &b.account));
                ui.set_e_category(index_of(&categories, &b.category));
            }
            None => {
                ui.set_edit_id(-1);
                ui.set_e_name("".into());
                ui.set_e_amount("".into());
                ui.set_e_income(false);
                ui.set_e_repeat(0);
                ui.set_e_start(Month::today().add(1).first_day().format("%Y-%m-%d").to_string().into());
                ui.set_e_until("".into());
                ui.set_e_match("".into());
                ui.set_e_account(0);
                ui.set_e_category(0);
            }
        }
        st.bill_accounts = accounts;
        st.bill_categories = categories;
        ui.set_e_message("".into());
        ui.set_editing(true);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_save(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let ui = app.global::<BillsUi>();
        let date = |text: &str, what: &str| {
            chrono::NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d").map_err(|_| anyhow::anyhow!("{what} must be a date like 2026-12-01"))
        };
        let pick = |list: &[String], i: i32| if i <= 0 { String::new() } else { list.get(i as usize).cloned().unwrap_or_default() };
        let (kind, of) = st.bill_kinds.get(ui.get_e_settles().max(0) as usize).cloned().unwrap_or((0, String::new()));
        let settles = if kind == 1 { of.clone() } else { String::new() };
        let card = if kind == 2 { of.clone() } else { String::new() };
        let built = (|| -> anyhow::Result<NewBill> {
            let cents = if kind == 0 { ledgerly_core::money::parse_cents(&ui.get_e_amount())?.abs() } else { 0 };
            anyhow::ensure!(cents != 0 || kind != 0, "enter the amount");
            let closing_day = if kind == 2 {
                Some(ui.get_e_closing().trim().parse::<u32>().map_err(|_| anyhow::anyhow!("enter the day the statement closes (1-31)"))?)
            } else {
                None
            };
            let window = ui.get_e_window();
            let window_days = if window.trim().is_empty() {
                None
            } else {
                Some(window.trim().parse::<u32>().map_err(|_| anyhow::anyhow!("\"within\" takes a number of days"))?)
            };
            let last = crate::bills::REPEATS.len() as i32 - 1;
            let (_, every, interval) = crate::bills::REPEATS[ui.get_e_repeat().clamp(0, last) as usize];
            let until = ui.get_e_until();
            Ok(NewBill {
                name: ui.get_e_name().to_string(),
                account: pick(&st.bill_accounts, ui.get_e_account()),
                category: pick(&st.bill_categories, ui.get_e_category()),
                amount_cents: if ui.get_e_income() { cents } else { -cents },
                every,
                interval,
                start: date(&ui.get_e_start(), "The first date")?,
                until: if until.trim().is_empty() { None } else { Some(date(&until, "The end")?) },
                matcher: if kind == 1 { String::new() } else { ui.get_e_match().to_string() },
                settles: settles.clone(),
                window_days,
                card: card.clone(),
                closing_day,
            })
        })();
        // A settle-up's shared categories are saved with it.
        let shared: anyhow::Result<Vec<(i64, Option<i64>)>> = st
            .bill_shared
            .iter()
            .filter(|c| c.shared)
            .map(|c| {
                let usual = if c.usual.trim().is_empty() { None } else { Some(ledgerly_core::money::parse_cents(&c.usual)?) };
                Ok((c.category_id, usual))
            })
            .collect();
        let built = built.and_then(|b| shared.map(|s| (b, s)));
        let built = built.and_then(|(b, s)| {
            if !settles.is_empty() {
                st.db.set_shared_categories(&settles, &s)?;
            }
            Ok(b)
        });
        let id = ui.get_edit_id();
        match built.and_then(|b| st.db.save_bill((id >= 0).then_some(i64::from(id)), &b).map(|_| b)) {
            Ok(b) => {
                ui.set_editing(false);
                ui.set_message(format!("Saved \"{}\".", b.name.trim()).into());
                ui.set_message_warning(false);
                if let Ok(d) = st.db.budget_data() {
                    st.budget.data = d;
                }
                push_bills(&app, st);
                push_upcoming(&app, st);
                if app.get_page() == 6 {
                    push_cashflow(&app, st);
                }
            }
            Err(e) => ui.set_e_message(logged(format!("{e:#}")).into()),
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_settles_changed(move |index| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let (kind, of) = st.bill_kinds.get(index.max(0) as usize).cloned().unwrap_or((0, String::new()));
        app.global::<BillsUi>().set_e_kind(kind);
        load_shared(&app, st, if kind == 1 { &of } else { "" });
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_shared_toggled(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        if let Some(c) = st.bill_shared.get_mut(i as usize) {
            c.shared = !c.shared;
        }
        push_shared(&app, &st);
    });

    let s = state.clone();
    ui.on_shared_usual_edited(move |i, text| {
        // Kept as typed; the list is not redrawn, so the box keeps its focus.
        if let Some(c) = s.borrow_mut().bill_shared.get_mut(i as usize) {
            c.usual = text.to_string();
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_delete(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let ui = app.global::<BillsUi>();
        let id = i64::from(ui.get_edit_id());
        let name = st.budget.data.bills.iter().find(|b| b.id == id).map(|b| b.name.clone()).unwrap_or_default();
        match st.db.delete_bill(id).and_then(|_| st.db.budget_data()) {
            Ok(d) => {
                st.budget.data = d;
                ui.set_editing(false);
                ui.set_message(format!("Deleted \"{name}\".").into());
                ui.set_message_warning(false);
                push_bills(&app, st);
                push_upcoming(&app, st);
                if app.get_page() == 6 {
                    push_cashflow(&app, st);
                }
            }
            Err(e) => ui.set_e_message(logged(format!("{e:#}")).into()),
        }
    });
}

/// The next amount of each settle-up and card payment (the first occurrence not paid yet), by
/// bill id, as Cashflow works it out.
fn settle_estimates(st: &AppState) -> std::collections::HashMap<i64, i64> {
    let bills = &st.budget.data.bills;
    let mut out = std::collections::HashMap::new();
    let estimated: Vec<usize> = (0..bills.len()).filter(|&i| bills[i].is_settle_up() || bills[i].is_card()).collect();
    if estimated.is_empty() {
        return out;
    }
    let today = today();
    let txs: Vec<ledgerly_core::Tx> = st.register.transactions().cloned().collect();
    let shared = st.db.all_shared_categories().unwrap_or_default();
    let mut accounts: Vec<&str> = estimated.iter().map(|&i| bills[i].account.as_str()).collect();
    accounts.sort_unstable();
    accounts.dedup();
    for account in accounts {
        let (_, flows) = ledgerly_core::cashflow::cashflow(account, bills, &txs, &shared, today, today + chrono::Days::new(70));
        for &i in &estimated {
            if let Some(f) = flows.iter().find(|f| f.bill == i) {
                out.entry(bills[i].id).or_insert(f.amount);
            }
        }
    }
    out
}

/// Fills the bill editor's shared categories for `account` ("" clears them): what it is set to
/// share now, then the other categories seen there lately, biggest first.
fn load_shared(app: &AppWindow, st: &mut AppState, account: &str) {
    st.bill_shared.clear();
    if !account.is_empty() {
        let txs: Vec<ledgerly_core::Tx> = st.register.transactions().cloned().collect();
        let candidates = ledgerly_core::cashflow::shared_candidates(account, &st.budget.data.bills, &txs, today());
        let id = st.db.accounts().unwrap_or_default().into_iter().find(|a| a.name.eq_ignore_ascii_case(account)).map(|a| a.id);
        let current = id.and_then(|id| st.db.shared_categories(id).ok()).unwrap_or_default();
        for c in &current {
            let auto = candidates.iter().find(|x| x.0 == c.category_id).map_or(0, |x| x.2);
            let usual = c.usual_cents.map(ledgerly_core::money::format_cents).unwrap_or_default();
            st.bill_shared.push(SharedChoice { category_id: c.category_id, name: c.category.clone(), shared: true, auto, usual });
        }
        for (cid, name, auto) in candidates {
            if !current.iter().any(|c| c.category_id == cid) {
                st.bill_shared.push(SharedChoice { category_id: cid, name, shared: false, auto, usual: String::new() });
            }
        }
    }
    push_shared(app, st);
}

fn push_shared(app: &AppWindow, st: &AppState) {
    let rows: Vec<crate::SharedRow> = st
        .bill_shared
        .iter()
        .map(|c| crate::SharedRow {
            category_id: c.category_id as i32,
            name: c.name.as_str().into(),
            shared: c.shared,
            auto: format!("auto ≈ {}/mo", money(c.auto)).into(),
            usual: c.usual.as_str().into(),
        })
        .collect();
    app.global::<BillsUi>().set_e_shared(ModelRc::new(VecModel::from(rows)));
}

fn push_cashflow(app: &AppWindow, st: &mut AppState) {
    let ui = app.global::<CashflowUi>();
    let bills = st.budget.data.bills.clone();
    let open: Vec<String> = st.db.accounts().unwrap_or_default().into_iter().filter(|a| !a.archived).map(|a| a.name).collect();
    // Accounts with bills first: those are the ones with something to show.
    let with_bills = |n: &String| bills.iter().any(|b| b.account.eq_ignore_ascii_case(n));
    let mut accounts: Vec<String> = open.iter().filter(|n| with_bills(n)).cloned().collect();
    accounts.extend(open.iter().filter(|n| !with_bills(n)).cloned());
    if !accounts.contains(&st.cashflow_account) {
        // The account with the most bills: the one the money flows through.
        let busiest = open.iter().max_by_key(|n| bills.iter().filter(|b| b.account.eq_ignore_ascii_case(n)).count());
        st.cashflow_account = busiest.or(accounts.first()).cloned().unwrap_or_default();
    }
    let account = st.cashflow_account.clone();
    ui.set_accounts(ModelRc::new(VecModel::from(accounts.iter().map(|a| slint::SharedString::from(a.as_str())).collect::<Vec<_>>())));
    ui.set_account_index(accounts.iter().position(|a| *a == account).unwrap_or(0) as i32);
    st.cashflow_accounts = accounts;

    let today = today();
    let (label, months) = crate::cashflow::HORIZONS[st.cashflow_horizon.min(crate::cashflow::HORIZONS.len() - 1)];
    let until = today + chrono::Months::new(months);
    let txs: Vec<ledgerly_core::Tx> = st.register.transactions().cloned().collect();
    let shared = st.db.all_shared_categories().unwrap_or_default();
    let (start, flows) = ledgerly_core::cashflow::cashflow(&account, &bills, &txs, &shared, today, until);
    let min = st.db.min_balance(&account).ok().flatten();
    ui.set_rows(ModelRc::new(VecModel::from(crate::cashflow::rows(start, &flows, &bills, min, today))));
    ui.set_stats(ModelRc::new(VecModel::from(crate::cashflow::stats(start, &flows, min, today, until))));
    ui.set_subtitle(format!("{account}: today's balance through its unpaid bills, the next {label}").into());
    ui.set_min_balance(min.map(ledgerly_core::money::format_cents).unwrap_or_default().into());
    ui.set_horizon(st.cashflow_horizon as i32);
    let last = txs.iter().filter(|t| t.account == account).map(|t| t.date.as_str()).max().unwrap_or("");
    let stale = chrono::NaiveDate::parse_from_str(last, "%Y-%m-%d").is_ok_and(|d| (today - d).num_days() > 3);
    ui.set_message(if stale { format!("{account}'s transactions run to {}: the balance today may be out of date.", crate::register::pretty_date(last)).into() } else { "".into() });
}

/// Sets bill `id`'s amount on `due` from what was typed (an amount without a sign gets `sign`),
/// or with None goes back to its usual amount; then Cashflow, Bills and the coming-up line follow.
fn set_bill_amount(app: &AppWindow, st: &mut AppState, id: i32, due: &str, typed: Option<(&str, i32)>) {
    let result = (|| -> anyhow::Result<String> {
        let date = chrono::NaiveDate::parse_from_str(due, "%Y-%m-%d")?;
        let bill = st.budget.data.bills.iter().find(|b| b.id == i64::from(id)).ok_or_else(|| anyhow::anyhow!("that bill is gone"))?;
        let name = bill.name.clone();
        let cents = match typed {
            None => None,
            Some((text, sign)) => {
                let t = text.trim();
                anyhow::ensure!(!t.is_empty(), "type an amount (0 for nothing to pay)");
                let c = ledgerly_core::money::parse_cents(t)?;
                let explicit = t.starts_with('-') || t.starts_with('+') || t.starts_with('(');
                Some(if explicit { c } else { c.abs() * i64::from(sign.signum()) })
            }
        };
        st.db.set_bill_amount(i64::from(id), date, cents)?;
        let when = date.format("%-d %b");
        Ok(match cents {
            None => format!("{name} on {when}: back to the usual amount."),
            Some(0) if typed.is_some_and(|(_, sign)| sign > 0) => format!("{name} on {when}: nothing coming."),
            Some(0) => format!("{name} on {when}: nothing to pay."),
            Some(c) => format!("{name} on {when}: {}.", money(c)),
        })
    })();
    match result.and_then(|m| st.db.budget_data().map(|d| (m, d))) {
        Ok((m, d)) => {
            st.budget.data = d;
            push_cashflow(app, st);
            push_bills(app, st);
            push_upcoming(app, st);
            crate::notice::show(app, m.into());
        }
        Err(e) => crate::notice::show(app, logged(format!("{e:#}")).into()),
    }
}

fn wire_cashflow(app: &AppWindow, state: &Shared) {
    let ui = app.global::<CashflowUi>();

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_account_changed(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        if let Some(a) = st.cashflow_accounts.get(i.max(0) as usize).cloned() {
            st.cashflow_account = a;
        }
        push_cashflow(&app, st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_horizon_changed(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        st.cashflow_horizon = i.max(0) as usize;
        push_cashflow(&app, st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_set_amount(move |bill, due, text, sign| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        set_bill_amount(&app, &mut guard, bill, &due, Some((&text, sign)));
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_clear_amount(move |bill, due| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        set_bill_amount(&app, &mut guard, bill, &due, None);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_min_balance_edited(move |text| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let account = st.cashflow_account.clone();
        let result = if text.trim().is_empty() { Ok(None) } else { ledgerly_core::money::parse_cents(&text).map(|c| Some(c.abs())) };
        match result.and_then(|m| st.db.set_min_balance(&account, m)) {
            Ok(()) => push_cashflow(&app, st),
            Err(e) => app.global::<CashflowUi>().set_message(logged(format!("{e:#}")).into()),
        }
    });
}

/// Bank files waiting to be imported, and the one on screen.
#[derive(Default)]
pub struct Imports {
    pub queue: std::collections::VecDeque<PathBuf>,
    pub current: Option<PendingImport>,
    /// Files opened in this round, for "2 of 3".
    pub total: usize,
    pub done: usize,
    /// The accounts offered for an unknown bank account.
    pub accounts: Vec<String>,
    /// A Splitwise export on screen instead of a bank file.
    pub csv: Option<PendingCsv>,
}

pub struct PendingCsv {
    pub path: PathBuf,
    pub export: ledgerly_core::import::splitwise_csv::Export,
    pub account: String,
    /// Remembers the account chosen for this group's exports: "splitwise-csv:<group>".
    pub link: String,
    pub plan: ledgerly_core::import::splitwise_csv::Plan,
}

fn is_csv(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("csv"))
}

/// Opens a Splitwise export: the account is the Splitwise group's, or the one chosen for this
/// group's exports before; otherwise it is asked for.
fn start_csv(app: &AppWindow, st: &mut AppState, path: PathBuf) {
    use ledgerly_core::import::splitwise_csv as swcsv;
    let ui = app.global::<ImportUi>();
    let export = match swcsv::parse_file(&path) {
        Ok(e) => e,
        Err(e) => {
            ui.set_step(2);
            ui.set_about(path.display().to_string().into());
            ui.set_message(logged(format!("{e:#}")).into());
            ui.set_open(true);
            return;
        }
    };
    let group = swcsv::file_slug(&path);
    let link = format!("splitwise-csv:{group}");
    let account = st
        .db
        .splitwise_groups()
        .unwrap_or_default()
        .into_iter()
        .find(|g| swcsv::slug(&g.name) == group && !g.account.is_empty())
        .map(|g| g.account)
        .or_else(|| st.db.account_link(&link).ok().flatten());
    let lines = if export.lines.len() == 1 { "1 line".to_string() } else { format!("{} lines", export.lines.len()) };
    ui.set_about(format!("Splitwise export · {} · {lines}", export.members.join(", ")).into());
    // A new account is named after the others in the group.
    let me = [st.splitwise.owner_name.clone(), st.splitwise.books_of.as_ref().map(|b| b.1.clone())];
    let others: Vec<String> = export.members.iter().filter(|m| !me.iter().flatten().any(|n| n == *m)).cloned().collect();
    let suggestion = if others.is_empty() { export.members.join(" & ") } else { others.join(" & ") };
    st.imports.csv = Some(PendingCsv { path, export, account: account.clone().unwrap_or_default(), link, plan: Default::default() });
    match account {
        Some(_) => show_csv_preview(app, st),
        None => {
            ask_account(app, st, suggestion);
        }
    }
}

fn show_csv_preview(app: &AppWindow, st: &mut AppState) {
    use ledgerly_core::import::splitwise_csv as swcsv;
    let ui = app.global::<ImportUi>();
    let Some(cur) = st.imports.csv.as_mut() else { return };
    let labels = st.db.payment_labels().unwrap_or_default();
    let planned = st.db.rows_for_matching(&cur.account).and_then(|rows| {
        let me = swcsv::pick_member(&cur.export, &rows, &labels);
        let (entries, other) = swcsv::entries(&cur.export, me, &labels);
        Ok((me, st.db.plan_splitwise_csv(&cur.account, entries, other)?))
    });
    let (me, plan) = match planned {
        Ok(p) => p,
        Err(e) => {
            ui.set_message(logged(format!("{e:#}")).into());
            return;
        }
    };
    let lines: Vec<crate::ImportLine> = plan
        .new
        .iter()
        .rev()
        .map(|e| crate::ImportLine {
            date: e.date.format("%-d %b %Y").to_string().into(),
            payee: e.payee.as_str().into(),
            memo: if e.payment { "Settle-up".into() } else { e.category.as_str().into() },
            amount: money(e.amount_cents).into(),
            positive: e.amount_cents > 0,
        })
        .collect();
    let mut summary = format!("Into {} as {}: {} new · {} already in Ledgerly", cur.account, cur.export.members[me], plan.new.len(), plan.matched.len());
    if !plan.older.is_empty() {
        let last = plan.matched.iter().map(|(e, _, _)| e.date).max().map(|d| d.format("%-d %b %Y").to_string()).unwrap_or_default();
        summary.push_str(&format!(
            " · {} older lines without a match left out (before {last}, the last line Ledgerly has, history was recorded another way)",
            plan.older.len()
        ));
    }
    if plan.other_currency > 0 {
        summary.push_str(&format!(" · {} in another currency left out", plan.other_currency));
    }
    ui.set_summary(format!("{summary}.").into());
    let now = st.db.accounts().unwrap_or_default().into_iter().find(|a| a.name == cur.account).map_or(0, |a| a.balance_cents);
    let after = now + plan.new.iter().map(|e| e.amount_cents).sum::<i64>();
    let (check, ok) = match cur.export.totals.as_ref().and_then(|t| t.get(me)).copied() {
        Some(total) if total == after => (format!("Matches Splitwise's total balance: {}.", balance(total)), true),
        Some(total) => (format!("Splitwise's total balance is {}; Ledgerly will have {} (a difference of {}).", balance(total), balance(after), balance(after - total)), false),
        None => (String::new(), true),
    };
    ui.set_balance_check(check.into());
    ui.set_balance_ok(ok);
    ui.set_lines(ModelRc::new(VecModel::from(lines)));
    cur.plan = plan;
    ui.set_step(1);
    ui.set_open(true);
}

pub struct PendingImport {
    pub path: PathBuf,
    pub statement: ledgerly_core::import::ofx::Statement,
    pub account: String,
    /// The file's transactions the account does not have yet.
    pub new: Vec<ledgerly_core::import::ofx::OfxTx>,
    /// How many of those take over a row typed by hand.
    pub adopted: usize,
}

fn file_label(st: &AppState, path: &Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if st.imports.total > 1 { format!("{name} · {} of {}", st.imports.done + 1, st.imports.total) } else { name }
}

/// "Bank account …6789 · CHECKING · 255 transactions · 17 Oct 2025 – 17 Nov 2026"
fn statement_about(s: &ledgerly_core::import::ofx::Statement) -> String {
    let digits: String = s.acctid.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let tail = &digits[digits.len().saturating_sub(4)..];
    let mut parts = vec![format!("Bank account …{tail}")];
    if !s.kind.is_empty() {
        parts.push(s.kind.to_lowercase());
    }
    parts.push(if s.transactions.len() == 1 { "1 transaction".into() } else { format!("{} transactions", s.transactions.len()) });
    if let (Some(a), Some(b)) = (s.from, s.to) {
        parts.push(format!("{} – {}", a.format("%-d %b %Y"), b.format("%-d %b %Y")));
    }
    parts.join(" · ")
}

/// Queues bank files and shows the first if nothing is on screen.
/// One spelling per file, to tell a file opened again: absolute, links resolved (on Windows
/// without the \\?\ prefix canonicalize adds, as the file manager gives it).
fn same_file_path(path: &std::path::Path) -> PathBuf {
    let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = full.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(plain) => PathBuf::from(plain),
        None => full,
    }
}

pub fn open_import_files(app: &AppWindow, st: &mut AppState, paths: Vec<PathBuf>) {
    // A file double-clicked again while it is on screen or waiting is not imported twice.
    let open: Vec<PathBuf> = st.imports.current.iter().map(|c| c.path.clone()).chain(st.imports.csv.iter().map(|c| c.path.clone())).chain(st.imports.queue.iter().cloned()).collect();
    let mut paths: Vec<PathBuf> = paths.into_iter().map(|p| same_file_path(&p)).filter(|p| !open.contains(p)).collect();
    paths.dedup();
    if paths.is_empty() {
        return;
    }
    if st.imports.current.is_none() && st.imports.queue.is_empty() {
        st.imports.total = 0;
        st.imports.done = 0;
    }
    st.imports.total += paths.len();
    st.imports.queue.extend(paths);
    if st.imports.current.is_none() {
        next_import(app, st);
    }
}

fn next_import(app: &AppWindow, st: &mut AppState) {
    let ui = app.global::<ImportUi>();
    st.imports.current = None;
    st.imports.csv = None;
    let Some(path) = st.imports.queue.pop_front() else {
        // Bank files first, then any Splitwise groups queued.
        if !crate::splitwise_ui::next(app, st) {
            ui.set_open(false);
        }
        return;
    };
    ui.set_message("".into());
    ui.set_more(!st.imports.queue.is_empty() || !st.splitwise.queue.is_empty());
    ui.set_file_name(file_label(st, &path).into());
    st.imports.done += 1;
    if is_csv(&path) {
        start_csv(app, st, path);
        return;
    }
    let statement = match ledgerly_core::import::ofx::parse_file(&path) {
        Ok(s) => s,
        Err(e) => {
            ui.set_step(2);
            ui.set_about(path.display().to_string().into());
            ui.set_message(logged(format!("{e:#}")).into());
            ui.set_open(true);
            return;
        }
    };
    ui.set_about(statement_about(&statement).into());
    let link = st.db.account_link(&statement.acctid).ok().flatten();
    let suggestion = suggested_name(&statement);
    st.imports.current = Some(PendingImport { path, statement, account: link.clone().unwrap_or_default(), new: Vec::new(), adopted: 0 });
    match link {
        Some(_) => show_import_preview(app, st),
        None => {
            ask_account(app, st, suggestion);
        }
    }
}

/// Adds an account, from the Accounts page or an import: its name, or what to tell the user.
fn new_account(st: &AppState, name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Name the new account first.".into());
    }
    let same = |a: &str| a.to_lowercase() == name.to_lowercase();
    let existed = st.db.accounts().unwrap_or_default().iter().any(|a| same(&a.name));
    match st.db.add_account(name) {
        // The name is taken, or is an account's old name.
        Ok(got) if existed || !same(&got) => Err(format!("There is already an account called \"{got}\".")),
        Ok(got) => Ok(got),
        Err(e) => Err(logged(format!("{e:#}"))),
    }
}

/// Step 0: which account the file is for. "New account" comes first, with a name to start from.
fn ask_account(app: &AppWindow, st: &mut AppState, suggestion: String) {
    let ui = app.global::<ImportUi>();
    let accounts: Vec<String> = st.db.accounts().unwrap_or_default().into_iter().filter(|a| !a.archived).map(|a| a.name).collect();
    let mut choices = vec![slint::SharedString::from("New account")];
    choices.extend(accounts.iter().map(|a| slint::SharedString::from(a.as_str())));
    ui.set_accounts(ModelRc::new(VecModel::from(choices)));
    ui.set_account_index(0);
    ui.set_new_name(suggestion.into());
    st.imports.accounts = accounts;
    ui.set_step(0);
    ui.set_open(true);
}

/// A name for a new account from what the bank file says: "Chequing …6789".
fn suggested_name(s: &ledgerly_core::import::ofx::Statement) -> String {
    let digits: String = s.acctid.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let tail = &digits[digits.len().saturating_sub(4)..];
    let kind = match s.kind.to_uppercase().as_str() {
        "CHECKING" => "Chequing",
        "SAVINGS" => "Savings",
        "CREDITCARD" => "Credit card",
        "CREDITLINE" => "Line of credit",
        "MONEYMRKT" => "Money market",
        _ => "Bank account",
    };
    if tail.is_empty() { kind.to_string() } else { format!("{kind} …{tail}") }
}

fn show_import_preview(app: &AppWindow, st: &mut AppState) {
    let ui = app.global::<ImportUi>();
    let Some(cur) = st.imports.current.as_mut() else { return };
    let have = st.db.external_ids(&cur.account).unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    let mut new: Vec<ledgerly_core::import::ofx::OfxTx> = cur
        .statement
        .transactions
        .iter()
        .filter(|t| !t.fitid.is_empty() && !have.contains(&t.fitid) && seen.insert(t.fitid.clone()))
        .cloned()
        .collect();
    new.sort_by(|a, b| b.date.cmp(&a.date));
    let total = cur.statement.transactions.len();
    let items: Vec<(String, i64)> = new.iter().map(|t| (t.date.format("%Y-%m-%d").to_string(), t.amount_cents)).collect();
    let adopt = st.db.adoptions(&cur.account, &items).unwrap_or_else(|_| vec![None; items.len()]);
    let lines: Vec<crate::ImportLine> = new
        .iter()
        .zip(&adopt)
        .map(|(t, a)| crate::ImportLine {
            date: t.date.format("%-d %b %Y").to_string().into(),
            payee: if t.payee.is_empty() { t.memo.as_str().into() } else { t.payee.as_str().into() },
            memo: match a {
                Some(a) => format!("Matches \"{}\", typed for {}", a.payee, crate::register::pretty_date(&a.date)).into(),
                None if t.payee.is_empty() => "".into(),
                None => t.memo.as_str().into(),
            },
            amount: money(t.amount_cents).into(),
            positive: t.amount_cents > 0,
        })
        .collect();
    let adopted = adopt.iter().filter(|a| a.is_some()).count();
    let already = total - new.len();
    let matched = if adopted > 0 { format!(" · {adopted} matching rows typed by hand") } else { String::new() };
    ui.set_summary(
        if new.is_empty() {
            format!("Into {}: all {total} are already in Ledgerly.", cur.account)
        } else {
            format!("Into {}: {} new{matched} · {already} already in Ledgerly.", cur.account, new.len() - adopted)
        }
        .into(),
    );
    // The bank's own balance against what Ledgerly will hold after the import: a row typed by
    // hand that is taken over is in the balance already.
    let now = st.db.accounts().unwrap_or_default().into_iter().find(|a| a.name == cur.account).map_or(0, |a| a.balance_cents);
    let after = now + new.iter().zip(&adopt).filter(|(_, a)| a.is_none()).map(|(t, _)| t.amount_cents).sum::<i64>();
    let (check, ok) = match cur.statement.balance {
        Some((bank, on)) if bank == after => (format!("Matches the bank: {} on {}.", balance(bank), on.format("%-d %b")), true),
        Some((bank, on)) => (
            format!("The bank says {} on {}; Ledgerly will have {} (a difference of {}).", balance(bank), on.format("%-d %b"), balance(after), balance(after - bank)),
            false,
        ),
        None => (String::new(), true),
    };
    ui.set_balance_check(check.into());
    ui.set_balance_ok(ok);
    ui.set_lines(ModelRc::new(VecModel::from(lines)));
    cur.new = new;
    cur.adopted = adopted;
    ui.set_step(1);
    ui.set_open(true);
}

fn wire_imports(app: &AppWindow, state: &Shared) {
    let ui = app.global::<ImportUi>();

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_account_chosen(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let ui = app.global::<ImportUi>();
        // 0 is "New account", named in the field beside it.
        let account = match ui.get_account_index().max(0) as usize {
            0 => match new_account(st, &ui.get_new_name()) {
                Ok(name) => name,
                Err(text) => {
                    // Taken: the list has it.
                    ui.set_message(text.into());
                    return;
                }
            },
            i => match st.imports.accounts.get(i - 1) {
                Some(a) => a.clone(),
                None => return,
            },
        };
        ui.set_message("".into());
        if let Some(csv) = st.imports.csv.as_mut() {
            csv.account = account.clone();
            let link = csv.link.clone();
            if let Err(e) = st.db.set_account_link(&link, &account) {
                ui.set_message(logged(format!("{e:#}")).into());
                return;
            }
            show_csv_preview(&app, st);
            return;
        }
        let Some(cur) = st.imports.current.as_mut() else { return };
        let acctid = cur.statement.acctid.clone();
        cur.account = account.clone();
        if let Err(e) = st.db.set_account_link(&acctid, &account) {
            ui.set_message(logged(format!("{e:#}")).into());
            return;
        }
        show_import_preview(&app, st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_confirm(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        if let Some(result) = crate::splitwise_ui::confirm(st) {
            match result {
                Ok(message) => {
                    after_import(&app, st);
                    crate::notice::show(&app, message.into());
                    next_import(&app, st);
                }
                Err(e) => app.global::<ImportUi>().set_message(logged(format!("Could not import: {e:#}")).into()),
            }
            return;
        }
        if let Some(csv) = st.imports.csv.take() {
            match st.db.apply_splitwise_csv(&csv.account, &csv.plan.new) {
                Ok(n) => {
                    after_import(&app, st);
                    let name = csv.path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                    crate::notice::show(&app, format!("Imported {n} into {} from {name}.", csv.account).into());
                    next_import(&app, st);
                }
                Err(e) => {
                    app.global::<ImportUi>().set_message(logged(format!("Could not import: {e:#}")).into());
                    st.imports.csv = Some(csv);
                }
            }
            return;
        }
        let Some(cur) = st.imports.current.take() else { return };
        let Some(account_id) = st.db.accounts().unwrap_or_default().into_iter().find(|a| a.name == cur.account).map(|a| a.id) else { return };
        let txs: Vec<ledgerly_core::NewTx> = cur
            .new
            .iter()
            .map(|t| ledgerly_core::NewTx {
                id: format!("ofx:{account_id}:{}", t.fitid),
                source: "ofx".into(),
                account: cur.account.clone(),
                date: t.date.format("%Y-%m-%d").to_string(),
                payee: t.payee.clone(),
                category: String::new(),
                memo: t.memo.clone(),
                amount_cents: t.amount_cents,
                external_id: t.fitid.clone(),
            })
            .collect();
        let result = st.db.import_new(&txs).and_then(|n| reload_all(st).map(|took| (n, took)));
        match result {
            Ok((n, took)) => {
                push_register(&app, st, took);
                push_categories(&app, st);
                push_accounts(&app, st);
                push_upcoming(&app, st);
                let matched = if cur.adopted > 0 { format!(" ({} matched rows typed by hand)", cur.adopted) } else { String::new() };
                crate::notice::show(&app, format!("Imported {n} into {} from {}{matched}.", cur.account, cur.path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()).into());
                next_import(&app, st);
            }
            Err(e) => {
                app.global::<ImportUi>().set_message(logged(format!("Could not import: {e:#}")).into());
                st.imports.current = Some(cur);
            }
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_skip(move || {
        let Some(app) = weak.upgrade() else { return };
        next_import(&app, &mut s.borrow_mut());
    });

    // The desktop's file chooser blocks, so it runs on its own thread (as for attachments).
    let weak = app.as_weak();
    ui.on_pick_files(move || {
        let weak = weak.clone();
        std::thread::spawn(move || {
            let Some(paths) = rfd::FileDialog::new()
                .set_title("Import bank files or Splitwise exports")
                .add_filter("Bank files (OFX, QFX) and Splitwise exports (CSV)", &["ofx", "qfx", "qbo", "csv", "OFX", "QFX", "QBO", "CSV"])
                .pick_files()
            else {
                return;
            };
            let list: Vec<slint::SharedString> = paths.iter().map(|p| p.to_string_lossy().as_ref().into()).collect();
            let _ = weak.upgrade_in_event_loop(move |app| app.global::<ImportUi>().invoke_files_opened(ModelRc::new(VecModel::from(list))));
        });
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_files_opened(move |paths| {
        let Some(app) = weak.upgrade() else { return };
        let paths: Vec<PathBuf> = paths.iter().map(|p| PathBuf::from(p.as_str())).collect();
        app.set_page(0);
        open_import_files(&app, &mut s.borrow_mut(), paths);
    });
}

fn wire_splitwise(app: &AppWindow, state: &Shared) {
    use crate::splitwise_ui as sw;
    let ui = app.global::<crate::SettingsUi>();
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    let log = crate::applog::path();
    ui.set_log_path(log.as_deref().map(crate::applog::shown).unwrap_or_default().into());
    let weak = app.as_weak();
    ui.on_open_log(move || {
        let Some(app) = weak.upgrade() else { return };
        let Some(path) = &log else { return };
        if let Err(e) = crate::platform::open_path(path) {
            crate::notice::show(&app, format!("Could not open the log: {e:#}").into());
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_save_key(move |key| {
        let Some(app) = weak.upgrade() else { return };
        sw::save_key(&app, &mut s.borrow_mut(), &key);
    });
    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_since_edited(move || {
        let Some(app) = weak.upgrade() else { return };
        sw::since_edited(&app, &mut s.borrow_mut());
    });
    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_connect(move || {
        let Some(app) = weak.upgrade() else { return };
        sw::connect(&app, &mut s.borrow_mut());
    });
    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_group_toggled(move |i| {
        let Some(app) = weak.upgrade() else { return };
        sw::group_toggled(&app, &mut s.borrow_mut(), i.max(0) as usize);
    });
    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_group_account(move |i, choice| {
        let Some(app) = weak.upgrade() else { return };
        sw::group_account(&app, &mut s.borrow_mut(), i.max(0) as usize, choice.max(0) as usize);
    });
    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_person_picked(move |i| {
        let Some(app) = weak.upgrade() else { return };
        sw::person_picked(&app, &mut s.borrow_mut(), i.max(0) as usize);
    });
    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_save(move || {
        let Some(app) = weak.upgrade() else { return };
        sw::save(&app, &mut s.borrow_mut());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_splitwise_import(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let busy = st.imports.current.is_some() || st.splitwise.current.is_some() || app.global::<ImportUi>().get_open();
        if sw::start_import(&app, st) && !busy {
            st.imports.total = 0;
            st.imports.done = 0;
            next_import(&app, st);
        }
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_split_start(move |row| {
        let Some(app) = weak.upgrade() else { return };
        sw::split_start(&app, &mut s.borrow_mut(), row.max(0) as usize);
    });
    let (weak, s) = (app.as_weak(), state.clone());
    app.global::<crate::SplitUi>().on_share_edited(move |text| {
        let Some(app) = weak.upgrade() else { return };
        sw::share_edited(&app, &s.borrow(), &text);
    });
    let (weak, s) = (app.as_weak(), state.clone());
    app.global::<crate::SplitUi>().on_group_picked(move || {
        let Some(app) = weak.upgrade() else { return };
        sw::group_picked(&app, &mut s.borrow_mut());
    });
    let (weak, s) = (app.as_weak(), state.clone());
    app.global::<crate::SplitUi>().on_payer_picked(move || {
        let Some(app) = weak.upgrade() else { return };
        sw::payer_picked(&app, &s.borrow());
    });
    let (weak, s) = (app.as_weak(), state.clone());
    app.global::<crate::SplitUi>().on_create(move || {
        let Some(app) = weak.upgrade() else { return };
        sw::split_create(&app, &mut s.borrow_mut());
    });
}

/// Recomputes the report from the database (transactions may have changed) and shows it.
fn show_reports(app: &AppWindow, st: &mut AppState) {
    if let Err(e) = crate::reports_ui::load(&st.db, &mut st.reports) {
        app.global::<crate::ReportsUi>().set_message(logged(format!("Could not build the report: {e:#}")).into());
        return;
    }
    crate::reports_ui::push(app, &st.reports);
}

fn wire_reports(app: &AppWindow, state: &Shared) {
    use crate::reports_ui as reports;
    use ledgerly_core::reports::WorthGroup;
    let ui = app.global::<crate::ReportsUi>();

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_range_changed(move |range| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        st.reports.range = range.max(0) as usize;
        st.reports.selected = None;
        let _ = reports::save_prefs(&st.db, &st.reports);
        show_reports(&app, st);
    });
    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_group_toggled(move |g| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        if let Some(on) = st.reports.on.get_mut(g.max(0) as usize) {
            *on = !*on;
        }
        let _ = reports::save_prefs(&st.db, &st.reports);
        reports::push(&app, &st.reports);
    });
    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_line_toggled(move |l| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        if let Some(shown) = st.reports.lines.get_mut(l.max(0) as usize) {
            *shown = !*shown;
        }
        let _ = reports::save_prefs(&st.db, &st.reports);
        reports::push(&app, &st.reports);
    });
    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_month_picked(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.reports.selected = Some(i.max(0) as usize);
        reports::push(&app, &st.reports);
    });
    // The plot's size, for lines drawn in its own pixels.
    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_plot_resized(move |w, h| {
        let Some(app) = weak.upgrade() else { return };
        let Ok(mut st) = s.try_borrow_mut() else { return };
        st.reports.plot = (f64::from(w.max(1.0)), f64::from(h.max(1.0)));
        reports::push_paths(&app, &st.reports);
    });
    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_group_changed(move |account, group| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let group = WorthGroup::ALL[(group.max(0) as usize).min(WorthGroup::ALL.len() - 1)];
        if let Err(e) = st.db.set_worth_group(&account, group) {
            app.global::<crate::ReportsUi>().set_message(logged(format!("{e:#}")).into());
            return;
        }
        show_reports(&app, st);
    });
    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_account_counted(move |account, counted| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        if let Err(e) = st.db.set_worth_counted(&account, counted) {
            app.global::<crate::ReportsUi>().set_message(logged(format!("{e:#}")).into());
            return;
        }
        show_reports(&app, st);
    });
}

fn wire_delete(app: &AppWindow, state: &Shared) {
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_delete_start(move |row| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let Some(tx) = st.register.tx_at(row.max(0) as usize).cloned() else { return };
        app.set_del_title(format!("Delete \"{}\"?", if tx.payee.is_empty() { "this transaction" } else { tx.payee.as_str() }).into());
        let category = if tx.category.is_empty() { "uncategorised".to_string() } else { tx.category.clone() };
        app.set_del_detail(format!("{} · {} · {} · {}", crate::register::pretty_date(&tx.date), tx.account, category, money(tx.amount_cents)).into());
        app.set_del_message("".into());
        // A transfer's other side: offered for deleting too, ticked when Ledgerly created it.
        let other = st.register.link_of(&tx.id).cloned();
        app.set_del_other(other.as_ref().map(|(_, a)| a.as_str()).unwrap_or("").into());
        app.set_del_both(other.as_ref().is_some_and(|(id, _)| id.starts_with("transfer:")));
        st.delete_tx = Some(tx.id);
        app.set_del_open(true);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_delete_confirmed(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        if !st.delete_many.is_empty() {
            delete_marked(&app, st);
            return;
        }
        let Some(id) = st.delete_tx.clone() else { return };
        let what = app.get_del_title().trim_start_matches("Delete ").trim_end_matches('?').to_string();
        let other = st.register.link_of(&id).map(|(o, _)| o.clone()).filter(|_| app.get_del_both() && !app.get_del_other().is_empty());
        let result = match &other {
            Some(o) => st.db.delete_transaction(o).and_then(|a| Ok(a + st.db.delete_transaction(&id)?)),
            None => st.db.delete_transaction(&id),
        };
        match result {
            Ok(files) => {
                st.delete_tx = None;
                app.set_del_open(false);
                app.set_selected(-1);
                after_import(&app, st);
                crate::notice::show(&app, format!("Deleted {what}.{}", kept_files(files)).into());
            }
            Err(e) => app.set_del_message(logged(format!("Not deleted: {e:#}")).into()),
        }
    });
}

/// The picked transactions, without split parts whose whole transaction is picked too (what
/// is done to the whole is done to its parts).
fn marked_wholes(st: &AppState) -> Vec<Tx> {
    let txs = st.register.marked_txs();
    let ids: std::collections::HashSet<&str> = txs.iter().map(|t| t.id.as_str()).collect();
    txs.iter().filter(|t| st.register.split_parent(&t.id).is_none_or(|p| !ids.contains(p))).cloned().collect()
}

/// "3 Nov – 20 Nov 2026", or one date.
fn date_span(txs: &[Tx]) -> String {
    let (Some(first), Some(last)) = (txs.iter().map(|t| t.date.as_str()).min(), txs.iter().map(|t| t.date.as_str()).max()) else { return String::new() };
    if first == last { crate::register::pretty_date(first) } else { format!("{} – {}", crate::register::pretty_date(first), crate::register::pretty_date(last)) }
}

/// "Visa", "Visa and Chequing", "Visa, Chequing and Savings": each once, in order.
pub fn and_list(names: impl IntoIterator<Item = String>) -> String {
    let mut seen: Vec<String> = Vec::new();
    for n in names {
        if !seen.contains(&n) {
            seen.push(n);
        }
    }
    match seen.len() {
        0 => String::new(),
        1 => seen.remove(0),
        _ => {
            let last = seen.pop().unwrap_or_default();
            format!("{} and {last}", seen.join(", "))
        }
    }
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

fn wire_marks(app: &AppWindow, state: &Shared) {
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_row_clicked(move |row, ctrl, shift| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let Ok(row) = usize::try_from(row) else { return };
        let anchor = usize::try_from(app.get_selected()).ok().filter(|&a| a < st.register.model_len());
        match (shift, anchor) {
            // Shift keeps the row the range started from selected.
            (true, Some(a)) => st.register.mark_range(a, row),
            _ if ctrl => {
                st.register.toggle_mark(row, anchor);
                app.set_selected(row as i32);
            }
            _ => {
                st.register.clear_marks();
                app.set_selected(row as i32);
            }
        }
        push_marks(&app, &st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_mark_all(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.register.mark_all();
        push_marks(&app, &st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_marks_clear(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        st.register.clear_marks();
        push_marks(&app, &st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_marked_category_picked(move |category| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let message = set_marked_category(st, &category);
        after_import(&app, st);
        crate::notice::show(&app, message.into());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_marked_split_start(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let txs = st.register.marked_txs();
        crate::splitwise_ui::split_start_many(&app, st, txs);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_marked_delete_start(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let txs = marked_wholes(&st);
        if txs.is_empty() {
            return;
        }
        let total: i64 = txs.iter().map(|t| t.amount_cents).sum();
        app.set_del_title(format!("Delete {}?", plural(txs.len(), "transaction")).into());
        app.set_del_detail(format!("{} · {} · total {}", date_span(&txs), and_list(txs.iter().map(|t| t.account.clone())), money(total)).into());
        app.set_del_message("".into());
        // Transfers whose other side is not picked: offered for deleting too, ticked when
        // Ledgerly created every one of them.
        let ids: std::collections::HashSet<&str> = txs.iter().map(|t| t.id.as_str()).collect();
        let others: Vec<(String, String)> = txs.iter().filter_map(|t| st.register.link_of(&t.id).cloned()).filter(|(o, _)| !ids.contains(o.as_str())).collect();
        app.set_del_other(and_list(others.iter().map(|(_, a)| a.clone())).into());
        app.set_del_both(!others.is_empty() && others.iter().all(|(o, _)| o.starts_with("transfer:")));
        st.delete_tx = None;
        st.delete_many = txs.into_iter().map(|t| t.id).collect();
        app.set_del_open(true);
    });
}

/// Files every picked row under `category` ("" clears it). Returns what to tell.
fn set_marked_category(st: &mut AppState, category: &str) -> String {
    if category == "Transfer" || category.starts_with(crate::picker::TRANSFER_TO) {
        return "Transfers are linked one row at a time: click the row's category.".into();
    }
    let id = if category.is_empty() {
        None
    } else {
        match st.categories_id(category) {
            Ok(id) => Some(id),
            Err(e) => return logged(format!("Could not change the category: {e:#}")),
        }
    };
    let (mut changed, mut unlinked, mut unsplit) = (0, 0, 0);
    let mut failed: Vec<String> = Vec::new();
    for tx in marked_wholes(st) {
        if id == tx.category_id && st.register.link_of(&tx.id).is_none() {
            continue;
        }
        let linked = st.register.link_of(&tx.id).is_some();
        let split = st.register.is_split(&tx.id);
        let result = (|| -> anyhow::Result<()> {
            if linked {
                st.db.unlink_transfer(&tx.id)?;
            }
            match id {
                Some(id) => st.db.set_transaction_category(&tx.id, id),
                None => st.db.clear_transaction_category(&tx.id),
            }
        })();
        match result {
            Ok(()) => {
                changed += 1;
                unlinked += usize::from(linked);
                unsplit += usize::from(split && id.is_some());
            }
            Err(e) => failed.push(format!("{}: {e:#}", if tx.payee.is_empty() { tx.date.clone() } else { tx.payee.clone() })),
        }
    }
    let mut text = match (changed, id) {
        (0, _) => "Nothing to change: they are all like that already.".to_string(),
        (n, Some(_)) => format!("{} under {category} now.", plural(n, "transaction")),
        (n, None) => format!("{} without a category now.", plural(n, "transaction")),
    };
    if unlinked > 0 {
        text.push_str(&format!(" {} no longer linked as transfers.", plural(unlinked, "row")));
    }
    if unsplit > 0 {
        text.push_str(&format!(" {} no longer split.", plural(unsplit, "row")));
    }
    if !failed.is_empty() {
        text = logged(format!("{text} Not changed: {}", failed.join("; ")));
    }
    text
}

/// After a delete: where the deleted transactions' attachments went.
fn kept_files(n: usize) -> String {
    match n {
        0 => String::new(),
        1 => " The attached file stays on the Attachments page.".to_string(),
        n => format!(" The {n} attached files stay on the Attachments page."),
    }
}

/// Deletes the picked rows after the confirmation, with the other sides of their transfers
/// when the box is ticked. A row that cannot go (a part of a split) stays.
fn delete_marked(app: &AppWindow, st: &mut AppState) {
    let ids = std::mem::take(&mut st.delete_many);
    let both = app.get_del_both() && !app.get_del_other().is_empty();
    let by_id = st.register.by_id().into_iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<HashMap<String, Tx>>();
    let (mut deleted, mut files) = (0, 0);
    let mut failed: Vec<String> = Vec::new();
    for id in &ids {
        let other = st.register.link_of(id).map(|(o, _)| o.clone()).filter(|o| both && !ids.contains(o));
        let result = match &other {
            Some(o) => st.db.delete_transaction(o).and_then(|a| Ok(a + st.db.delete_transaction(id)?)),
            None => st.db.delete_transaction(id),
        };
        match result {
            Ok(n) => {
                deleted += 1;
                files += n;
            }
            Err(e) => failed.push(format!("{} ({e:#})", by_id.get(id).map_or(id.as_str(), |t| if t.payee.is_empty() { t.date.as_str() } else { t.payee.as_str() }))),
        }
    }
    app.set_del_open(false);
    app.set_selected(-1);
    after_import(app, st);
    let mut text = format!("Deleted {}.{}", plural(deleted, "transaction"), kept_files(files));
    if !failed.is_empty() {
        text = logged(format!("{text} Kept: {}.", failed.join("; ")));
    }
    crate::notice::show(app, text.into());
}

impl AppState {
    /// The id of an active category by name.
    fn categories_id(&self, name: &str) -> anyhow::Result<i64> {
        self.db
            .categories()?
            .into_iter()
            .find(|c| c.name == name && !c.archived)
            .map(|c| c.id)
            .ok_or_else(|| anyhow::anyhow!("\"{name}\" is not an active category"))
    }
}

/// Selects a transaction again after the list was rebuilt.
pub fn reselect(app: &AppWindow, st: &AppState, tx_id: &str) {
    app.set_selected(st.register.visible_index_of(tx_id).map_or(-1, |i| i as i32));
}

/// Selects `tx_id` and scrolls the register to it, widening the view if the filter hides it.
pub(crate) fn show_transaction(app: &AppWindow, st: &mut AppState, tx_id: &str) {
    if st.register.visible_index_of(tx_id).is_none() {
        crate::labels_ui::filter_register(app, st, None);
        st.register.accounts = None;
        st.register.uncategorised_only = false;
        app.set_reg_search("".into());
        let took = st.register.set_filter("");
        push_register(app, st, took);
        push_side_accounts(app, st);
    }
    let Some(i) = st.register.visible_index_of(tx_id) else { return };
    app.set_selected(i as i32);
    let row = app.global::<crate::Theme>().get_row_height();
    app.set_list_viewport_y(-((i as f32 - 3.0).max(0.0) * row));
}

fn wire_transfers(app: &AppWindow, state: &Shared) {
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_transfer_jump(move |row| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(tx) = st.register.tx_at(row.max(0) as usize).cloned() else { return };
        let Some((other, account)) = st.register.link_of(&tx.id).cloned() else { return };
        show_transaction(&app, st, &other);
        crate::notice::show(&app, format!("The other side of the transfer, in {account}.").into());
    });
}

/// "-12.34" for -1234 cents: what the edit dialog shows and reads back.
fn plain_cents(cents: i64) -> String {
    format!("{}{}.{:02}", if cents < 0 { "-" } else { "" }, cents.unsigned_abs() / 100, cents.unsigned_abs() % 100)
}

fn wire_edit(app: &AppWindow, state: &Shared) {
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_edit_start(move |row| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let Some(tx) = st.register.tx_at(row.max(0) as usize).cloned() else { return };
        let category = if tx.category.is_empty() { "uncategorised".to_string() } else { tx.category.clone() };
        app.set_edit_about(format!("{} · {category}", tx.account).into());
        app.set_edit_date(tx.date.as_str().into());
        app.set_edit_payee(tx.payee.as_str().into());
        app.set_edit_memo(tx.memo.as_str().into());
        app.set_edit_amount(plain_cents(tx.amount_cents).into());
        let note = match (tx.source.as_str(), st.register.link_of(&tx.id)) {
            (_, Some((other, account))) if other.starts_with("transfer:") => {
                format!("The other side of this transfer, in {account}, follows a new date and amount.")
            }
            (_, Some((_, account))) => format!("The other side of this transfer, in {account}, stays as it is."),
            ("splitwise", None) => "A new amount here is replaced by Splitwise's on the next import; the date and text stay.".to_string(),
            _ => String::new(),
        };
        app.set_edit_note(note.into());
        app.set_edit_message("".into());
        app.set_edit_new(false);
        st.edit_tx = Some(tx.id);
        app.set_edit_open(true);
    });

    // A new transaction typed by hand, in the same dialog with an account to pick.
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_new_start(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let open: Vec<ledgerly_core::Account> = match st.db.accounts() {
            Ok(a) => a.into_iter().filter(|a| !a.archived).collect(),
            Err(e) => return crate::notice::show(&app, format!("Could not list the accounts: {e:#}").into()),
        };
        let latest = open.iter().enumerate().max_by(|a, b| a.1.last_date.cmp(&b.1.last_date)).map_or(0, |(i, _)| i);
        let accounts: Vec<String> = open.into_iter().map(|a| a.name).collect();
        if accounts.is_empty() {
            crate::notice::show(&app, "Add an account first: import a bank file.".into());
            return;
        }
        // The selected row's account, or the one account picked in the sidebar, or the account
        // used last.
        let preferred = usize::try_from(app.get_selected())
            .ok()
            .and_then(|r| st.register.tx_at(r))
            .map(|t| t.account.clone())
            .or_else(|| st.register.accounts.as_ref().filter(|p| p.len() == 1).and_then(|p| p.iter().next().cloned()));
        let index = preferred.and_then(|p| accounts.iter().position(|a| *a == p)).unwrap_or(latest);
        app.set_edit_accounts(ModelRc::new(VecModel::from(accounts.iter().map(|a| slint::SharedString::from(a.as_str())).collect::<Vec<_>>())));
        app.set_edit_account_index(index as i32);
        app.set_edit_about("Typed by hand: a bank import of the same amount within a week takes this row over.".into());
        app.set_edit_date(chrono::Local::now().date_naive().format("%Y-%m-%d").to_string().into());
        app.set_edit_payee("".into());
        app.set_edit_memo("".into());
        app.set_edit_amount("".into());
        app.set_edit_note("".into());
        app.set_edit_message("".into());
        app.set_edit_new(true);
        st.edit_tx = None;
        app.set_edit_open(true);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_edit_save(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        // The register writes "−" (a real minus); typing it back must work too.
        let amount_text = app.get_edit_amount().replace('−', "-");
        let amount = match ledgerly_core::money::parse_cents(&amount_text) {
            Ok(a) if !amount_text.trim().is_empty() => a,
            _ => return app.set_edit_message(format!("\"{}\" is not an amount like -12.34.", app.get_edit_amount()).into()),
        };
        let date = app.get_edit_date().trim().to_string();
        if app.get_edit_new() {
            let account = app.get_edit_accounts().row_data(app.get_edit_account_index().max(0) as usize).unwrap_or_default();
            match st.db.add_transaction(&account, &date, &app.get_edit_payee(), &app.get_edit_memo(), amount) {
                Ok(id) => {
                    app.set_edit_open(false);
                    after_import(&app, st);
                    show_transaction(&app, st, &id);
                    crate::notice::show(&app, format!("Added to {account}. Pick its category in the register.").into());
                }
                Err(e) => app.set_edit_message(logged(format!("{e:#}")).into()),
            }
            return;
        }
        let Some(id) = st.edit_tx.clone() else { return };
        match st.db.update_transaction(&id, &date, &app.get_edit_payee(), &app.get_edit_memo(), amount) {
            Ok(mirrored) => {
                st.edit_tx = None;
                app.set_edit_open(false);
                after_import(&app, st);
                reselect(&app, st, &id);
                let also = if mirrored { " The other side of the transfer followed." } else { "" };
                crate::notice::show(&app, format!("Saved.{also}").into());
            }
            Err(e) => app.set_edit_message(logged(format!("{e:#}")).into()),
        }
    });
}

/// Asks which row is the other side of a transfer, the suggested one picked.
fn open_link_dialog(app: &AppWindow, st: &mut AppState, tx: &ledgerly_core::Tx, account: &str, candidates: Vec<ledgerly_core::transfers::Candidate>) {
    let day = |d: &str| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok();
    let rows: Vec<crate::LinkRow> = candidates
        .iter()
        .map(|c| {
            let mut detail = vec![if c.category.is_empty() { "Uncategorised".to_string() } else { c.category.clone() }];
            if let (Some(a), Some(b)) = (day(&tx.date), day(&c.date)) {
                detail.push(match (b - a).num_days().abs() {
                    0 => "same day".to_string(),
                    1 => "1 day apart".to_string(),
                    n => format!("{n} days apart"),
                });
            }
            let off = c.amount_cents + tx.amount_cents;
            if off != 0 {
                detail.push(format!("{} different", balance(off.abs())));
            }
            crate::LinkRow {
                date: crate::register::pretty_date(&c.date).into(),
                payee: c.payee.as_str().into(),
                detail: detail.join(" · ").into(),
                amount: money(c.amount_cents).into(),
                positive: c.amount_cents > 0,
                suggested: c.suggested,
            }
        })
        .collect();
    app.set_link_title(format!("Transfer with {account}").into());
    app.set_link_subtitle(format!("{} · {} · {} · {}", crate::register::pretty_date(&tx.date), tx.account, money(tx.amount_cents), tx.payee).into());
    // Only a suggestion is picked for you.
    app.set_link_index(if rows.first().is_some_and(|r| r.suggested) { 0 } else { -1 });
    app.set_link_rows(ModelRc::new(VecModel::from(rows)));
    st.link_pending = Some((tx.id.clone(), account.to_string(), candidates.into_iter().map(|c| c.id).collect()));
    app.set_link_open(true);
}

fn wire_link(app: &AppWindow, state: &Shared) {
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_link_confirm(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some((tx_id, account, ids)) = st.link_pending.clone() else { return };
        let Some(other) = ids.get(app.get_link_index().max(0) as usize).cloned() else { return };
        let result = st.db.link_transfer_to(&tx_id, &other);
        st.link_pending = None;
        app.set_link_open(false);
        after_import(&app, st);
        reselect(&app, st, &tx_id);
        crate::notice::show(&app, match result {
            Ok(()) => format!("Linked with the other side in {account}."),
            Err(e) => logged(format!("Could not link the transfer: {e:#}")),
        }
        .into());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_link_create(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some((tx_id, account, _)) = st.link_pending.take() else { return };
        let result = st.db.create_transfer_side(&tx_id, &account);
        app.set_link_open(false);
        after_import(&app, st);
        reselect(&app, st, &tx_id);
        crate::notice::show(&app, match result {
            Ok(_) => format!("Added the other side in {account}."),
            Err(e) => logged(format!("Could not add the other side: {e:#}")),
        }
        .into());
    });
}

fn wire_parts(app: &AppWindow, state: &Shared) {
    use crate::parts_ui as parts;
    app.set_parts_rows(ModelRc::from(state.borrow().parts.model.clone()));

    let (weak, s) = (app.as_weak(), state.clone());
    app.on_parts_start(move |row| {
        let Some(app) = weak.upgrade() else { return };
        parts::start(&app, &mut s.borrow_mut(), row.max(0) as usize);
    });
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_parts_amount_edited(move |i, text| {
        let Some(app) = weak.upgrade() else { return };
        parts::amount_edited(&app, &mut s.borrow_mut(), i.max(0) as usize, &text);
    });
    let s = state.clone();
    app.on_parts_memo_edited(move |i, text| parts::memo_edited(&mut s.borrow_mut(), i.max(0) as usize, &text));
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_parts_category_picked(move |i, name| {
        let Some(app) = weak.upgrade() else { return };
        parts::category_picked(&app, &mut s.borrow_mut(), i.max(0) as usize, &name);
    });
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_parts_add(move || {
        let Some(app) = weak.upgrade() else { return };
        parts::add_line(&app, &mut s.borrow_mut());
    });
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_parts_remove(move |i| {
        let Some(app) = weak.upgrade() else { return };
        parts::remove_line(&app, &mut s.borrow_mut(), i.max(0) as usize);
    });
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_parts_save(move || {
        let Some(app) = weak.upgrade() else { return };
        parts::save(&app, &mut s.borrow_mut());
    });
    let (weak, s) = (app.as_weak(), state.clone());
    app.on_parts_unsplit(move || {
        let Some(app) = weak.upgrade() else { return };
        parts::unsplit(&app, &mut s.borrow_mut());
    });
}
