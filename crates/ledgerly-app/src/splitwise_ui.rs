//! Splitwise in the window: the Settings page (key, groups and their accounts), the Register's
//! Splitwise import (shown in the bank-file import dialog, one group after another) and the
//! right-click split. Network calls run on the UI thread: they are short, and it keeps the
//! headless check able to drive them through a stand-in API.

use crate::AppWindow;
use crate::applog::logged;
use crate::controller::{AppState, after_import};
use crate::register::{money, pretty_date};
use crate::{ImportLine, ImportUi, SettingsUi, SplitUi};
use anyhow::{Context, Result, anyhow, bail};
use chrono::{Local, NaiveDate};
use ledgerly_core::splitwise::{self, Api, GroupLink, Http, NewExpense, Plan};
use ledgerly_core::{Tx, secrets};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

const SINCE: &str = "splitwise_since";

#[derive(Default)]
pub struct SwState {
    /// Set by the headless check; otherwise made from the keyring's key when first needed.
    pub api: Option<Rc<dyn Api>>,
    /// May read the desktop keyring (false in the headless check, so it never touches yours).
    pub keyring: bool,
    /// The key owner's Splitwise id, once asked.
    pub key_owner: Option<i64>,
    /// Everyone in the key's groups but the key owner, and the owner's own name, once the groups
    /// are loaded: the choices for whose books these are.
    pub people: Vec<(i64, String)>,
    pub owner_name: Option<String>,
    /// Whose books these are as the Settings page shows it (None: the key owner's).
    pub books_of: Option<(i64, String)>,
    /// The Settings page's groups, as edited and not saved yet.
    pub groups: Vec<GroupChoice>,
    /// Its account choices after "New account".
    pub accounts: Vec<String>,
    /// Groups still to import, and the one in the dialog with what it would do.
    pub queue: VecDeque<GroupLink>,
    pub current: Option<(String, Plan)>,
    /// The transactions being split (one expense for all of them) and the groups offered.
    pub split_txs: Vec<Tx>,
    pub split_groups: Vec<GroupLink>,
    /// The members of the group picked in the Split dialog, these books' owner first: the
    /// choices for "Paid by". `split_me` is that owner.
    pub split_members: Vec<(i64, String)>,
    pub split_me: i64,
    /// Each group's members as Splitwise last said, fetched when first needed.
    pub members: HashMap<i64, Vec<(i64, String)>>,
    /// The Settings page has changes not saved yet.
    pub dirty: bool,
}

pub struct GroupChoice {
    pub id: i64,
    pub name: String,
    /// Every member; empty until the groups are loaded from Splitwise.
    pub members: Vec<(i64, String)>,
    pub import: bool,
    /// "" for a new account named after the other person.
    pub account: String,
}

impl GroupChoice {
    /// The others' first names, as seen by `user` (all of them while that is not known).
    fn others(&self, user: Option<i64>) -> Vec<String> {
        self.members.iter().filter(|(id, _)| Some(*id) != user).map(|(_, n)| n.clone()).collect()
    }

    fn new_account_name(&self, user: Option<i64>) -> String {
        self.others(user).into_iter().next().unwrap_or_else(|| self.name.clone())
    }
}

fn plain(cents: i64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

/// What they owe of `cost`: an amount ("43.10") or a percentage ("40%").
fn share_cents(text: &str, cost: i64) -> Result<i64> {
    let t = text.trim().replace('−', "-");
    let share = match t.strip_suffix('%') {
        Some(p) => {
            let pct: f64 = p.trim().parse().map_err(|_| anyhow!("\"{t}\" is not a percentage"))?;
            (cost as f64 * pct / 100.0).round() as i64
        }
        None => ledgerly_core::money::parse_cents(&t).with_context(|| format!("\"{t}\" is not an amount"))?.abs(),
    };
    if share <= 0 || share > cost {
        bail!("What is owed can be from 0.01 up to {} (100%).", plain(cost));
    }
    Ok(share)
}

/// Shows what the share field comes to, as it is typed.
pub fn share_edited(app: &AppWindow, st: &AppState, text: &str) {
    let ui = app.global::<SplitUi>();
    let Some(cost) = split_cost(&st.splitwise.split_txs) else { return };
    match share_cents(text, cost) {
        Ok(c) => {
            ui.set_share_hint(format!("${} of ${} ({:.0}%)", plain(c), plain(cost), c as f64 * 100.0 / cost as f64).into());
            ui.set_share_ok(true);
        }
        Err(e) => {
            ui.set_share_hint(if text.trim().is_empty() { "An amount like 43.10, or a percentage like 40%".into() } else { format!("{e:#}").into() });
            ui.set_share_ok(false);
        }
    }
}

fn api(st: &mut AppState) -> Result<Rc<dyn Api>> {
    if let Some(a) = &st.splitwise.api {
        return Ok(a.clone());
    }
    if !st.splitwise.keyring {
        bail!("Splitwise is not connected");
    }
    let key = secrets::read(&secrets::SPLITWISE)?.ok_or_else(|| anyhow!("No Splitwise key yet: paste one in Settings."))?;
    let a: Rc<dyn Api> = Rc::new(Http::new(&key));
    st.splitwise.api = Some(a.clone());
    Ok(a)
}

fn key_owner(st: &mut AppState) -> Result<i64> {
    if let Some(m) = st.splitwise.key_owner {
        return Ok(m);
    }
    let m = api(st)?.current_user()?;
    st.splitwise.key_owner = Some(m);
    Ok(m)
}

/// The Splitwise user these books belong to: the one saved in Settings, else the key's owner.
fn me(st: &mut AppState) -> Result<i64> {
    match st.db.splitwise_books_of()? {
        Some((id, _)) => Ok(id),
        None => key_owner(st),
    }
}

/// Refuses a group the books' owner is not in: every amount would come out wrong.
fn check_member(st: &AppState, group: &splitwise::Group, me: i64) -> Result<()> {
    if group.has(me) {
        return Ok(());
    }
    let who = st.db.splitwise_books_of()?.map_or_else(|| "The key's owner".to_string(), |(_, n)| n);
    bail!("{who} is not in \"{}\": pick who you are in Settings, or stop importing that group.", group.name)
}

/// The date imports start from; empty for all of history.
fn since(st: &AppState) -> String {
    st.db.setting(SINCE).ok().flatten().unwrap_or_default()
}

fn set_dirty(app: &AppWindow, st: &mut AppState, dirty: bool) {
    st.splitwise.dirty = dirty;
    app.global::<SettingsUi>().set_dirty(dirty);
}

pub fn since_edited(app: &AppWindow, st: &mut AppState) {
    set_dirty(app, st, true);
}

/// The groups that import into an account.
fn linked(st: &AppState) -> Vec<GroupLink> {
    st.db.splitwise_groups().unwrap_or_default().into_iter().filter(|g| g.import && !g.account.is_empty()).collect()
}

pub fn push_ready(app: &AppWindow, st: &AppState) {
    app.set_splitwise_ready(!linked(st).is_empty());
}

// ---- Settings ----

fn key_status(st: &AppState) -> String {
    if !st.splitwise.keyring {
        return if st.splitwise.api.is_some() { "connected".into() } else { "not checked".into() };
    }
    match secrets::read(&secrets::SPLITWISE) {
        Ok(Some(_)) => "saved in the keyring".into(),
        Ok(None) => "none yet".into(),
        Err(e) => format!("keyring unavailable ({e:#})"),
    }
}

pub fn show_settings(app: &AppWindow, st: &mut AppState) {
    let ui = app.global::<SettingsUi>();
    ui.set_key_status(key_status(st).into());
    ui.set_since(since(st).into());
    let labels = st.db.payment_labels().unwrap_or_default();
    ui.set_pay_sent(labels.sent.into());
    ui.set_pay_received(labels.received.into());
    if st.splitwise.groups.is_empty() {
        st.splitwise.groups = st
            .db
            .splitwise_groups()
            .unwrap_or_default()
            .into_iter()
            .map(|g| GroupChoice { id: g.group_id, name: g.name, members: Vec::new(), import: g.import, account: g.account })
            .collect();
        st.splitwise.books_of = st.db.splitwise_books_of().ok().flatten();
        set_dirty(app, st, false);
    }
    app.global::<SettingsUi>().set_dirty(st.splitwise.dirty);
    push_groups(app, st);
}

/// The user the Settings page is set to, as far as it is known.
fn chosen(st: &AppState) -> Option<i64> {
    st.splitwise.books_of.as_ref().map(|(id, _)| *id).or(st.splitwise.key_owner)
}

fn push_people(app: &AppWindow, st: &AppState) {
    let sw = &st.splitwise;
    let owner = match &sw.owner_name {
        Some(n) => format!("{n} (key owner)"),
        None => "The key's owner".to_string(),
    };
    let mut people = sw.people.clone();
    if let Some(b) = &sw.books_of
        && !people.iter().any(|(id, _)| *id == b.0)
    {
        people.push(b.clone());
    }
    let mut names: Vec<SharedString> = vec![owner.into()];
    names.extend(people.iter().map(|(_, n)| SharedString::from(n.as_str())));
    let index = sw.books_of.as_ref().and_then(|b| people.iter().position(|(id, _)| *id == b.0)).map_or(0, |i| i as i32 + 1);
    let owner_name = sw.owner_name.clone().unwrap_or_else(|| "the key owner".into());
    let note = match &sw.books_of {
        Some((_, n)) => format!("The key is {owner_name}'s. Balances show {n}'s side, and when splitting, Paid by starts on {n}."),
        None if sw.people.is_empty() => "Load groups to list the people in them. Someone using your key with their own Ledgerly picks themselves here.".to_string(),
        None => "Someone using your key with their own Ledgerly picks themselves here, so balances show their side and Paid by starts on them.".to_string(),
    };
    let ui = app.global::<SettingsUi>();
    // A new model resets the ComboBox's choice, so only when the names changed.
    let same = ui.get_people().iter().eq(names.iter().cloned());
    if !same {
        ui.set_people(ModelRc::new(VecModel::from(names)));
    }
    ui.set_person_index(index);
    ui.set_person_note(note.into());
}

pub fn person_picked(app: &AppWindow, st: &mut AppState, index: usize) {
    let mut people = st.splitwise.people.clone();
    if let Some(b) = &st.splitwise.books_of
        && !people.iter().any(|(id, _)| *id == b.0)
    {
        people.push(b.clone());
    }
    st.splitwise.books_of = if index == 0 { None } else { people.get(index - 1).cloned() };
    set_dirty(app, st, true);
    push_groups(app, st);
}

fn push_groups(app: &AppWindow, st: &mut AppState) {
    st.splitwise.accounts = st.db.accounts().unwrap_or_default().into_iter().filter(|a| !a.archived).map(|a| a.name).collect();
    push_people(app, st);
    let user = chosen(st);
    let mut choices: Vec<SharedString> = vec!["New account (their name)".into()];
    choices.extend(st.splitwise.accounts.iter().map(|a| SharedString::from(a.as_str())));
    let rows: Vec<crate::GroupRow> = st
        .splitwise
        .groups
        .iter()
        .map(|g| crate::GroupRow {
            id: g.id as i32,
            name: g.name.as_str().into(),
            members: if !g.members.is_empty() {
                format!("with {}", g.others(user).join(", ")).into()
            } else if !g.account.is_empty() {
                format!("into {}", g.account).into()
            } else {
                "".into()
            },
            import: g.import,
            account_index: st.splitwise.accounts.iter().position(|a| *a == g.account).map_or(0, |i| i as i32 + 1),
        })
        .collect();
    let ui = app.global::<SettingsUi>();
    ui.set_accounts(ModelRc::new(VecModel::from(choices)));
    ui.set_groups(ModelRc::new(VecModel::from(rows)));
}

fn settings_message(app: &AppWindow, text: impl Into<String>, warning: bool) {
    let ui = app.global::<SettingsUi>();
    ui.set_message(text.into().into());
    ui.set_message_warning(warning);
}

pub fn save_key(app: &AppWindow, st: &mut AppState, key: &str) {
    if key.trim().is_empty() {
        return settings_message(app, "Paste the key first.", true);
    }
    if !st.splitwise.keyring {
        return settings_message(app, "The keyring is not used here.", true);
    }
    match secrets::store("Splitwise API key", &secrets::SPLITWISE, key) {
        Ok(()) => {
            st.splitwise.api = None;
            st.splitwise.key_owner = None;
            st.splitwise.people.clear();
            st.splitwise.members.clear();
            st.splitwise.owner_name = None;
            let ui = app.global::<SettingsUi>();
            ui.set_key("".into());
            ui.set_key_status(key_status(st).into());
            settings_message(app, "Key saved in the keyring. Load groups to check it.", false);
        }
        Err(e) => settings_message(app, logged(format!("Could not save the key: {e:#}")), true),
    }
}

pub fn connect(app: &AppWindow, st: &mut AppState) {
    let result = api(st).and_then(|a| a.groups()).and_then(|g| Ok((g, key_owner(st)?)));
    let (groups, owner) = match result {
        Ok(g) => g,
        Err(e) => return settings_message(app, logged(format!("Could not reach Splitwise: {e:#}")), true),
    };
    st.splitwise.members = groups.iter().map(|g| (g.id, g.members.clone())).collect();
    let mut people: Vec<(i64, String)> = Vec::new();
    for (id, name) in groups.iter().flat_map(|g| g.members.iter()) {
        if *id == owner {
            st.splitwise.owner_name = Some(name.clone());
        } else if !people.iter().any(|(p, _)| p == id) {
            people.push((*id, name.clone()));
        }
    }
    st.splitwise.people = people;
    let user = st.splitwise.books_of.as_ref().map_or(owner, |(id, _)| *id);
    let accounts: Vec<String> = st.db.accounts().unwrap_or_default().into_iter().map(|a| a.name).collect();
    let old: HashMap<i64, (bool, String)> = st.splitwise.groups.drain(..).map(|g| (g.id, (g.import, g.account))).collect();
    st.splitwise.groups = groups
        .into_iter()
        .map(|g| {
            let (import, account) = old.get(&g.id).cloned().unwrap_or_else(|| {
                // A group with someone who already has an account (Casey) goes there.
                (false, g.others(user).into_iter().map(|(_, n)| n).find(|m| accounts.contains(m)).unwrap_or_default())
            });
            GroupChoice { id: g.id, name: g.name, members: g.members, import, account }
        })
        .collect();
    let n = st.splitwise.groups.len();
    // Groups Ledgerly has not stored yet are a change to save.
    let known: Vec<i64> = st.db.splitwise_groups().unwrap_or_default().iter().map(|g| g.group_id).collect();
    if st.splitwise.groups.iter().any(|g| !known.contains(&g.id)) {
        set_dirty(app, st, true);
    }
    settings_message(app, format!("Splitwise has {n} groups for you. Switch on the ones to import, pick their accounts and Save."), false);
    push_groups(app, st);
}

pub fn group_toggled(app: &AppWindow, st: &mut AppState, i: usize) {
    if let Some(g) = st.splitwise.groups.get_mut(i) {
        g.import = !g.import;
    }
    set_dirty(app, st, true);
    push_groups(app, st);
}

pub fn group_account(app: &AppWindow, st: &mut AppState, i: usize, choice: usize) {
    let account = if choice == 0 { String::new() } else { st.splitwise.accounts.get(choice - 1).cloned().unwrap_or_default() };
    if let Some(g) = st.splitwise.groups.get_mut(i) {
        g.account = account;
    }
    set_dirty(app, st, true);
    push_groups(app, st);
}

pub fn save(app: &AppWindow, st: &mut AppState) {
    let since_text = app.global::<SettingsUi>().get_since().trim().to_string();
    if !since_text.is_empty() && NaiveDate::parse_from_str(&since_text, "%Y-%m-%d").is_err() {
        return settings_message(app, format!("\"{since_text}\" is not a date like 2025-01-31; leave it empty for all of history."), true);
    }
    let result = (|| -> Result<usize> {
        st.db.set_setting(SINCE, &since_text)?;
        let ui = app.global::<SettingsUi>();
        let d = splitwise::PaymentLabels::default();
        let pick = |typed: slint::SharedString, default: String| if typed.trim().is_empty() { default } else { typed.trim().to_string() };
        st.db.set_payment_labels(&splitwise::PaymentLabels { sent: pick(ui.get_pay_sent(), d.sent), received: pick(ui.get_pay_received(), d.received) })?;
        let user = chosen(st);
        if let Some(u) = user
            && let Some(g) = st.splitwise.groups.iter().find(|g| g.import && !g.members.is_empty() && !g.members.iter().any(|(id, _)| *id == u))
        {
            let who = st.splitwise.books_of.as_ref().map_or_else(|| "The key's owner".to_string(), |(_, n)| n.clone());
            bail!("{who} is not in \"{}\": switch that group off, or pick someone in it.", g.name);
        }
        st.db.set_splitwise_books_of(st.splitwise.books_of.as_ref().map(|(id, n)| (*id, n.as_str())))?;
        let known: Vec<i64> = st.db.splitwise_groups()?.iter().map(|g| g.group_id).collect();
        for g in &mut st.splitwise.groups {
            if !g.import && !known.contains(&g.id) {
                continue;
            }
            if g.import && g.account.is_empty() {
                g.account = g.new_account_name(user);
            }
            st.db.set_splitwise_group(g.id, &g.name, &g.account, g.import)?;
        }
        Ok(st.splitwise.groups.iter().filter(|g| g.import).count())
    })();
    match result {
        Ok(n) => {
            after_import(app, st);
            set_dirty(app, st, false);
            push_groups(app, st);
            settings_message(
                app,
                match n {
                    0 => "Saved. No group is imported, so the Register's Import menu has no Splitwise entry.".to_string(),
                    1 => "Saved. Import > Import from Splitwise on the Register brings in 1 group; right-click a transaction to split it.".to_string(),
                    n => format!("Saved. Import > Import from Splitwise on the Register brings in {n} groups; right-click a transaction to split it."),
                },
                false,
            );
        }
        Err(e) => settings_message(app, logged(format!("Could not save: {e:#}")), true),
    }
}

// ---- Import ----

/// Queues every linked group; the import dialog shows them one by one.
pub fn start_import(app: &AppWindow, st: &mut AppState) -> bool {
    let groups = linked(st);
    if groups.is_empty() {
        crate::notice::show(&app, "Choose the Splitwise groups to import in Settings.".into());
        return false;
    }
    st.splitwise.queue = groups.into();
    true
}

fn plan_for(st: &mut AppState, g: &GroupLink) -> Result<Plan> {
    let me = me(st)?;
    let since = match since(st) {
        s if s.is_empty() => None,
        s => Some(NaiveDate::parse_from_str(&s, "%Y-%m-%d").context("the Splitwise start date")?),
    };
    let api = api(st)?;
    if let Some(group) = api.groups()?.into_iter().find(|x| x.id == g.group_id) {
        check_member(st, &group, me)?;
    }
    let values = api.expenses(g.group_id, since)?;
    let labels = st.db.payment_labels()?;
    let entries: Vec<_> = values.iter().filter_map(|v| splitwise::entry(v, me, &labels)).collect();
    let have = st.db.splitwise_rows(&g.account)?;
    Ok(splitwise::plan(&entries, &have))
}

/// Shows the next queued group in the import dialog; false when none is left.
pub fn next(app: &AppWindow, st: &mut AppState) -> bool {
    st.splitwise.current = None;
    let Some(g) = st.splitwise.queue.pop_front() else { return false };
    let ui = app.global::<ImportUi>();
    ui.set_message("".into());
    ui.set_more(!st.splitwise.queue.is_empty());
    ui.set_file_name(format!("from Splitwise · {}", g.name).into());
    let from = match since(st) {
        s if s.is_empty() => "all expenses".to_string(),
        s => format!("expenses since {}", pretty_date(&s)),
    };
    ui.set_about(format!("Group \"{}\" into {} · {from}", g.name, g.account).into());
    ui.set_balance_check("".into());
    ui.set_balance_ok(true);
    let plan = match plan_for(st, &g) {
        Ok(p) => p,
        Err(e) => {
            ui.set_step(2);
            ui.set_message(logged(format!("{e:#}")).into());
            ui.set_open(true);
            return true;
        }
    };
    let line = |e: &splitwise::Entry, memo: String, amount: i64| ImportLine {
        date: e.date.format("%-d %b %Y").to_string().into(),
        payee: e.payee.as_str().into(),
        memo: memo.into(),
        amount: money(amount).into(),
        positive: amount > 0,
    };
    let items: Vec<(String, i64)> = plan.new.iter().map(|e| (e.date.format("%Y-%m-%d").to_string(), e.amount_cents)).collect();
    let adopt = st.db.adoptions(&g.account, &items).unwrap_or_else(|_| vec![None; items.len()]);
    let mut lines: Vec<(NaiveDate, ImportLine)> = Vec::new();
    lines.extend(plan.new.iter().zip(&adopt).map(|(e, a)| {
        let memo = a.as_ref().map(|a| format!("Matches \"{}\", typed for {}", a.payee, pretty_date(&a.date))).unwrap_or_default();
        (e.date, line(e, memo, e.amount_cents))
    }));
    let adopted = adopt.iter().filter(|a| a.is_some()).count();
    lines.extend(plan.changed.iter().map(|(e, old)| (e.date, line(e, format!("Changed in Splitwise; was {}", money(*old)), e.amount_cents))));
    lines.extend(plan.deleted.iter().map(|e| (e.date, line(e, "Deleted in Splitwise; it comes out of Ledgerly".into(), e.amount_cents))));
    lines.sort_by(|a, b| b.0.cmp(&a.0));
    let mut parts = Vec::new();
    for (n, what) in [(plan.new.len() - adopted, "new"), (adopted, "matching rows typed by hand"), (plan.changed.len(), "changed"), (plan.deleted.len(), "deleted")] {
        if n > 0 {
            parts.push(format!("{n} {what}"));
        }
    }
    ui.set_summary(
        if parts.is_empty() {
            format!("Into {}: nothing new; all {} are in Ledgerly.", g.account, plan.unchanged)
        } else {
            format!("Into {}: {} · {} already in Ledgerly.", g.account, parts.join(" · "), plan.unchanged)
        }
        .into(),
    );
    if !plan.is_empty() {
        let now = st.db.accounts().unwrap_or_default().into_iter().find(|a| a.name == g.account).map_or(0, |a| a.balance_cents);
        let after = now
            + plan.new.iter().zip(&adopt).filter(|(_, a)| a.is_none()).map(|(e, _)| e.amount_cents).sum::<i64>()
            + plan.changed.iter().map(|(e, old)| e.amount_cents - old).sum::<i64>()
            - plan.deleted.iter().map(|e| e.amount_cents).sum::<i64>();
        ui.set_balance_check(format!("{} goes from {} to {}.", g.account, crate::accounts::balance(now), crate::accounts::balance(after)).into());
    }
    ui.set_lines(ModelRc::new(VecModel::from(lines.into_iter().map(|(_, l)| l).collect::<Vec<_>>())));
    st.splitwise.current = Some((g.account.clone(), plan));
    ui.set_step(1);
    ui.set_open(true);
    true
}

/// Applies the group on screen; None when the dialog shows a bank file instead.
pub fn confirm(st: &mut AppState) -> Option<Result<String>> {
    let (account, plan) = st.splitwise.current.take()?;
    Some(st.db.apply_splitwise(&account, &plan, &HashMap::new()).map(|(a, c, d)| {
        let mut parts = vec![format!("added {a}")];
        if c > 0 {
            parts.push(format!("updated {c}"));
        }
        if d > 0 {
            parts.push(format!("removed {d}"));
        }
        format!("Splitwise into {account}: {}.", parts.join(", "))
    }))
}

// ---- Split ----

/// What the expense costs: the transactions' total, without its sign. None when there are none.
fn split_cost(txs: &[Tx]) -> Option<i64> {
    (!txs.is_empty()).then(|| txs.iter().map(|t| t.amount_cents).sum::<i64>().abs())
}

pub fn split_start(app: &AppWindow, st: &mut AppState, index: usize) {
    let Some(tx) = st.register.tx_at(index).cloned() else { return };
    split_start_many(app, st, vec![tx]);
}

/// Opens the Split dialog for one Splitwise expense covering `txs`.
pub fn split_start_many(app: &AppWindow, st: &mut AppState, txs: Vec<Tx>) {
    let Some(first) = txs.first().cloned() else { return };
    let one = txs.len() == 1;
    let refuse = |text: String| crate::notice::show(app, text.into());
    if let Some(t) = txs.iter().find(|t| st.register.is_split(&t.id)) {
        return refuse(if one {
            "This transaction is split: share one of its parts with Splitwise instead.".into()
        } else {
            format!("\"{}\" is split: share one of its parts with Splitwise instead.", t.payee)
        });
    }
    let groups = linked(st);
    if groups.is_empty() {
        return refuse("Choose the Splitwise groups to import in Settings first.".into());
    }
    if let Some(t) = txs.iter().find(|t| groups.iter().any(|g| g.account == t.account)) {
        return refuse(format!("{} is in {}, which Splitwise fills; split the bank or card transaction instead.", if one { "That row".to_string() } else { format!("\"{}\"", t.payee) }, t.account));
    }
    if !one && (txs.iter().any(|t| t.amount_cents == 0) || txs.iter().any(|t| t.amount_cents.signum() != first.amount_cents.signum())) {
        return refuse("Pick only spending, or only refunds, to split as one expense.".into());
    }
    let ui = app.global::<SplitUi>();
    if one {
        ui.set_title(format!("Split \"{}\"", first.payee).into());
        ui.set_subtitle(format!("{} · {} · {}", pretty_date(&first.date), first.account, money(first.amount_cents)).into());
    } else {
        let total: i64 = txs.iter().map(|t| t.amount_cents).sum();
        ui.set_title(format!("Split {} transactions as one expense", txs.len()).into());
        let dates = {
            let a = txs.iter().map(|t| t.date.as_str()).min().unwrap_or_default();
            let b = txs.iter().map(|t| t.date.as_str()).max().unwrap_or_default();
            if a == b { pretty_date(a) } else { format!("{} – {}", pretty_date(a), pretty_date(b)) }
        };
        ui.set_subtitle(format!("{dates} · {} · {}", crate::controller::and_list(txs.iter().map(|t| t.account.clone())), money(total)).into());
    }
    ui.set_groups(ModelRc::new(VecModel::from(groups.iter().map(|g| SharedString::from(g.name.as_str())).collect::<Vec<_>>())));
    ui.set_group_index(0);
    ui.set_their_share("50%".into());
    ui.set_description(description_for(&txs).into());
    ui.set_date(Local::now().date_naive().format("%Y-%m-%d").to_string().into());
    ui.set_message("".into());
    st.splitwise.split_txs = txs;
    st.splitwise.split_groups = groups;
    if let Err(e) = push_payers(app, st, None) {
        return refuse(logged(format!("Could not reach Splitwise: {e:#}")));
    }
    share_edited(app, st, "50%");
    ui.set_open(true);
}

/// A group's members, from Splitwise the first time.
fn group_members(st: &mut AppState, group_id: i64) -> Result<Vec<(i64, String)>> {
    if let Some(m) = st.splitwise.members.get(&group_id) {
        return Ok(m.clone());
    }
    for g in api(st)?.groups()? {
        st.splitwise.members.insert(g.id, g.members);
    }
    st.splitwise.members.get(&group_id).cloned().ok_or_else(|| anyhow!("Splitwise has no such group any more"))
}

/// Fills "Paid by" with the picked group's members. It starts on `keep` when they are in the
/// group, else on whoever was picked last time, else on these books' owner.
fn push_payers(app: &AppWindow, st: &mut AppState, keep: Option<i64>) -> Result<()> {
    let ui = app.global::<SplitUi>();
    let link = st.splitwise.split_groups.get(ui.get_group_index().max(0) as usize).cloned().ok_or_else(|| anyhow!("pick a group"))?;
    let me = me(st)?;
    let mut members = group_members(st, link.group_id)?;
    if !members.iter().any(|(id, _)| *id == me) {
        bail!("you are not in \"{}\"", link.name);
    }
    members.sort_by_key(|(id, _)| *id != me);
    let last = st.db.splitwise_last_payer().ok().flatten();
    let pick = [keep, last].into_iter().flatten().find(|p| members.iter().any(|(id, _)| id == p)).unwrap_or(me);
    let names: Vec<SharedString> = members.iter().map(|(id, n)| SharedString::from(if *id == me { format!("{n} (you)") } else { n.clone() })).collect();
    ui.set_payers(ModelRc::new(VecModel::from(names)));
    ui.set_payer_index(members.iter().position(|(id, _)| *id == pick).unwrap_or(0) as i32);
    st.splitwise.split_members = members;
    st.splitwise.split_me = me;
    push_payer_labels(app, st);
    Ok(())
}

/// A Splitwise user: id and first name.
type Person = (i64, String);

/// The payer picked in the Split dialog, and everyone else in the group: who owes them.
fn payer_and_debtors(st: &AppState, index: usize) -> Option<(Person, Vec<Person>)> {
    let members = &st.splitwise.split_members;
    let payer = members.get(index)?.clone();
    Some((payer.clone(), members.iter().filter(|(id, _)| *id != payer.0).cloned().collect()))
}

/// "Casey owes", "you owe", "you and Jordan owe", with the books' owner as "you".
fn owe_phrase(st: &AppState, debtors: &[(i64, String)]) -> (String, &'static str) {
    let me = st.splitwise.split_me;
    let names = crate::controller::and_list(debtors.iter().map(|(id, n)| if *id == me { "you".to_string() } else { n.clone() }));
    let verb = if debtors.len() == 1 && debtors[0].0 != me { "owes" } else { "owe" };
    (names, verb)
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// The share field's label, the "all" button and the note, for the payer picked.
fn push_payer_labels(app: &AppWindow, st: &AppState) {
    let ui = app.global::<SplitUi>();
    let Some(((payer, payer_name), debtors)) = payer_and_debtors(st, ui.get_payer_index().max(0) as usize) else { return };
    let me = st.splitwise.split_me;
    let (names, verb) = owe_phrase(st, &debtors);
    ui.set_owe_label(format!("{} {verb} · an amount or a percentage", names).to_uppercase().into());
    ui.set_all_text(format!("{} {verb} it all", capital(&names)).into());
    if payer == me {
        ui.set_note(format!("You paid it all; {names} {verb} the amount above. The date starts as today, so the expense shows at the top of the list. Its row in Ledgerly says which transactions it came from.").into());
        ui.set_note_warning(false);
    } else {
        let accounts = crate::controller::and_list(st.splitwise.split_txs.iter().map(|t| t.account.clone()));
        ui.set_note(format!("{payer_name} paid, but {accounts} is in your books: Ledgerly counts the spending there and again as what you owe {payer_name}. Right for an account you share; otherwise pick yourself.").into());
        ui.set_note_warning(true);
    }
}

pub fn group_picked(app: &AppWindow, st: &mut AppState) {
    let ui = app.global::<SplitUi>();
    let keep = st.splitwise.split_members.get(ui.get_payer_index().max(0) as usize).map(|(id, _)| *id);
    match push_payers(app, st, keep) {
        Ok(()) => ui.set_message("".into()),
        Err(e) => ui.set_message(logged(format!("{e:#}")).into()),
    }
}

pub fn payer_picked(app: &AppWindow, st: &AppState) {
    push_payer_labels(app, st);
}

/// The expense's description to start from: the payee, or the payees.
fn description_for(txs: &[Tx]) -> String {
    let mut payees: Vec<&str> = Vec::new();
    for t in txs {
        if !t.payee.is_empty() && !payees.contains(&t.payee.as_str()) {
            payees.push(&t.payee);
        }
    }
    match payees.len() {
        0 => String::new(),
        1..=3 => crate::controller::and_list(payees.iter().map(|p| p.to_string())),
        n => format!("{}, {} and {} more", payees[0], payees[1], n - 2),
    }
}

/// The category the expense takes in the Splitwise account: the one with the most money among
/// the transactions.
fn main_category(txs: &[Tx]) -> String {
    let mut by: Vec<(String, i64)> = Vec::new();
    for t in txs {
        match by.iter_mut().find(|(c, _)| *c == t.category) {
            Some(entry) => entry.1 += t.amount_cents.abs(),
            None => by.push((t.category.clone(), t.amount_cents.abs())),
        }
    }
    by.into_iter().max_by_key(|(_, cents)| *cents).map(|(c, _)| c).unwrap_or_default()
}

pub fn split_create(app: &AppWindow, st: &mut AppState) {
    let ui = app.global::<SplitUi>();
    match create(st, ui.get_group_index().max(0) as usize, ui.get_payer_index().max(0) as usize, ui.get_description().trim(), ui.get_their_share().as_str(), ui.get_date().trim()) {
        Ok(message) => {
            ui.set_open(false);
            let many = st.splitwise.split_txs.len() > 1;
            st.splitwise.split_txs.clear();
            if many {
                st.register.clear_marks();
            }
            after_import(app, st);
            crate::notice::show(&app, message.into());
        }
        Err(e) => ui.set_message(logged(format!("{e:#}")).into()),
    }
}

fn create(st: &mut AppState, group_index: usize, payer_index: usize, description: &str, share_text: &str, date_text: &str) -> Result<String> {
    let txs = st.splitwise.split_txs.clone();
    let cost = split_cost(&txs).ok_or_else(|| anyhow!("no transaction to split"))?;
    let link = st.splitwise.split_groups.get(group_index).cloned().ok_or_else(|| anyhow!("pick a group"))?;
    if description.is_empty() {
        bail!("The description is empty.");
    }
    let date = NaiveDate::parse_from_str(date_text, "%Y-%m-%d").map_err(|_| anyhow!("\"{date_text}\" is not a date like 2026-11-18."))?;
    let share = share_cents(share_text, cost)?;
    let me = me(st)?;
    let api = api(st)?;
    let group = api.groups()?.into_iter().find(|g| g.id == link.group_id).ok_or_else(|| anyhow!("Splitwise has no group \"{}\" any more", link.name))?;
    check_member(st, &group, me)?;
    let ((payer, payer_name), _) = payer_and_debtors(st, payer_index).ok_or_else(|| anyhow!("pick who paid"))?;
    if !group.has(payer) {
        bail!("{payer_name} is not in \"{}\" any more.", link.name);
    }
    let debtors = group.others(payer);
    if debtors.is_empty() {
        bail!("\"{}\" has nobody else in it.", link.name);
    }
    let new = NewExpense {
        group_id: link.group_id,
        description: description.to_string(),
        cost_cents: cost,
        their_share_cents: share,
        date,
        payer,
        others: debtors.iter().map(|(id, _)| *id).collect(),
    };
    let created = api.create(&new)?;
    let entry = splitwise::entry(&created, me, &st.db.payment_labels()?).ok_or_else(|| anyhow!("Splitwise's answer did not include you"))?;
    let plan = Plan { new: vec![entry.clone()], ..Plan::default() };
    let categories = HashMap::from([(entry.id.clone(), main_category(&txs))]);
    st.db.apply_splitwise(&link.account, &plan, &categories)?;
    let from: Vec<String> = txs.iter().map(|t| format!("{}, {}", t.account, pretty_date(&t.date))).collect();
    let memo = match from.len() {
        1 => format!("Split from {}", from[0]),
        n if n <= 3 => format!("Split from {}", from.join("; ")),
        n => format!("Split from {}; {} and {} more", from[0], from[1], n - 2),
    };
    st.db.set_splitwise_memo(&link.account, &entry.id, &memo)?;
    st.db.set_splitwise_last_payer(Some(payer))?;
    let (names, verb) = owe_phrase(st, &debtors);
    let whom = if payer == me { "you".to_string() } else { payer_name };
    Ok(format!("Added to Splitwise ({}): {} {verb} {whom} {}. It is in {} too.", link.name, capital(&names), money(share).trim_start_matches('+'), link.account))
}
