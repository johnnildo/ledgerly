//! Splitwise in the window: the Settings page (key, groups and their accounts), the Register's
//! Splitwise import (shown in the bank-file import dialog, one group after another) and the
//! right-click split. Network calls run on the UI thread: they are short, and it keeps the
//! headless check able to drive them through a stand-in API.

use crate::AppWindow;
use crate::controller::{AppState, after_import};
use crate::register::{money, pretty_date};
use crate::{ImportLine, ImportUi, SettingsUi, SplitUi};
use anyhow::{Context, Result, anyhow, bail};
use chrono::{Local, NaiveDate};
use ledgerly_core::splitwise::{self, Api, GroupLink, Http, NewExpense, Plan};
use ledgerly_core::{Tx, secrets};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

const SINCE: &str = "splitwise_since";

#[derive(Default)]
pub struct SwState {
    /// Set by the headless check; otherwise made from the keyring's key when first needed.
    pub api: Option<Rc<dyn Api>>,
    /// May read the desktop keyring (false in the headless check, so it never touches yours).
    pub keyring: bool,
    pub me: Option<i64>,
    /// The Settings page's groups, as edited and not saved yet.
    pub groups: Vec<GroupChoice>,
    /// Its account choices after "New account".
    pub accounts: Vec<String>,
    /// Groups still to import, and the one in the dialog with what it would do.
    pub queue: VecDeque<GroupLink>,
    pub current: Option<(String, Plan)>,
    /// The transaction being split and the groups offered.
    pub split_tx: Option<Tx>,
    pub split_groups: Vec<GroupLink>,
    /// The Settings page has changes not saved yet.
    pub dirty: bool,
}

pub struct GroupChoice {
    pub id: i64,
    pub name: String,
    /// Other members' first names; empty until the groups are loaded from Splitwise.
    pub members: Vec<String>,
    pub import: bool,
    /// "" for a new account named after the other person.
    pub account: String,
}

impl GroupChoice {
    fn new_account_name(&self) -> String {
        self.members.first().cloned().unwrap_or_else(|| self.name.clone())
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
        bail!("They can owe from 0.01 up to {} (100%).", plain(cost));
    }
    Ok(share)
}

/// Shows what the share field comes to, as it is typed.
pub fn share_edited(app: &AppWindow, st: &AppState, text: &str) {
    let ui = app.global::<SplitUi>();
    let Some(cost) = st.splitwise.split_tx.as_ref().map(|t| t.amount_cents.abs()) else { return };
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

fn me(st: &mut AppState) -> Result<i64> {
    if let Some(m) = st.splitwise.me {
        return Ok(m);
    }
    let m = api(st)?.current_user()?;
    st.splitwise.me = Some(m);
    Ok(m)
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
        set_dirty(app, st, false);
    }
    app.global::<SettingsUi>().set_dirty(st.splitwise.dirty);
    push_groups(app, st);
}

fn push_groups(app: &AppWindow, st: &mut AppState) {
    st.splitwise.accounts = st.db.accounts().unwrap_or_default().into_iter().filter(|a| !a.archived).map(|a| a.name).collect();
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
                format!("with {}", g.members.join(", ")).into()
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
            st.splitwise.me = None;
            let ui = app.global::<SettingsUi>();
            ui.set_key("".into());
            ui.set_key_status(key_status(st).into());
            settings_message(app, "Key saved in the keyring. Load groups to check it.", false);
        }
        Err(e) => settings_message(app, format!("Could not save the key: {e:#}"), true),
    }
}

pub fn connect(app: &AppWindow, st: &mut AppState) {
    let result = api(st).and_then(|a| a.groups());
    let groups = match result {
        Ok(g) => g,
        Err(e) => return settings_message(app, format!("Could not reach Splitwise: {e:#}"), true),
    };
    let accounts: Vec<String> = st.db.accounts().unwrap_or_default().into_iter().map(|a| a.name).collect();
    let old: HashMap<i64, (bool, String)> = st.splitwise.groups.drain(..).map(|g| (g.id, (g.import, g.account))).collect();
    st.splitwise.groups = groups
        .into_iter()
        .map(|g| {
            let members: Vec<String> = g.members.iter().map(|(_, n)| n.clone()).collect();
            let (import, account) = old.get(&g.id).cloned().unwrap_or_else(|| {
                // A group with someone who already has an account (Casey) goes there.
                (false, members.iter().find(|m| accounts.contains(m)).cloned().unwrap_or_default())
            });
            GroupChoice { id: g.id, name: g.name, members, import, account }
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
        let known: Vec<i64> = st.db.splitwise_groups()?.iter().map(|g| g.group_id).collect();
        for g in &mut st.splitwise.groups {
            if !g.import && !known.contains(&g.id) {
                continue;
            }
            if g.import && g.account.is_empty() {
                g.account = g.new_account_name();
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
                    0 => "Saved. No group is imported, so the Register has no Splitwise button.".to_string(),
                    1 => "Saved. The Register's Splitwise button imports 1 group; right-click a transaction to split it.".to_string(),
                    n => format!("Saved. The Register's Splitwise button imports {n} groups; right-click a transaction to split it."),
                },
                false,
            );
        }
        Err(e) => settings_message(app, format!("Could not save: {e:#}"), true),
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
    let values = api(st)?.expenses(g.group_id, since)?;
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
            ui.set_message(format!("{e:#}").into());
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

pub fn split_start(app: &AppWindow, st: &mut AppState, index: usize) {
    let Some(tx) = st.register.tx_at(index).cloned() else { return };
    if st.register.is_split(&tx.id) {
        crate::notice::show(&app, "This transaction is split: share one of its parts with Splitwise instead.".into());
        return;
    }
    let groups = linked(st);
    if groups.is_empty() {
        crate::notice::show(&app, "Choose the Splitwise groups to import in Settings first.".into());
        return;
    }
    if groups.iter().any(|g| g.account == tx.account) {
        crate::notice::show(&app, format!("That row is in {}, which Splitwise fills; split the bank or card transaction instead.", tx.account).into());
        return;
    }
    let ui = app.global::<SplitUi>();
    ui.set_title(format!("Split \"{}\"", tx.payee).into());
    ui.set_subtitle(format!("{} · {} · {}", pretty_date(&tx.date), tx.account, money(tx.amount_cents)).into());
    ui.set_groups(ModelRc::new(VecModel::from(groups.iter().map(|g| SharedString::from(g.name.as_str())).collect::<Vec<_>>())));
    ui.set_group_index(0);
    ui.set_their_share("50%".into());
    ui.set_description(tx.payee.as_str().into());
    ui.set_date(Local::now().date_naive().format("%Y-%m-%d").to_string().into());
    ui.set_message("".into());
    st.splitwise.split_tx = Some(tx);
    st.splitwise.split_groups = groups;
    share_edited(app, st, "50%");
    ui.set_open(true);
}

pub fn split_create(app: &AppWindow, st: &mut AppState) {
    let ui = app.global::<SplitUi>();
    match create(st, ui.get_group_index().max(0) as usize, ui.get_description().trim(), ui.get_their_share().as_str(), ui.get_date().trim()) {
        Ok(message) => {
            ui.set_open(false);
            st.splitwise.split_tx = None;
            after_import(app, st);
            crate::notice::show(&app, message.into());
        }
        Err(e) => ui.set_message(format!("{e:#}").into()),
    }
}

fn create(st: &mut AppState, group_index: usize, description: &str, share_text: &str, date_text: &str) -> Result<String> {
    let tx = st.splitwise.split_tx.clone().ok_or_else(|| anyhow!("no transaction to split"))?;
    let link = st.splitwise.split_groups.get(group_index).cloned().ok_or_else(|| anyhow!("pick a group"))?;
    if description.is_empty() {
        bail!("The description is empty.");
    }
    let date = NaiveDate::parse_from_str(date_text, "%Y-%m-%d").map_err(|_| anyhow!("\"{date_text}\" is not a date like 2026-11-18."))?;
    let cost = tx.amount_cents.abs();
    let share = share_cents(share_text, cost)?;
    let me = me(st)?;
    let api = api(st)?;
    let group = api.groups()?.into_iter().find(|g| g.id == link.group_id).ok_or_else(|| anyhow!("Splitwise has no group \"{}\" any more", link.name))?;
    if group.members.is_empty() {
        bail!("\"{}\" has nobody else in it.", link.name);
    }
    let new = NewExpense {
        group_id: link.group_id,
        description: description.to_string(),
        cost_cents: cost,
        their_share_cents: share,
        date,
        me,
        others: group.members.iter().map(|(id, _)| *id).collect(),
    };
    let created = api.create(&new)?;
    let entry = splitwise::entry(&created, me, &st.db.payment_labels()?).ok_or_else(|| anyhow!("Splitwise's answer did not include you"))?;
    let plan = Plan { new: vec![entry.clone()], ..Plan::default() };
    let categories = HashMap::from([(entry.id.clone(), tx.category.clone())]);
    st.db.apply_splitwise(&link.account, &plan, &categories)?;
    st.db.set_splitwise_memo(&link.account, &entry.id, &format!("Split from {}, {}", tx.account, pretty_date(&tx.date)))?;
    Ok(format!("Added to Splitwise ({}): {} owes {}. It is in {} too.", link.name, group.members[0].1, money(share).trim_start_matches('+'), link.account))
}
