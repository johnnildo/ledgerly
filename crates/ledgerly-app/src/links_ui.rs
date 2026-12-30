//! Links between transactions in the window: the dialog that shows a transaction's links, adds
//! and removes them and jumps to one, and linking the picked Register rows together.

use crate::applog::logged;
use crate::attachments::{link_row, tx_search_text};
use crate::controller::{AppState, Shared};
use crate::register::{money, pretty_date};
use crate::{AppWindow, LinksUi, TxLinkRow};
use ledgerly_core::Tx;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::collections::HashSet;

#[derive(Default)]
pub struct LinksState {
    /// The transaction the dialog is about.
    target: Option<String>,
}

/// The dialog: what the transaction is linked to, then the newest matches of the search.
fn push(app: &AppWindow, st: &AppState) {
    const SHOWN: usize = 200;
    let ui = app.global::<LinksUi>();
    let txs = st.register.by_id();
    let Some(tx) = st.links.target.as_ref().and_then(|id| txs.get(id.as_str()).copied()) else {
        ui.set_open(false);
        return;
    };
    ui.set_title(if tx.payee.is_empty() { "(no payee)".into() } else { tx.payee.as_str().into() });
    ui.set_subtitle(format!("{} · {} · {}", pretty_date(&tx.date), tx.account, money(tx.amount_cents)).into());

    let ids: HashSet<&str> = st.register.linked(&tx.id).iter().map(String::as_str).collect();
    let mut linked: Vec<&Tx> = ids.iter().filter_map(|id| txs.get(id).copied()).collect();
    linked.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| a.id.cmp(&b.id)));
    let total = tx.amount_cents + linked.iter().map(|t| t.amount_cents).sum::<i64>();
    ui.set_total(if linked.is_empty() { "".into() } else { format!("Together with this one: {}", money(total)).into() });
    ui.set_linked(ModelRc::new(VecModel::from(linked.iter().map(|t| link_row(t, true)).collect::<Vec<_>>())));

    let filter = ui.get_filter().to_lowercase();
    let words: Vec<&str> = filter.split_whitespace().collect();
    let found: Vec<TxLinkRow> = st
        .register
        .transactions()
        .filter(|t| t.id != tx.id && !ids.contains(t.id.as_str()))
        .filter(|t| {
            words.is_empty() || {
                let hay = tx_search_text(t);
                words.iter().all(|w| hay.contains(w))
            }
        })
        .take(SHOWN)
        .map(|t| link_row(t, false))
        .collect();
    ui.set_found(ModelRc::new(VecModel::from(found)));
}

/// After links changed: the Register's rows, and the dialog if it is open.
fn after_change(app: &AppWindow, st: &mut AppState) {
    match st.register.reload(&st.db) {
        Ok(took) => crate::controller::push_register(app, st, took),
        Err(e) => crate::notice::show(app, logged(format!("Could not reload: {e:#}")).into()),
    }
    if app.global::<LinksUi>().get_open() {
        push(app, st);
    }
}

pub fn wire(app: &AppWindow, state: &Shared) {
    let ui = app.global::<LinksUi>();

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_start(move |row| {
        let Some(app) = weak.upgrade() else { return };
        let mut st = s.borrow_mut();
        let Some(id) = usize::try_from(row).ok().and_then(|i| st.register.tx_at(i)).map(|t| t.id.clone()) else { return };
        st.links.target = Some(id);
        let ui = app.global::<LinksUi>();
        ui.set_filter("".into());
        ui.set_open(true);
        push(&app, &st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_filter_changed(move || {
        let Some(app) = weak.upgrade() else { return };
        push(&app, &s.borrow());
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_link(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(target) = st.links.target.clone() else { return };
        if let Err(e) = st.db.link_transactions(&[target, id.to_string()]) {
            crate::notice::show(&app, logged(format!("Could not link them: {e:#}")).into());
        }
        after_change(&app, st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_unlink(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(target) = st.links.target.clone() else { return };
        if let Err(e) = st.db.unlink_transactions(&target, &id) {
            crate::notice::show(&app, logged(format!("Could not take the link off: {e:#}")).into());
        }
        after_change(&app, st);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_jump(move |id| {
        let Some(app) = weak.upgrade() else { return };
        app.global::<LinksUi>().set_open(false);
        crate::controller::show_transaction(&app, &mut s.borrow_mut(), &id);
    });

    let (weak, s) = (app.as_weak(), state.clone());
    ui.on_link_marked(move || {
        let Some(app) = weak.upgrade() else { return };
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let ids: Vec<String> = st.register.marked_txs().into_iter().map(|t| t.id).collect();
        let message = match st.db.link_transactions(&ids) {
            Ok(0) => "They were linked already.".to_string(),
            Ok(_) => format!("Linked {} transactions together.", ids.len()),
            Err(e) => logged(format!("Could not link them: {e:#}")),
        };
        after_change(&app, st);
        crate::notice::show(&app, message.into());
    });
}
