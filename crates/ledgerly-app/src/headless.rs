//! `ledgerly-app --screenshots <dir>`: renders the app with Slint's software renderer, without
//! a display, drives every page and writes PNGs plus timings. It works on the made-up household
//! of `demo.rs` in a temporary folder, so it needs no data of yours and never touches it.
//! Used to check the UI over SSH; how scrolling feels still has to be judged on a real screen.

use crate::{AppWindow, BillsUi, BudgetUi, CashflowUi, ImportUi, LabelsUi, ReportsUi, SettingsUi, SplitUi};
use crate::controller::{Shared, build};
use anyhow::{Context, Result, ensure};
use ledgerly_core::{TRANSFER, Tx};
use slint::Rgb8Pixel;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, PhysicalSize};
use std::{path::Path, rc::Rc, time::{Duration, Instant}};

const W: u32 = 1280;
const H: u32 = 800;

pub(crate) struct Headless {
    pub(crate) window: Rc<MinimalSoftwareWindow>,
    pub(crate) start: Instant,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}

pub(crate) fn render(window: &MinimalSoftwareWindow, path: Option<&Path>) -> Result<Duration> {
    slint::platform::update_timers_and_animations();
    window.request_redraw();
    let (w, h) = (window.size().width, window.size().height);
    let mut buffer = vec![Rgb8Pixel { r: 0, g: 0, b: 0 }; (w * h) as usize];
    let start = Instant::now();
    window.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, w as usize);
    });
    let took = start.elapsed();
    if let Some(path) = path {
        let bytes: Vec<u8> = buffer.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        image::save_buffer(path, &bytes, w, h, image::ColorType::Rgb8).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(took)
}

fn click(window: &MinimalSoftwareWindow, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    slint::platform::update_timers_and_animations();
}

fn press(window: &MinimalSoftwareWindow, key: Key) {
    window.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    window.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
    slint::platform::update_timers_and_animations();
}

fn type_text(window: &MinimalSoftwareWindow, text: &str) {
    for ch in text.chars() {
        let s: slint::SharedString = ch.to_string().into();
        window.dispatch_event(WindowEvent::KeyPressed { text: s.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text: s });
    }
    slint::platform::update_timers_and_animations();
}

/// Categories (not headers) the picker shows now.
fn picker_categories(app: &AppWindow) -> Vec<String> {
    app.get_picker_rows().iter().filter(|r| !r.is_group).map(|r| r.full.to_string()).collect()
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

fn category(state: &Shared, name: &str) -> Option<(i64, i64, bool)> {
    state.borrow().db.categories().ok()?.into_iter().find(|c| c.name == name).map(|c| (c.id, c.tx_count, c.archived))
}

fn dropdown_has(state: &Shared, name: &str) -> bool {
    state.borrow().picker.contains(name)
}

fn open_names(state: &crate::controller::Shared) -> Result<Vec<String>> {
    Ok(state.borrow().db.accounts()?.into_iter().filter(|a| !a.archived).map(|a| a.name).collect())
}

pub fn run(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let work = std::env::temp_dir().join(format!("ledgerly-headless-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    let copy = crate::demo::create(&work)?;

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    window.set_size(PhysicalSize::new(W, H));
    slint::platform::set_platform(Box::new(Headless { window: window.clone(), start: Instant::now() }))
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;

    let att_dir = work.join("attachments");
    let _ = std::fs::remove_dir_all(&att_dir);
    let (app, state) = build(&copy, &att_dir)?;
    // Rendered PDF pages go to the work folder too: a fresh run, like CI's, starts with none.
    state.borrow_mut().previews_dir = work.join("previews");
    app.set_theme_override(2);
    ensure!(app.get_page() == 4 && app.global::<BudgetUi>().get_rows().row_count() > 0, "the app must open on a filled Budget page");
    // The checks below start on the Register.
    app.set_page(0);
    app.show()?;
    let shot = |name: &str| render(&window, Some(&dir.join(name)));

    println!("01 initial (dark): render {} | {} | {}", ms(shot("01-initial.png")?), app.get_subtitle(), app.get_perf());

    // Scroll through the whole list in big jumps: worst case for a virtualised list.
    let mut worst = Duration::ZERO;
    let rows = state.borrow().register.model_len();
    for step in 1..=40 {
        app.set_list_viewport_y(-(50.0 * (rows as f32) * step as f32 / 40.0));
        worst = worst.max(render(&window, None)?);
    }
    app.set_list_viewport_y(-(50.0 * rows as f32 / 2.0));
    println!("02 scroll: 40 jumps across {rows} rows, worst frame {}; mid-list {}", ms(worst), ms(shot("02-scrolled-middle.png")?));
    app.set_list_viewport_y(0.0);

    app.invoke_filter_changed("city hydro".into());
    println!("03 filter 'city hydro': render {} | {} shown, in {} out {} net {} | {}", ms(shot("03-filter.png")?), app.get_shown(), app.get_stat_in(), app.get_stat_out(), app.get_stat_net(), app.get_perf());
    app.set_import_open(true);
    println!("03b import menu: render {}", ms(shot("03b-import-menu.png")?));
    app.set_import_open(false);
    // The rows shown as a CSV file. Copying is not tried here: it would replace your clipboard.
    app.set_export_open(true);
    println!("03e export menu: render {}", ms(shot("03e-export-menu.png")?));
    app.set_export_open(false);
    let file = work.join(state.borrow().register.csv_name(chrono::Local::now().date_naive()));
    app.invoke_export_picked(file.to_string_lossy().as_ref().into());
    let written = std::fs::read_to_string(&file).context("no file was exported")?;
    let shown: Vec<Tx> = (0..state.borrow().register.model_len()).filter_map(|i| state.borrow().register.tx_at(i).cloned()).collect();
    let net: i64 = written.lines().skip(1).map(|l| ledgerly_core::money::parse_cents(l.rsplit(',').next().unwrap_or("")).unwrap_or(i64::MIN / 1_000_000)).sum();
    ensure!(!shown.is_empty() && written.lines().count() == shown.len() + 1 && net == shown.iter().map(|t| t.amount_cents).sum::<i64>(), "the file is not the rows shown: {}", app.get_notice());
    println!("   {}", app.get_notice());
    crate::notice::show(&app, "Added to Splitwise (Home): Casey owes $12.50.".into());
    println!("03c toast: render {}", ms(shot("03c-toast.png")?));
    crate::notice::show(&app, "1 file was not imported: drop bank files (OFX, QFX) or Splitwise exports (CSV) here, or open a transaction's attachments to attach files. This line is long on purpose to check that the toast wraps instead of running off the window.".into());
    println!("03d long toast: render {}", ms(shot("03d-toast-long.png")?));
    app.set_notice("".into());
    app.invoke_sort_by(5);
    println!("04 sort by amount: render {} | {}", ms(shot("04-sort-amount.png")?), app.get_perf());

    // The window reports where row 1 and its category cell are.
    let (row_x, first_row_y, category_x) = (app.get_probe_row_x(), app.get_probe_row_y(), app.get_probe_category_x());
    click(&window, row_x, first_row_y);
    ensure!(app.get_selected() == 0, "clicking row 1 selected {}", app.get_selected());
    // The category picker: a click on the pill opens it with the search box focused.
    let category_before = state.borrow().register.category_at(0).unwrap_or_default();
    // A linked transfer opens on "Transfer…", which leads to its account.
    let before = {
        let st = state.borrow();
        let tx = st.register.tx_at(0).context("no first row")?;
        if st.register.link_of(&tx.id).is_some() { TRANSFER.to_string() } else { tx.category.clone() }
    };
    click(&window, category_x, first_row_y);
    ensure!(app.get_picker_open(), "clicking the category did not open the picker");
    let highlighted = app.get_picker_rows().row_data(app.get_picker_highlight() as usize).context("nothing highlighted")?;
    ensure!(highlighted.full == before && highlighted.current, "picker opened on {:?}, not on {before:?}", highlighted.full);
    println!("05 picker open on {before:?}: render {} | {} categories", ms(shot("05-picker-open.png")?), picker_categories(&app).len());

    type_text(&window, "insur");
    let matches = picker_categories(&app);
    ensure!(!matches.is_empty() && matches.iter().all(|n| n.to_lowercase().contains("insur")), "typing 'insur' left {matches:?}");
    let first = app.get_picker_highlight();
    press(&window, Key::DownArrow);
    ensure!(app.get_picker_highlight() != first || matches.len() == 1, "Down did not move the highlight");
    println!("   typed 'insur': {matches:?} | render {}", ms(shot("05b-picker-filtered.png")?));
    press(&window, Key::Escape);
    ensure!(!app.get_picker_open(), "Escape did not close the picker");
    ensure!(state.borrow().register.category_at(0).unwrap_or_default() == category_before, "closing the picker changed the category");

    click(&window, category_x, first_row_y);
    type_text(&window, "bills life");
    press(&window, Key::Return);
    let after = state.borrow().register.category_at(0).unwrap_or_default();
    ensure!(!app.get_picker_open() && after == "Bills:Life Insurance", "typing 'bills life' + Enter filed it under {after:?}");
    println!("06 category edit by typing 'bills life' + Enter: {before:?} -> {after:?}");

    // The keyboard on the Register: the picker gave focus back, so the arrows move the selection,
    // Shift extends it, Enter opens the category list on the row and the list wraps around.
    ensure!(app.get_selected() == 0, "row 1 should still be selected");
    // Where a click on a category opened the list, left as it was.
    let click_x = app.get_picker_x();
    press(&window, Key::DownArrow);
    press(&window, Key::DownArrow);
    press(&window, Key::UpArrow);
    ensure!(app.get_selected() == 1, "Down, Down, Up should select row 2, not {}", app.get_selected());
    press(&window, Key::UpArrow);
    press(&window, Key::UpArrow);
    ensure!(app.get_selected() == 0, "Up stops at the first row: {}", app.get_selected());
    window.dispatch_event(WindowEvent::KeyPressed { text: Key::Shift.into() });
    press(&window, Key::DownArrow);
    press(&window, Key::DownArrow);
    window.dispatch_event(WindowEvent::KeyReleased { text: Key::Shift.into() });
    ensure!(app.get_mark_count() == 3, "Shift+Down twice should pick 3 rows: {}", app.get_mark_count());
    press(&window, Key::DownArrow);
    ensure!(app.get_mark_count() == 0 && app.get_selected() == 3, "Down after a range selects row 4 alone: {} picked, row {}", app.get_mark_count(), app.get_selected() + 1);
    press(&window, Key::Return);
    ensure!(app.get_picker_open(), "Enter did not open the category list");
    let row_top = first_row_y - 25.0 + 3.0 * 50.0;
    ensure!((app.get_picker_cell_top() - (row_top + 6.0)).abs() < 1.0 && (app.get_picker_x() - click_x).abs() < 1.0, "the list should open at row 4's category: top {} x {} (row top {row_top}, a click opens it at x {click_x})", app.get_picker_cell_top(), app.get_picker_x());
    println!("06p Enter on row 4 opens the category list | render {}", ms(shot("06p-enter-picker.png")?));
    type_text(&window, "insur");
    let first = app.get_picker_highlight();
    press(&window, Key::UpArrow);
    let last = app.get_picker_rows().iter().enumerate().filter(|(_, r)| !r.is_group).map(|(i, _)| i as i32).last().unwrap_or(-1);
    ensure!(picker_categories(&app).len() < 2 || (app.get_picker_highlight() == last && last != first), "Up on the first match should wrap to the last: {} (first {first}, last {last})", app.get_picker_highlight());
    press(&window, Key::DownArrow);
    ensure!(app.get_picker_highlight() == first, "Down on the last match should wrap to the first");
    press(&window, Key::Escape);
    ensure!(!app.get_picker_open(), "Escape should close the list");
    press(&window, Key::DownArrow);
    ensure!(app.get_selected() == 4, "after the list closes the arrows work again: row {}", app.get_selected() + 1);
    press(&window, Key::Delete);
    ensure!(app.get_del_open() && app.get_del_title().starts_with("Delete"), "Delete should ask about the selected row");
    app.set_del_open(false);
    // Down in the search box goes to the list. The X focuses the box as it clears it.
    app.set_reg_search("a".into());
    shot("06p2-search-before-down.png")?;
    let (clear_x, clear_y) = (app.get_probe_search_clear_x(), app.get_probe_search_clear_y());
    click(&window, clear_x, clear_y);
    app.set_selected(2);
    press(&window, Key::DownArrow);
    press(&window, Key::DownArrow);
    ensure!(app.get_reg_search().is_empty() && app.get_selected() == 3, "Down from the search box should move into the list, then on: row {}", app.get_selected() + 1);
    println!("   arrows, Shift, Enter, wrap, Delete and Down from search: ok");

    // The X at the end of a text box clears it, and the filter with it.
    app.set_reg_search("hydro".into());
    app.invoke_filter_changed("hydro".into());
    let filtered = state.borrow().register.model_len();
    shot("06a-search-clear.png")?;
    let (clear_x, clear_y) = (app.get_probe_search_clear_x(), app.get_probe_search_clear_y());
    click(&window, clear_x, clear_y);
    ensure!(app.get_reg_search().is_empty() && state.borrow().register.model_len() > filtered, "the X did not clear the search");
    println!("06a search X: cleared, {} rows again", state.borrow().register.model_len());

    // An amount finds its row, typed without the sign, the dollar or the commas.
    let shown = app.get_rows().row_data(0).context("no first row")?.amount;
    let typed: String = shown.chars().filter(|c| c.is_ascii_digit() || *c == '.').collect();
    app.set_reg_search(typed.as_str().into());
    app.invoke_filter_changed(typed.as_str().into());
    ensure!(app.get_rows().iter().any(|r| r.amount == shown), "searching {typed} did not find {shown}");
    println!("06a2 search {typed}: {} rows | render {}", state.borrow().register.model_len(), ms(shot("06a2-search-amount.png")?));
    app.set_reg_search("".into());
    app.invoke_filter_changed("".into());

    // Importing a bank file: an unknown bank account asks which account it is, then the list of
    // what is new; the same file again has nothing to import; a broken file says so.
    let ofx_dir = work.join("ofx");
    std::fs::create_dir_all(&ofx_dir)?;
    let ofx = ofx_dir.join("statement.qfx");
    std::fs::write(&ofx, "OFXHEADER:100

<OFX><BANKMSGSRSV1><STMTTRNRS><STMTRS><BANKACCTFROM><BANKID>1<ACCTID>HEADLESS-0001<ACCTTYPE>CHECKING</BANKACCTFROM><BANKTRANLIST><STMTTRN><TRNTYPE>DEBIT<DTPOSTED>20261118<TRNAMT>-12.34<FITID>0009001<NAME>Headless Coffee<MEMO>test</STMTTRN><STMTTRN><TRNTYPE>CREDIT<DTPOSTED>20261117<TRNAMT>100.00<FITID>0009002<NAME>Headless Refund</STMTTRN></BANKTRANLIST><LEDGERBAL><BALAMT>87.66<DTASOF>20261118</LEDGERBAL></STMTRS></STMTTRNRS></BANKMSGSRSV1></OFX>")?;
    let broken = ofx_dir.join("broken.ofx");
    std::fs::write(&broken, "not a bank file")?;
    let imp = app.global::<ImportUi>();
    let before_rows = state.borrow().register.transactions().count();
    crate::controller::open_import_files(&app, &mut state.borrow_mut(), vec![ofx.clone(), broken.clone()]);
    ensure!(imp.get_open() && imp.get_step() == 0, "an unknown bank account should ask for the account (step {})", imp.get_step());
    // Double-clicking a file again while it is on screen or waiting does not queue it twice.
    crate::controller::open_import_files(&app, &mut state.borrow_mut(), vec![ofx.clone(), ofx_dir.join("../ofx/broken.ofx")]);
    ensure!(state.borrow().imports.total == 2 && state.borrow().imports.queue.len() == 1, "a file opened again was queued again ({} files)", state.borrow().imports.total);
    ensure!(imp.get_account_index() == 0 && imp.get_accounts().row_data(0).as_deref() == Some("New account"), "New account should come first");
    ensure!(imp.get_new_name() == "Chequing …0001", "suggested {:?}", imp.get_new_name());
    imp.set_new_name("sam".into());
    imp.invoke_account_chosen();
    ensure!(imp.get_step() == 0 && imp.get_message().contains("Sam"), "a taken name should be refused: {}", imp.get_message());
    println!("35 import, unknown account: {} | {} | render {}", imp.get_file_name(), imp.get_about(), ms(shot("35-import-account.png")?));
    let target = imp.get_accounts().iter().position(|a| a == "Sam").context("no Sam account to import into")?;
    imp.set_account_index(target as i32);
    imp.invoke_account_chosen();
    ensure!(imp.get_step() == 1 && imp.get_lines().row_count() == 2, "expected 2 new transactions, step {}", imp.get_step());
    println!("   preview: {} | {} | render {}", imp.get_summary(), imp.get_balance_check(), ms(shot("35b-import-preview.png")?));
    imp.invoke_confirm();
    ensure!(state.borrow().register.transactions().count() == before_rows + 2, "the import did not add 2 rows");
    ensure!(imp.get_open() && imp.get_step() == 2, "the broken file should come next");
    println!("   imported: {} | next: {}", app.get_notice(), imp.get_message());
    imp.invoke_skip();
    ensure!(!imp.get_open(), "the dialog should close after the last file");
    crate::controller::open_import_files(&app, &mut state.borrow_mut(), vec![ofx.clone()]);
    ensure!(imp.get_step() == 1 && imp.get_lines().row_count() == 0, "the same file again should have nothing to import");
    println!("   again: {} | render {}", imp.get_summary(), ms(shot("35c-import-nothing.png")?));
    imp.invoke_skip();
    std::fs::remove_dir_all(&ofx_dir)?;

    // A Splitwise export: no ids, so its lines are matched to the account's rows; the newest
    // row is there already, a later line is new, and the total balance checks the result.
    let csv_dir = work.join("csv");
    std::fs::create_dir_all(&csv_dir)?;
    let shared = "Casey";
    let (last, now) = {
        let st = state.borrow();
        let last = st.register.transactions().filter(|t| t.account == shared && t.amount_cents != 0).max_by(|a, b| a.date.cmp(&b.date)).cloned().context("no Casey rows")?;
        let now = st.db.accounts()?.into_iter().find(|a| a.name == shared).context("no Casey")?.balance_cents;
        (last, now)
    };
    let cents = |c: i64| format!("{}{}.{:02}", if c < 0 { "-" } else { "" }, c.abs() / 100, c.abs() % 100);
    let csv = csv_dir.join("casey-and-me_2026-11-27_export.csv");
    std::fs::write(
        &csv,
        format!(
            "Date,Description,Category,Cost,Currency,Me Myself,Casey\n\n{},\"{}\",General,{},CAD,{},{}\n2099-01-02,Headless pizza,Dining out,24.68,CAD,12.34,-12.34\n\n2099-01-02,Total balance, , ,CAD,{},{}\n",
            last.date, last.payee.replace('"', ""), cents(last.amount_cents.abs() * 2), cents(last.amount_cents), cents(-last.amount_cents),
            cents(now + 1_234), cents(-(now + 1_234)),
        ),
    )?;
    app.global::<ImportUi>().invoke_files_opened(slint::ModelRc::new(slint::VecModel::from(vec![slint::SharedString::from(csv.to_string_lossy().as_ref())])));
    ensure!(imp.get_open() && imp.get_step() == 0, "an unknown group should ask for the account (step {}) {}", imp.get_step(), imp.get_message());
    let target = imp.get_accounts().iter().position(|a| a == shared).context("no Casey account offered")?;
    imp.set_account_index(target as i32);
    imp.invoke_account_chosen();
    ensure!(imp.get_step() == 1 && imp.get_lines().row_count() == 1 && imp.get_balance_ok(), "expected 1 new line and a matching total: {} | {}", imp.get_summary(), imp.get_balance_check());
    println!("35d Splitwise export: {} | {} | render {}", imp.get_summary(), imp.get_balance_check(), ms(shot("35d-splitwise-csv.png")?));
    imp.invoke_confirm();
    let after = state.borrow().db.accounts()?.into_iter().find(|a| a.name == shared).context("no Casey")?.balance_cents;
    ensure!(after == now + 1_234 && !imp.get_open(), "the export did not add the new line: {}", imp.get_message());
    app.global::<ImportUi>().invoke_files_opened(slint::ModelRc::new(slint::VecModel::from(vec![slint::SharedString::from(csv.to_string_lossy().as_ref())])));
    ensure!(imp.get_step() == 1 && imp.get_lines().row_count() == 0, "the group's account is remembered and nothing is new the second time: {}", imp.get_summary());
    println!("   {} | again: {}", app.get_notice(), imp.get_summary());
    imp.invoke_skip();
    std::fs::remove_dir_all(&csv_dir)?;

    // The sidebar's accounts on the Register: one account, then a second ticked, then all.
    let total = state.borrow().register.model_len();
    let side: Vec<String> = app.get_side_accounts().iter().map(|a| a.name.to_string()).collect();
    ensure!(app.get_side_all() && side.len() >= 2, "sidebar accounts: {side:?}");
    let (first, second) = (side[0].clone(), side[1].clone());
    app.invoke_side_account_only(first.as_str().into());
    let only_first = state.borrow().register.model_len();
    ensure!(!app.get_side_all() && (0..only_first).all(|i| state.borrow().register.tx_at(i).is_some_and(|t| t.account == first)), "picking {first} showed other accounts");
    println!("06c sidebar: {first} only: {only_first} rows | render {}", ms(shot("06c-side-accounts.png")?));
    // Right-click on the sidebar's last account (near the bottom: the menu must stay in the window).
    let position = LogicalPosition::new(110.0, 697.0);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Right });
    window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Right });
    println!("   adjust balance menu | render {}", ms(shot("06c-side-balance-menu.png")?));
    window.dispatch_event(WindowEvent::KeyPressed { text: Key::Escape.into() });
    window.dispatch_event(WindowEvent::KeyReleased { text: Key::Escape.into() });
    app.invoke_side_account_toggle(second.as_str().into());
    let both = state.borrow().register.model_len();
    ensure!(both > only_first && app.get_side_accounts().iter().filter(|a| a.picked).count() == 2, "ticking {second} did not add it");
    app.invoke_side_accounts_all();
    ensure!(state.borrow().register.model_len() == total && app.get_side_all(), "All accounts did not show everything");
    println!("   + {second}: {both} rows; all: {total}");

    // Uncategorised: the count in the sidebar and the filter beside the search.
    app.set_reg_search("".into());
    app.invoke_filter_changed("".into());
    let flagged = app.get_uncategorised_count();
    app.set_reg_uncategorised_only(true);
    app.invoke_reg_uncategorised_toggled();
    let shown = state.borrow().register.model_len();
    ensure!(shown == flagged as usize && (0..shown).all(|i| state.borrow().register.tx_at(i).is_some_and(|t| t.category_id.is_none() && t.amount_cents != 0)), "the filter shows {shown} rows, the count says {flagged}");
    println!("06b uncategorised: {flagged} flagged, {shown} shown | render {}", ms(shot("06b-uncategorised.png")?));
    if let Some(row) = (0..shown).find(|&i| state.borrow().register.tx_at(i).is_some_and(|t| t.amount_cents != 0)) {
        app.invoke_category_picked(row as i32, "Bills:Internet".into());
        ensure!(app.get_uncategorised_count() == flagged - 1, "categorising did not lower the count");
        println!("   filed one under Bills:Internet: {} left", app.get_uncategorised_count());
    }
    app.set_reg_uncategorised_only(false);
    app.invoke_reg_uncategorised_toggled();
    // "No category" in the picker clears a row's category, and putting it back restores it.
    let cleared = (0..state.borrow().register.model_len())
        .find(|&i| state.borrow().register.tx_at(i).is_some_and(|t| !t.category.is_empty() && t.category != TRANSFER && dropdown_has(&state, &t.category)))
        .context("no categorised row")?;
    let before = state.borrow().register.tx_at(cleared).cloned().context("row")?;
    app.invoke_category_picked(cleared as i32, "".into());
    let now = state.borrow().register.by_id().get(before.id.as_str()).map(|t| t.category.clone());
    ensure!(now.as_deref() == Some(""), "No category did not clear it: {now:?}");
    let at = state.borrow().register.visible_index_of(&before.id).context("row gone")?;
    app.invoke_category_picked(at as i32, before.category.clone().into());
    println!("   No category, then back to {}: {}", before.category, app.get_uncategorised_count());
    // Hovering a category shows the × that clears it.
    app.set_list_viewport_y(0.0);
    window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(app.get_probe_category_x(), app.get_probe_row_y()) });
    println!("   hover shows the clear × | render {}", ms(shot("06b2-chip-clear.png")?));
    window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(1.0, 1.0) });

    // Edit: change the memo and the amount of a row, then put them back.
    app.invoke_filter_changed("".into());
    let target = (0..state.borrow().register.model_len())
        .find(|&i| state.borrow().register.tx_at(i).is_some_and(|t| t.amount_cents < 0 && state.borrow().register.link_of(&t.id).is_none()))
        .context("no row to edit")?;
    let original = state.borrow().register.tx_at(target).cloned().context("row")?;
    app.invoke_edit_start(target as i32);
    ensure!(app.get_edit_open() && app.get_edit_payee() == original.payee.as_str(), "the edit dialog did not open on the row");
    app.set_edit_memo("edited in the headless check".into());
    app.set_edit_amount("−1.23".into());
    println!("06k edit: {} | render {}", app.get_edit_about(), ms(shot("06k-edit.png")?));
    app.invoke_edit_save();
    let saved = state.borrow().register.by_id().get(original.id.as_str()).map(|t| (t.memo.clone(), t.amount_cents));
    ensure!(!app.get_edit_open() && saved == Some(("edited in the headless check".to_string(), -123)), "the edit was not saved: {saved:?} {}", app.get_edit_message());
    let at = state.borrow().register.visible_index_of(&original.id).context("edited row not listed")?;
    app.invoke_edit_start(at as i32);
    app.set_edit_date("18/11".into());
    app.invoke_edit_save();
    ensure!(app.get_edit_open() && !app.get_edit_message().is_empty(), "a bad date must be refused");
    app.set_edit_date(original.date.as_str().into());
    app.set_edit_memo(original.memo.as_str().into());
    app.set_edit_amount(format!("{}", original.amount_cents as f64 / 100.0).into());
    app.invoke_edit_save();
    let back = state.borrow().register.by_id().get(original.id.as_str()).map(|t| (t.memo.clone(), t.amount_cents));
    ensure!(back == Some((original.memo.clone(), original.amount_cents)), "putting the row back failed: {back:?}");
    println!("   saved and put back: {}", app.get_notice());

    // New transaction typed by hand, then split by category: 10.27, and the rest.
    app.invoke_filter_changed("".into());
    app.set_selected(-1);
    app.invoke_new_start();
    ensure!(app.get_edit_open() && app.get_edit_new(), "the new-transaction dialog did not open");
    let account = app.get_edit_accounts().row_data(app.get_edit_account_index().max(0) as usize).context("no account offered")?.to_string();
    app.set_edit_payee("Pool and pens".into());
    app.set_edit_amount("-31.26".into());
    println!("06m new transaction in {account} | render {}", ms(shot("06m-new.png")?));
    let balance = |state: &Shared| -> Result<i64> {
        Ok(state.borrow().db.accounts()?.into_iter().find(|a| a.name == account).context("account")?.balance_cents)
    };
    let before = balance(&state)?;
    app.invoke_edit_save();
    ensure!(!app.get_edit_open(), "not added: {}", app.get_edit_message());
    let row = usize::try_from(app.get_selected()).context("the new row is not selected")?;
    let new_id = state.borrow().register.tx_at(row).context("row")?.id.clone();
    ensure!(new_id.starts_with("manual:") && balance(&state)? == before - 3_126, "the new row is not in {account}");
    println!("   {}", app.get_notice());
    let origin = app.get_rows().row_data(row).context("row")?.origin;
    ensure!(origin == 1, "a typed row shows the hand icon, got origin {origin}");
    app.set_notice("".into());
    println!("   origin icon on the typed row | render {}", ms(shot("06m2-typed-row.png")?));
    let cats: Vec<String> = state.borrow().register.active_names().into_iter().filter(|n| !ledgerly_core::is_built_in(n)).take(2).collect();
    ensure!(cats.len() == 2, "two categories needed");
    app.invoke_parts_start(row as i32);
    ensure!(app.get_parts_open() && app.get_parts_rows().row_count() == 2, "the split dialog did not open with two lines");
    app.invoke_parts_category_picked(0, cats[0].as_str().into());
    app.invoke_parts_amount_edited(0, "10.27".into());
    let rest = app.get_parts_rows().row_data(1).context("second line")?.amount.to_string();
    ensure!(rest == "20.99", "the last line takes the rest: {rest}");
    app.set_parts_line(1);
    app.invoke_picker_opened();
    ensure!(!picker_categories(&app).iter().any(|c| c.starts_with(TRANSFER) || c.is_empty()), "a line offers categories only");
    app.set_parts_line(-1);
    app.invoke_parts_category_picked(1, cats[1].as_str().into());
    ensure!(app.get_parts_left_ok(), "the lines should add up: {}", app.get_parts_left());
    println!("06n split: {} | render {}", app.get_parts_left(), ms(shot("06n-split.png")?));
    app.invoke_parts_save();
    ensure!(!app.get_parts_open(), "not split: {}", app.get_parts_message());
    let parts: Vec<i64> = state.borrow().db.split_parts(&new_id)?.iter().map(|p| p.amount_cents).collect();
    ensure!(parts == [-1_027, -2_099] && balance(&state)? == before - 3_126, "split parts {parts:?}, balance unchanged");
    println!("   {}", app.get_notice());
    // A part opens the whole split; taking it apart leaves the row uncategorised.
    let part = state.borrow().register.visible_index_of(&format!("split:{new_id}:1")).context("part not listed")?;
    app.invoke_parts_start(part as i32);
    ensure!(app.get_parts_open() && app.get_parts_existing() && app.get_parts_rows().row_count() == 2, "the part did not open its split");
    app.invoke_parts_unsplit();
    ensure!(state.borrow().db.split_parts(&new_id)?.is_empty() && balance(&state)? == before - 3_126, "unsplit failed: {}", app.get_parts_message());
    let at = state.borrow().register.visible_index_of(&new_id).context("typed row gone")?;
    app.invoke_delete_start(at as i32);
    app.invoke_delete_confirmed();
    ensure!(balance(&state)? == before, "the typed row was not deleted: {}", app.get_del_message());

    // Delete: right-click menu item, confirmation, the row is gone.
    app.invoke_filter_changed("".into());
    let before = state.borrow().register.model_len();
    let victim = (0..before).find(|&i| state.borrow().register.tx_at(i).is_some_and(|t| t.amount_cents != 0)).context("no row to delete")?;
    let victim_id = state.borrow().register.tx_at(victim).context("row")?.id.clone();
    app.invoke_delete_start(victim as i32);
    ensure!(app.get_del_open() && app.get_del_title().starts_with("Delete"), "the delete confirmation did not open");
    println!("06g delete confirmation: {} | {} | render {}", app.get_del_title(), app.get_del_detail(), ms(shot("06g-delete.png")?));
    app.invoke_delete_confirmed();
    ensure!(!app.get_del_open() && state.borrow().register.model_len() == before - 1, "delete did not remove the row: {}", app.get_del_message());
    ensure!(state.borrow().register.visible_index_of(&victim_id).is_none(), "the deleted row is still listed");
    println!("   {}", app.get_notice());

    // Transfers: the pairing on opening linked the history; link a row by hand, jump to its other
    // side, and undo it with another category.
    let links = state.borrow().db.transfer_links()?.len();
    ensure!(links > 0, "opening should have paired the existing transfers");
    app.invoke_filter_changed("transfer".into());
    println!("06h transfers: {links} rows linked | render {}", ms(shot("06h-transfers.png")?));
    app.invoke_filter_changed("".into());
    let pick = (0..state.borrow().register.model_len())
        .find(|&i| state.borrow().register.tx_at(i).is_some_and(|t| t.amount_cents < 0 && t.category != TRANSFER && !t.category.is_empty() && dropdown_has(&state, &t.category) && state.borrow().register.link_of(&t.id).is_none()))
        .context("no row to make a transfer")?;
    let tx = state.borrow().register.tx_at(pick).cloned().context("row")?;
    // An account with possible other sides, so the dialog that asks is exercised too.
    let others: Vec<String> = state.borrow().db.accounts()?.into_iter().filter(|a| !a.archived && a.name != tx.account).map(|a| a.name).collect();
    let target = others
        .iter()
        .find(|a| state.borrow().db.transfer_candidates(&tx.id, a).is_ok_and(|c| !c.is_empty()))
        .or(others.first())
        .cloned()
        .context("no other account")?;
    app.set_selected(pick as i32);
    app.invoke_picker_opened();
    // "Transfer…" leads to the accounts.
    app.set_picker_transfer_mode(true);
    app.invoke_picker_transfer_step();
    ensure!(app.get_picker_rows().iter().any(|r| r.full.as_str() == format!("{}{target}", crate::picker::TRANSFER_TO)), "the picker does not offer a transfer with {target}");
    app.set_picker_open(true);
    println!("   Transfer… step | render {}", ms(shot("06j-transfer-step.png")?));
    app.set_picker_open(false);
    app.set_picker_transfer_mode(false);
    app.invoke_category_picked(pick as i32, format!("{}{target}", crate::picker::TRANSFER_TO).into());
    // Candidates there: the dialog asks which one; take the suggestion.
    if app.get_link_open() {
        ensure!(app.get_link_rows().row_count() > 0, "the link dialog is empty");
        println!("   link dialog: {} | {} candidates | render {}", app.get_link_title(), app.get_link_rows().row_count(), ms(shot("06j2-link-dialog.png")?));
        if app.get_link_index() < 0 {
            app.set_link_index(0);
        }
        app.invoke_link_confirm();
    }
    let (other, account) = state.borrow().register.link_of(&tx.id).cloned().context("picking Transfer with an account did not link the row")?;
    ensure!(account == target, "linked with {account}, not {target}");
    println!("   {} | {}", tx.payee, app.get_notice());
    let at = state.borrow().register.visible_index_of(&tx.id).context("the row went missing")?;
    app.invoke_transfer_jump(at as i32);
    let selected = state.borrow().register.tx_at(app.get_selected().max(0) as usize).map(|t| t.id.clone());
    ensure!(selected.as_deref() == Some(other.as_str()), "the jump did not select the other side");
    println!("   jump: {} | render {}", app.get_notice(), ms(shot("06i-transfer-jump.png")?));
    let at = state.borrow().register.visible_index_of(&tx.id).context("the row went missing")?;
    app.invoke_category_picked(at as i32, tx.category.clone().into());
    ensure!(state.borrow().register.link_of(&tx.id).is_none(), "another category should undo the link");
    if other.starts_with("transfer:") {
        ensure!(state.borrow().register.visible_index_of(&other).is_none() && state.borrow().register.by_id().get(other.as_str()).is_none(), "the created side should go");
    }
    println!("   undone: {}", app.get_notice());

    // Splitwise, through a stand-in: set up a group, split a row, import what Splitwise has.
    let fake = Rc::new(FakeSplitwise::default());
    state.borrow_mut().splitwise.api = Some(fake.clone());
    // Unlink any group already linked, so only the stand-in's group is used.
    for g in state.borrow().db.splitwise_groups()? {
        state.borrow().db.set_splitwise_group(g.group_id, &g.name, &g.account, false)?;
    }
    crate::splitwise_ui::push_ready(&app, &state.borrow());
    ensure!(!app.get_splitwise_ready(), "Splitwise must start switched off");
    app.set_page(7);
    app.invoke_page_shown(7);
    let about = app.global::<SettingsUi>();
    ensure!(about.get_version() == env!("CARGO_PKG_VERSION") && about.get_log_path().ends_with("ledgerly.log"), "About should show the version and the log: {} {}", about.get_version(), about.get_log_path());
    app.global::<SettingsUi>().invoke_connect();
    ensure!(app.global::<SettingsUi>().get_groups().row_count() == 1, "Load groups did not list the group");
    ensure!(app.global::<SettingsUi>().get_dirty(), "a new group should make Save live");
    app.global::<SettingsUi>().invoke_group_toggled(0);
    app.global::<SettingsUi>().invoke_save();
    ensure!(app.get_splitwise_ready(), "saving a group did not enable Splitwise: {}", app.global::<SettingsUi>().get_message());
    ensure!(!app.global::<SettingsUi>().get_dirty(), "after saving, the button should say Saved");
    println!("06c Splitwise settings: {} | render {}", app.global::<SettingsUi>().get_message(), ms(shot("06c-settings.png")?));
    app.set_page(0);
    app.invoke_filter_changed("".into());
    let row = (0..state.borrow().register.model_len()).find(|&i| state.borrow().register.tx_at(i).is_some_and(|t| t.amount_cents < -1000)).context("no spending row")?;
    let tx = state.borrow().register.tx_at(row).cloned().context("row")?;
    {
        let position = LogicalPosition::new(row_x, first_row_y);
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Right });
        window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Right });
        ensure!(app.get_ctx_open(), "right-click did not open the menu");
        shot("06d-context-menu.png")?;
        app.set_ctx_open(false);
    }
    app.invoke_split_start(row as i32);
    let split = app.global::<SplitUi>();
    ensure!(split.get_open(), "the split dialog did not open: {}", app.get_notice());
    ensure!(split.get_date() == chrono::Local::now().date_naive().to_string().as_str(), "the split date must start as today");
    split.set_date("18/11".into());
    split.invoke_create();
    ensure!(split.get_open() && split.get_message().contains("not a date"), "a bad date must be refused");
    split.set_date(chrono::Local::now().date_naive().to_string().into());
    split.set_message("".into());
    ensure!(split.get_payers().row_count() == 2 && split.get_payer_index() == 0 && split.get_payers().row_data(0).is_some_and(|n| n.contains("(you)")), "Paid by should offer you first, picked");
    ensure!(split.get_owe_label().starts_with("TESTER OWES") && split.get_all_text() == "Tester owes it all" && !split.get_note_warning(), "the labels when you paid: {} | {}", split.get_owe_label(), split.get_all_text());
    println!("06e split \"{}\" {}: they owe {} | render {}", tx.payee, tx.amount_cents, split.get_their_share(), ms(shot("06e-split.png")?));
    split.set_their_share("40%".into());
    split.invoke_share_edited("40%".into());
    ensure!(split.get_share_ok() && split.get_share_hint().contains("(40%)"), "a percentage should read as one: {}", split.get_share_hint());
    split.set_description("A long description that would once have pushed the share field out of the dialog".into());
    println!("   40%: {} | render {}", split.get_share_hint(), ms(shot("06e2-split-percent.png")?));
    split.set_their_share("50%".into());
    split.invoke_create();
    ensure!(!split.get_open(), "split failed: {}", split.get_message());
    let half = (tx.amount_cents.abs() as f64 / 2.0).round() as i64;
    let tester = || state.borrow().db.accounts().unwrap_or_default().into_iter().find(|a| a.name == "Tester").map(|a| a.balance_cents);
    ensure!(tester() == Some(half), "Tester holds {:?}, expected {half}", tester());
    ensure!(fake.made.borrow()[0]["date"].as_str().is_some_and(|d| d.starts_with(&chrono::Local::now().date_naive().to_string())), "the expense must be dated today");
    println!("   {}", app.get_notice());
    fake.add("Groceries", 4_000);
    app.invoke_splitwise_import();
    let imp = app.global::<ImportUi>();
    ensure!(imp.get_open() && imp.get_step() == 1 && imp.get_lines().row_count() == 1, "Splitwise import should offer 1 new: {} {}", imp.get_summary(), imp.get_message());
    println!("06f Splitwise import: {} {} | render {}", imp.get_summary(), imp.get_balance_check(), ms(shot("06f-splitwise-import.png")?));
    imp.invoke_confirm();
    ensure!(!imp.get_open() && tester() == Some(half + 2_000), "importing did not add the expense: {:?}", tester());
    app.invoke_splitwise_import();
    ensure!(imp.get_lines().row_count() == 0, "a second import found more");
    imp.invoke_skip();
    println!("   {}; again: nothing new", app.get_notice());

    // Tester paid for a row: Alex owes Tester, with a warning that the row is in Alex's books;
    // the next split starts on Tester.
    app.set_page(0);
    let before = tester().unwrap_or(0);
    let half = state.borrow().register.tx_at(row).map(|t| (t.amount_cents.abs() as f64 / 2.0).round() as i64).context("row")?;
    app.invoke_split_start(row as i32);
    split.set_payer_index(1);
    split.invoke_payer_picked();
    ensure!(split.get_owe_label().starts_with("YOU OWE") && split.get_all_text() == "You owe it all" && split.get_note_warning(), "the labels when Tester paid: {} | {} | {}", split.get_owe_label(), split.get_all_text(), split.get_note());
    println!("06e3 paid by Tester: {} | render {}", split.get_note(), ms(shot("06e3-split-paid-by-other.png")?));
    split.set_their_share("50%".into());
    split.invoke_create();
    ensure!(!split.get_open(), "split paid by Tester failed: {}", split.get_message());
    let payer = fake.made.borrow().last().map(|v| v["users"][0]["user_id"].as_i64());
    ensure!(payer == Some(Some(FakeSplitwise::OTHER)), "the expense must be paid by Tester, got {payer:?}");
    ensure!(tester() == Some(before - half), "Alex now owes Tester half: {:?}, was {before}", tester());
    ensure!(app.get_notice().contains("You owe Tester"), "the notice: {}", app.get_notice());
    println!("   {}", app.get_notice());
    app.invoke_split_start(row as i32);
    ensure!(split.get_payer_index() == 1, "Paid by should remember Tester");
    split.set_open(false);

    // A key shared in a household: these books are Tester's, so a split is paid by Tester.
    app.set_page(7);
    app.invoke_page_shown(7);
    let set = app.global::<SettingsUi>();
    set.invoke_connect();
    ensure!(set.get_people().row_count() == 2, "whose books should offer Alex and Tester: {}", set.get_message());
    set.invoke_person_picked(1);
    set.invoke_save();
    ensure!(state.borrow().db.splitwise_books_of()?.is_some_and(|(id, _)| id == FakeSplitwise::OTHER), "not saved: {}", set.get_message());
    println!("06f2 whose books: {} | render {}", set.get_person_note(), ms(shot("06f2-whose-books.png")?));
    app.set_page(0);
    let before = tester().unwrap_or(0);
    // The register has moved on since the first split: take whatever row is there now.
    let half = state.borrow().register.tx_at(row).map(|t| (t.amount_cents.abs() as f64 / 2.0).round() as i64).context("row")?;
    app.invoke_split_start(row as i32);
    split.set_their_share("50%".into());
    split.invoke_create();
    ensure!(!split.get_open(), "split as Tester failed: {}", split.get_message());
    let payer = fake.made.borrow().last().map(|v| v["users"][0]["user_id"].as_i64());
    ensure!(payer == Some(Some(FakeSplitwise::OTHER)), "the split must be paid by Tester, got {payer:?}");
    ensure!(tester() == Some(before + half), "Tester's books gain what Alex owes: {:?}", tester());
    println!("   {}", app.get_notice());
    set.invoke_person_picked(0);
    set.invoke_save();
    ensure!(state.borrow().db.splitwise_books_of()?.is_none(), "back to the key owner");

    // Several rows at once: Ctrl+click, Shift+click and Ctrl+A pick rows; the bar shows their
    // total and sets a category, splits them as one Splitwise expense, or deletes them.
    app.set_page(0);
    app.invoke_filter_changed("".into());
    let reg = |i: usize| state.borrow().register.tx_at(i).cloned();
    let marked = || state.borrow().register.marked_txs();
    app.invoke_row_clicked(0, false, false);
    app.invoke_row_clicked(2, true, false);
    ensure!(app.get_mark_count() == 2 && marked().len() == 2, "Ctrl+click on a second row should pick both: {}", app.get_mark_count());
    app.invoke_row_clicked(5, false, true);
    let range: Vec<Tx> = (2..=5).filter_map(reg).collect();
    ensure!(marked().iter().map(|t| &t.id).eq(range.iter().map(|t| &t.id)), "Shift+click should pick rows 2 to 5 only");
    let total: i64 = range.iter().map(|t| t.amount_cents).sum();
    ensure!(app.get_mark_count() == 4 && app.get_mark_total() == crate::register::money(total).as_str(), "4 picked should total {}: {} {}", crate::register::money(total), app.get_mark_count(), app.get_mark_total());
    println!("36 four rows picked: total {} | render {}", app.get_mark_total(), ms(shot("36-register-selection.png")?));
    app.set_ctx_x(700.0);
    app.set_ctx_y(420.0);
    app.set_ctx_open(true);
    println!("   right-click on them | render {}", ms(shot("36b-selection-menu.png")?));
    app.set_ctx_open(false);
    app.invoke_row_clicked(3, true, false);
    ensure!(app.get_mark_count() == 3, "Ctrl+click on a picked row should unpick it");
    app.invoke_row_clicked(1, false, false);
    ensure!(app.get_mark_count() == 0, "a plain click should clear the picks");
    app.invoke_mark_all();
    ensure!(app.get_mark_count() as usize == state.borrow().register.model_len(), "Ctrl+A should pick every row");
    app.invoke_marks_clear();
    ensure!(app.get_mark_count() == 0, "Esc should clear the picks");

    // Set one category on three plain rows: not transfers, not split, nothing to do with Splitwise.
    let plain = |n: usize, ok: &dyn Fn(&Tx) -> bool| -> Vec<usize> {
        let st = state.borrow();
        (0..st.register.model_len())
            .filter(|&i| st.register.tx_at(i).is_some_and(|t| ok(t) && st.register.link_of(&t.id).is_none() && !st.register.is_split(&t.id) && st.register.split_parent(&t.id).is_none() && t.account != "Tester"))
            .take(n)
            .collect()
    };
    let three = plain(3, &|t| t.category != "Food:Restaurants");
    ensure!(three.len() == 3, "no three plain rows");
    let ids: Vec<String> = three.iter().filter_map(|&i| reg(i)).map(|t| t.id).collect();
    app.invoke_row_clicked(three[0] as i32, false, false);
    for &i in &three[1..] {
        app.invoke_row_clicked(i as i32, true, false);
    }
    app.invoke_marked_category_picked("Food:Restaurants".into());
    let cats: Vec<String> = { let st = state.borrow(); let by = st.register.by_id(); ids.iter().filter_map(|id| by.get(id.as_str()).map(|t| t.category.clone())).collect() };
    ensure!(cats.iter().all(|c| c == "Food:Restaurants"), "the picked rows should all be Food:Restaurants: {cats:?} ({})", app.get_notice());
    ensure!(app.get_mark_count() == 3, "the rows stay picked after a category");
    println!("   category for 3: {}", app.get_notice());
    app.invoke_marked_category_picked("Transfer".into());
    ensure!(app.get_notice().contains("one row at a time"), "a transfer for many rows should be refused: {}", app.get_notice());
    app.invoke_marks_clear();

    // Two spending rows as one Splitwise expense.
    let two = plain(2, &|t| t.amount_cents < -500);
    let pair: Vec<Tx> = two.iter().filter_map(|&i| reg(i)).collect();
    let cost: i64 = -pair.iter().map(|t| t.amount_cents).sum::<i64>();
    app.invoke_row_clicked(two[0] as i32, false, false);
    app.invoke_row_clicked(two[1] as i32, true, false);
    let before = tester().unwrap_or(0);
    app.invoke_marked_split_start();
    ensure!(split.get_open() && split.get_title().contains("2 transactions"), "the split dialog should open for both: {} {}", split.get_title(), app.get_notice());
    ensure!(split.get_share_hint().contains("(50%)"), "the share should start at half: {}", split.get_share_hint());
    println!("37 split two as one: {} | {} | render {}", split.get_subtitle(), split.get_description(), ms(shot("37-split-many.png")?));
    let description = split.get_description().to_string();
    split.set_their_share("50%".into());
    split.invoke_create();
    ensure!(!split.get_open(), "split of two failed: {}", split.get_message());
    let made = fake.made.borrow().last().and_then(|v| v["description"].as_str().map(str::to_string));
    ensure!(made.as_deref() == Some(description.as_str()), "one expense for both: {made:?}");
    ensure!(tester() == Some(before + (cost as f64 / 2.0).round() as i64), "Tester gains half the total: {:?}", tester());
    ensure!(app.get_mark_count() == 0, "the picks clear after the split");
    println!("   {}", app.get_notice());

    // Delete two rows together.
    let files = state.borrow().db.attachment_counts()?;
    let gone = plain(2, &|t| !files.contains_key(&t.id));
    let gone_ids: Vec<String> = gone.iter().filter_map(|&i| reg(i)).map(|t| t.id).collect();
    let count = state.borrow().register.transactions().count();
    app.invoke_row_clicked(gone[0] as i32, false, false);
    app.invoke_row_clicked(gone[1] as i32, true, false);
    app.invoke_marked_delete_start();
    ensure!(app.get_del_open() && app.get_del_title() == "Delete 2 transactions?", "the delete question: {}", app.get_del_title());
    println!("38 delete two: {} | {} | render {}", app.get_del_title(), app.get_del_detail(), ms(shot("38-delete-many.png")?));
    app.invoke_delete_confirmed();
    ensure!(!app.get_del_open() && state.borrow().register.transactions().count() == count - 2, "two rows should be gone: {}", app.get_notice());
    ensure!(gone_ids.iter().all(|id| !state.borrow().register.by_id().contains_key(id.as_str())), "the picked rows should be the ones gone");
    println!("   {}", app.get_notice());

    // Links: two rows picked and linked from the menu, a third from the dialog's search, a jump
    // to a linked one, and a link taken off.
    let links = app.global::<crate::LinksUi>();
    let three = plain(3, &|t| t.amount_cents != 0);
    ensure!(three.len() == 3, "no three plain rows to link");
    let trio: Vec<Tx> = three.iter().filter_map(|&i| reg(i)).collect();
    app.invoke_marks_clear();
    app.invoke_row_clicked(three[0] as i32, false, false);
    app.invoke_row_clicked(three[1] as i32, true, false);
    links.invoke_link_marked();
    let chained = |i: usize| app.get_rows().row_data(three[i]).map_or(-1, |r| r.linked);
    ensure!(chained(0) == 1 && chained(1) == 1 && chained(2) == 0, "the two picked rows are linked: {}", app.get_notice());
    app.invoke_marks_clear();
    links.invoke_start(three[0] as i32);
    ensure!(links.get_open() && links.get_linked().iter().map(|r| r.tx_id.to_string()).eq([trio[1].id.clone()]), "the dialog lists the linked row");
    ensure!(!links.get_found().iter().any(|r| r.tx_id == trio[0].id.as_str() || r.tx_id == trio[1].id.as_str()), "neither the row itself nor a linked one is offered");
    let amount: String = crate::register::money(trio[2].amount_cents).chars().filter(|c| c.is_ascii_digit() || *c == '.').collect();
    links.set_filter(format!("{} {amount}", trio[2].date).as_str().into());
    links.invoke_filter_changed();
    ensure!(links.get_found().iter().any(|r| r.tx_id == trio[2].id.as_str()), "the search by date and amount finds the third row");
    links.invoke_link(trio[2].id.as_str().into());
    let sum = crate::register::money(trio.iter().map(|t| t.amount_cents).sum());
    ensure!(links.get_linked().row_count() == 2 && links.get_total().ends_with(sum.as_str()), "both linked, with their total: {}", links.get_total());
    links.set_filter("".into());
    links.invoke_filter_changed();
    println!("38b links: {} | {} | render {}", links.get_title(), links.get_total(), ms(shot("38b-links.png")?));
    links.invoke_unlink(trio[1].id.as_str().into());
    ensure!(links.get_linked().row_count() == 1 && chained(1) == 0, "the link is off both rows");
    links.invoke_jump(trio[2].id.as_str().into());
    ensure!(!links.get_open() && reg(app.get_selected().max(0) as usize).is_some_and(|t| t.id == trio[2].id), "the jump goes to the linked row");
    println!("   jumped to it | render {}", ms(shot("38c-linked-row.png")?));

    // Labels: put on picked rows from the picker (a new name creates one), shown as pills,
    // searched, filtered on, reported with the labels inside others, left out of the budget,
    // renamed, deleted and taken off again.
    let lab = app.global::<LabelsUi>();
    let four = plain(4, &|_| true);
    ensure!(four.len() == 4, "no four plain rows");
    let four_ids: Vec<String> = four.iter().filter_map(|&i| reg(i)).map(|t| t.id).collect();
    app.invoke_row_clicked(four[0] as i32, false, false);
    for &i in &four[1..3] {
        app.invoke_row_clicked(i as i32, true, false);
    }
    lab.set_pick_x(560.0);
    lab.set_pick_y(300.0);
    lab.invoke_pick_start();
    ensure!(lab.get_pick_open() && lab.get_pick_title() == "3 transactions", "the picker should open on 3: {} {}", lab.get_pick_title(), app.get_notice());
    let demo_labels = lab.get_pick_rows().row_count();
    ensure!(demo_labels == 2, "the demo household has 2 labels: {demo_labels}");
    lab.set_pick_filter("Second visit".into());
    lab.invoke_pick_filter_changed("Second visit".into());
    ensure!(lab.get_pick_create() == "Second visit" && lab.get_pick_rows().row_count() == 0, "a new name is offered: {:?}", lab.get_pick_create());
    println!("39 labels picker, new name | render {}", ms(shot("39-labels-new.png")?));
    lab.invoke_pick_accept();
    lab.set_pick_filter("reunion 2026".into());
    lab.invoke_pick_filter_changed("reunion 2026".into());
    lab.invoke_pick_accept();
    lab.set_pick_filter("".into());
    lab.invoke_pick_filter_changed("".into());
    let states: Vec<(String, i32)> = lab.get_pick_rows().iter().map(|r| (r.name.to_string(), r.state)).collect();
    ensure!(states.iter().filter(|(n, s)| (n == "Second visit" || n == "reunion 2026") && *s == 2).count() == 2, "both new labels on all 3: {states:?}");
    println!("   {} | render {}", app.get_notice(), ms(shot("39b-labels-picker.png")?));
    lab.set_pick_open(false);
    // One more row gets the event's label only, so "Second visit" sits inside it.
    app.invoke_row_clicked(four[3] as i32, false, false);
    lab.invoke_pick_start();
    let payee = reg(four[3]).map(|t| t.payee).unwrap_or_default();
    ensure!(lab.get_pick_title() == payee.as_str(), "one row's picker is titled by its payee: {}", lab.get_pick_title());
    let event = lab.get_pick_rows().iter().find(|r| r.name.eq_ignore_ascii_case("reunion 2026")).context("no Reunion 2026")?;
    ensure!(event.state == 0, "the fourth row has no label yet");
    lab.invoke_pick_toggle(event.id);
    lab.set_pick_open(false);
    let pills = |i: usize| app.get_rows().row_data(i).map(|r| r.labels.iter().map(|l| l.to_string()).collect::<Vec<_>>()).unwrap_or_default();
    ensure!(pills(four[0]).len() == 2 && pills(four[3]).len() == 1, "rows show their labels: {:?} {:?}", pills(four[0]), pills(four[3]));
    app.invoke_marks_clear();
    println!("   labels on the rows: {:?} | render {}", pills(four[0]), ms(shot("39c-register-labels.png")?));
    app.invoke_filter_changed("second visit".into());
    ensure!(state.borrow().register.model_len() == 3, "the search finds labels: {}", state.borrow().register.model_len());
    app.invoke_filter_changed("".into());
    lab.invoke_reg_filter_set("reunion 2026".into());
    let shown: Vec<String> = (0..state.borrow().register.model_len()).filter_map(reg).map(|t| t.id).collect();
    ensure!(shown.len() == 4 && four_ids.iter().all(|id| shown.contains(id)), "the label's 4 rows only: {}", shown.len());
    println!("   filtered on {:?}: {} rows | render {}", lab.get_reg_filter(), shown.len(), ms(shot("39d-register-label-filter.png")?));
    lab.invoke_reg_filter_clear();
    ensure!(lab.get_reg_filter() == "" && state.borrow().register.model_len() == state.borrow().register.transactions().count(), "every row again");

    // The tag button at a row's end: on one of the picked rows it labels them all; on another
    // row, just that one.
    app.set_list_viewport_y(0.0);
    let row_y = |i: usize| app.get_probe_row_y() + i as f32 * crate::controller::REGISTER_ROW_HEIGHT;
    app.invoke_marks_clear();
    app.invoke_row_clicked(0, false, false);
    app.invoke_row_clicked(1, true, false);
    let (id0, id1) = (reg(0).context("row 0")?.id, reg(1).context("row 1")?.id);
    click(&window, app.get_probe_tag_x(), row_y(1));
    ensure!(lab.get_pick_open() && lab.get_pick_title() == "2 transactions", "the tag on a picked row should label both: {:?}", lab.get_pick_title());
    let trip = lab.get_pick_rows().iter().find(|r| r.name == "Coast trip").context("no Coast trip label")?;
    lab.invoke_pick_toggle(trip.id);
    lab.set_pick_open(false);
    let labelled = |id: &str| state.borrow().register.own_labels(id).contains(&(trip.id as i64));
    ensure!(labelled(&id0) && labelled(&id1), "both picked rows get the label");
    let row = app.get_rows().row_data(0).context("row 0")?;
    ensure!(row.labels.row_count() == row.label_ids.row_count() && row.label_ids.iter().any(|i| i == trip.id), "each pill knows its label, for the colour");
    window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(app.get_probe_tag_x(), row_y(1)) });
    println!("39e the tag button labels the picked rows | render {}", ms(shot("39e-register-tag-button.png")?));
    // Again on the same rows takes it off both (the checks below count the demo's labels).
    click(&window, app.get_probe_tag_x(), row_y(0));
    lab.invoke_pick_toggle(trip.id);
    lab.set_pick_open(false);
    ensure!(!labelled(&id0) && !labelled(&id1), "the second click takes the label off both");
    click(&window, app.get_probe_tag_x(), row_y(3));
    let third = reg(3).context("row 3")?;
    ensure!(app.get_mark_count() == 0 && app.get_selected() == 3 && lab.get_pick_title() == third.payee.as_str(), "the tag on another row is for that row only: {:?}", lab.get_pick_title());
    lab.set_pick_open(false);
    app.invoke_marks_clear();

    // Reports → Labels.
    app.set_page(8);
    app.invoke_page_shown(8);
    app.global::<ReportsUi>().set_report(1);
    lab.invoke_shown();
    let lines: Vec<(String, i32, String)> = lab.get_lines().iter().map(|l| (l.name.to_string(), l.depth, l.rows.to_string())).collect();
    ensure!(lines.len() == 4, "4 labels: {lines:?}");
    let at = |name: &str| lines.iter().position(|l| l.0 == name);
    ensure!(at("Second visit") == at("reunion 2026").map(|i| i + 1) && lines[at("Second visit").unwrap_or(0)].1 == 1, "the trip's days sit inside the event: {lines:?}");
    ensure!(at("Anniversary dinner") == at("Coast trip").map(|i| i + 1), "the dinner sits inside the coast trip: {lines:?}");
    let id_of = |name: &str| lab.get_lines().iter().find(|l| l.name == name).map(|l| l.id).context("no such label");
    lab.invoke_select(id_of("Coast trip")?);
    ensure!(lab.get_d_rows() == "5 transactions" && lab.get_d_total() == crate::register::money(-232_270).as_str(), "the coast trip: {} {}", lab.get_d_rows(), lab.get_d_total());
    ensure!(lab.get_d_categories().row_count() == 4, "flights, lodging, restaurants, taxi: {}", lab.get_d_categories().row_count());
    println!("40 labels report: {} | {} {} | render {}", lab.get_subtitle(), lab.get_d_name(), lab.get_d_total(), ms(shot("40-labels-report.png")?));
    lab.invoke_exclude_toggled(true);
    ensure!(state.borrow().budget.data.excluded == ["Coast trip"] && lab.get_budget_excluded() == "Coast trip", "the trip is left out of the budget: {}", lab.get_budget_excluded());
    ensure!(lab.get_lines().iter().any(|l| l.name == "Coast trip" && l.excluded), "the report marks it");
    let flights = state.borrow().db.categories()?.into_iter().find(|c| c.name == "Travel:Flights").map(|c| c.id).context("no flights")?;
    ensure!(state.borrow().budget.data.actuals.keys().all(|(_, c)| *c != flights), "no flights left in the budget's actuals");
    app.set_page(4);
    app.invoke_page_shown(4);
    println!("   left out of the budget | render {}", ms(shot("40b-budget-left-out.png")?));
    lab.invoke_budget_include_all();
    ensure!(state.borrow().budget.data.excluded.is_empty() && lab.get_budget_excluded() == "", "counted again");
    app.set_page(8);
    lab.invoke_shown();
    // Rename: another label's name is refused, a new one taken.
    lab.invoke_select(id_of("Second visit")?);
    lab.invoke_rename_start();
    ensure!(lab.get_dialog_open() && lab.get_edit_name() == "Second visit", "the rename dialog");
    lab.invoke_rename("REUNION 2026".into());
    ensure!(lab.get_dialog_open() && lab.get_dialog_message().contains("already"), "a taken name is refused: {}", lab.get_dialog_message());
    println!("   rename refused: {} | render {}", lab.get_dialog_message(), ms(shot("40c-label-rename.png")?));
    lab.invoke_rename("Last visit".into());
    ensure!(!lab.get_dialog_open() && lab.get_d_name() == "Last visit", "renamed: {}", lab.get_dialog_message());
    lab.invoke_delete_start();
    ensure!(lab.get_delete_pending() && lab.get_dialog_message().contains("3 transactions"), "delete asks: {}", lab.get_dialog_message());
    lab.invoke_delete_confirm();
    ensure!(lab.get_lines().row_count() == 3 && lab.get_selected() == -1, "deleted: {}", app.get_notice());
    println!("   {}", app.get_notice());
    // Taking a label off: the event's label off the fourth row.
    app.set_page(0);
    let fourth = state.borrow().register.visible_index_of(&four_ids[3]).context("fourth row gone")?;
    app.invoke_row_clicked(fourth as i32, false, false);
    lab.invoke_pick_start();
    lab.invoke_pick_toggle(event.id);
    lab.set_pick_open(false);
    ensure!(state.borrow().register.own_labels(&four_ids[3]).is_empty(), "taken off: {}", app.get_notice());
    println!("   {}", app.get_notice());
    // The rows at the top lose their label again, so later clicks there select rows as before.
    lab.invoke_shown();
    lab.invoke_select(event.id);
    lab.invoke_delete_start();
    lab.invoke_delete_confirm();
    ensure!(lab.get_lines().row_count() == 2 && state.borrow().register.own_labels(&four_ids[0]).is_empty(), "the test label is gone: {}", app.get_notice());

    // Attachments: the paperclip opens the panel; files picked are copied in; × takes one off
    // (the file stays, unattached), and "Existing…" puts it back.
    let inbox = work.join("inbox");
    std::fs::create_dir_all(&inbox)?;
    let photo = inbox.join("Receipt photo.png");
    let pixels: Vec<u8> = (0..64 * 48).flat_map(|i| [(i % 64 * 4) as u8, 120, (i / 64 * 5) as u8]).collect();
    image::save_buffer(&photo, &pixels, 64, 48, image::ColorType::Rgb8)?;
    let pdf = inbox.join("Statement May 2023.pdf");
    std::fs::write(&pdf, tiny_pdf("Statement, May 2023"))?;
    // Rendered in-process; Helvetica is not in the file, so the built-in standard fonts are used.
    let rendered = crate::preview::render_first_page(&pdf, 600).context("the PDF did not render")?;
    std::fs::write(dir.join("22b-pdf-page.png"), &rendered)?;
    println!("21 PDF first page rendered in-process: {} bytes of PNG", rendered.len());
    click(&window, app.get_probe_attach_x(), first_row_y);
    ensure!(app.get_att_open(), "the paperclip did not open the attachments panel");
    println!("19 attachments panel (empty): render {}", ms(shot("19-attachments-empty.png")?));
    let picked: Vec<slint::SharedString> = [&photo, &pdf].iter().map(|p| p.to_string_lossy().as_ref().into()).collect();
    app.invoke_att_files_picked(slint::ModelRc::new(slint::VecModel::from(picked)));
    ensure!(app.get_att_rows().row_count() == 2, "expected 2 attachments, got {}", app.get_att_rows().row_count());
    ensure!(app.get_rows().row_data(0).is_some_and(|r| r.attachments == 2), "register row does not show 2 attachments");
    ensure!(app.get_preview().id >= 0, "nothing previewed after adding");
    println!("   added 2: {} | preview {:?} ({}) | render {}", app.get_att_message(), app.get_preview().name, app.get_preview().mode, ms(shot("20-attachments.png")?));
    let second = app.get_att_rows().row_data(1).context("no second attachment")?.id;
    app.invoke_preview_select(second);
    println!("   preview {:?} ({}) | render {}", app.get_preview().name, app.get_preview().mode, ms(shot("20b-attachments-pdf.png")?));
    let first = app.get_att_rows().row_data(0).context("no attachment row")?.id;
    let stored = || std::fs::read_dir(&att_dir).map(|d| d.flatten().flat_map(|d| std::fs::read_dir(d.path()).into_iter().flatten()).count()).unwrap_or(0);
    app.invoke_att_remove(first);
    ensure!(app.get_att_rows().row_count() == 1 && app.get_rows().row_data(0).is_some_and(|r| r.attachments == 1), "× did not take one off");
    ensure!(stored() == 2, "the file taken off should stay on disk");
    println!("   took one off: {}", app.get_att_message());
    app.set_att_picking(true);
    app.invoke_att_pick_filter("".into(), true);
    ensure!(app.get_att_pick_rows().row_count() == 1 && app.get_att_pick_rows().row_data(0).is_some_and(|r| r.id == first && r.unattached), "the picker should offer the unattached file");
    app.invoke_att_pick_filter("".into(), false);
    ensure!(app.get_att_pick_rows().row_count() == 1, "the file already on this transaction is not offered");
    println!("   existing files: render {}", ms(shot("20c-attachments-existing.png")?));
    app.invoke_att_pick(first);
    ensure!(!app.get_att_picking() && app.get_att_rows().row_count() == 2 && app.get_rows().row_data(0).is_some_and(|r| r.attachments == 2), "picking did not attach it: {}", app.get_att_message());
    println!("   attached again: {}", app.get_att_message());
    app.invoke_att_remove(first);
    ensure!(app.get_att_rows().row_count() == 1, "× did not take it off again");
    press(&window, Key::Escape);
    ensure!(!app.get_att_open(), "Escape did not close the panel");
    println!("   register with a paperclip: render {}", ms(shot("21-register-paperclip.png")?));

    // Attachments page: lists everything, unattached files first, previews, attaches files to
    // transactions, and jumps back to a transaction.
    app.set_page(3);
    // The window runs `changed page` from its event loop, which a headless run does not have.
    app.invoke_page_shown(3);
    app.set_notice("".into());
    ensure!(app.get_all_att_rows().row_count() == 2, "Attachments page should list both files");
    let loose = app.get_all_att_rows().row_data(0).context("no row")?;
    ensure!(loose.unattached && loose.id == first, "the unattached file should come first");
    ensure!(app.get_all_att_summary().contains("1 unattached"), "summary: {}", app.get_all_att_summary());
    let listed = app.get_all_att_rows().row_data(1).context("no second row")?;
    ensure!(listed.has_tx, "the statement should be on its transaction");
    app.invoke_preview_select(loose.id);
    ensure!(app.get_all_att_links().row_count() == 0, "an unattached file lists no transaction");
    app.set_all_att_unattached(true);
    app.invoke_all_att_filter("".into(), true);
    ensure!(app.get_all_att_rows().row_count() == 1, "Unattached only should leave one row");
    println!("22 attachments page: {} | preview {:?} | render {}", app.get_all_att_summary(), app.get_preview().name, ms(shot("22-attachments-page.png")?));
    app.set_all_att_unattached(false);
    app.invoke_all_att_filter("".into(), false);
    // Attach it to two transactions from the picker, then take it off one beside the preview.
    app.set_all_att_tx_picking(true);
    app.invoke_all_att_tx_filter("".into());
    let offered = app.get_all_att_tx_rows();
    ensure!(offered.row_count() >= 2 && offered.row_data(0).is_some_and(|r| !r.on), "the picker offers transactions");
    let (t1, t2) = (offered.row_data(0).context("row")?.tx_id, offered.row_data(1).context("row")?.tx_id);
    app.invoke_all_att_tx_toggle(t1.clone());
    app.invoke_all_att_tx_toggle(t2.clone());
    let picked = app.get_all_att_tx_rows();
    ensure!(picked.row_data(0).is_some_and(|r| r.on) && picked.row_data(1).is_some_and(|r| r.on), "the file's transactions are listed first, ticked");
    ensure!(app.get_all_att_links().row_count() == 2, "two transactions beside the preview");
    println!("   attach to transactions: render {}", ms(shot("22c-attach-to-transactions.png")?));
    app.set_all_att_tx_picking(false);
    let words = app.get_all_att_tx_rows().row_data(0).map(|r| r.amount.replace(['−', '$'], "")).unwrap_or_default();
    app.invoke_all_att_tx_filter(words.as_str().into());
    ensure!(app.get_all_att_tx_rows().row_count() >= 1, "searching by amount {words} found nothing");
    ensure!(!app.get_all_att_rows().row_data(0).is_some_and(|r| r.unattached), "the file is attached now");
    println!("   on 2 transactions | render {}", ms(shot("22d-attachments-linked.png")?));
    app.invoke_all_att_unlink(first, t2.clone());
    ensure!(app.get_all_att_links().row_count() == 1, "unlink beside the preview: {}", app.get_all_att_message());
    app.invoke_all_att_unlink(first, t1.clone());
    ensure!(app.get_all_att_rows().row_data(0).is_some_and(|r| r.unattached && r.id == first), "back to unattached: {}", app.get_all_att_message());
    println!("   {}", app.get_all_att_message());
    // A file added on the page has no transaction; deleting it takes it off the disk.
    let trade = inbox.join("Trade confirmation.pdf");
    std::fs::write(&trade, tiny_pdf("Trade confirmation"))?;
    app.invoke_all_att_files_picked(slint::ModelRc::new(slint::VecModel::from(vec![slint::SharedString::from(trade.to_string_lossy().as_ref())])));
    ensure!(app.get_preview().name == "Trade confirmation.pdf" && app.get_all_att_summary().contains("2 unattached"), "added on the page: {}", app.get_all_att_message());
    println!("   added on the page: {}", app.get_all_att_message());
    app.invoke_all_att_delete(app.get_preview().id);
    ensure!(stored() == 2 && app.get_preview().id < 0, "deleting the file: {}", app.get_all_att_message());
    println!("   {}", app.get_all_att_message());

    // A PDF the renderer cannot read (an encrypted bank statement, say) gets the file icon once;
    // it used to be retried on every refresh, each refresh asking again: the page never settled
    // and clicks on it were lost.
    let previews = work.join("previews");
    // The page's first showing started drawing the statement's thumbnail; a window's event loop
    // would say when it is done, a headless run has none: wait for the file and say it here.
    let start = Instant::now();
    while state.borrow().thumbs_running && !std::fs::read_dir(&previews).into_iter().flatten().flatten().any(|e| e.file_name().to_string_lossy().ends_with("-160.png")) {
        ensure!(start.elapsed() < Duration::from_secs(10), "the statement's thumbnail was not drawn");
        std::thread::sleep(Duration::from_millis(20));
    }
    app.invoke_all_att_thumbs_ready();
    let locked = inbox.join("fatura locked.pdf");
    std::fs::write(&locked, format!("%PDF-1.6\nencrypted {}\n", std::process::id()))?;
    app.invoke_att_files_picked(slint::ModelRc::new(slint::VecModel::from(vec![slint::SharedString::from(locked.to_string_lossy().as_ref())])));
    app.invoke_page_shown(3);
    ensure!(state.borrow().thumbs_running, "the unread PDF should be tried once");
    let start = Instant::now();
    while !std::fs::read_dir(&previews).into_iter().flatten().flatten().any(|e| e.file_name().to_string_lossy().ends_with(".failed")) {
        ensure!(start.elapsed() < Duration::from_secs(10), "the failed render was not remembered");
        std::thread::sleep(Duration::from_millis(20));
    }
    app.invoke_preview_select(listed.id);
    app.invoke_all_att_thumbs_ready();
    ensure!(!state.borrow().thumbs_running, "the unreadable PDF was queued again: the page would refresh forever");
    ensure!(app.get_preview().id == listed.id, "the refresh dropped the selection");
    println!("   an unreadable PDF is tried once; the selection stays");

    let tx = app.get_all_att_links().row_data(0).context("the statement lists its transaction")?.tx_id;
    app.invoke_all_att_goto(tx);
    ensure!(app.get_page() == 0 && app.get_selected() >= 0, "go to transaction did not select a register row");
    println!("   go to transaction: register row {} selected", app.get_selected());
    std::fs::remove_dir_all(&inbox)?;

    // Categories page, grouped by parent.
    app.invoke_filter_changed("".into());
    app.set_page(1);
    println!("07 categories page: render {} | {}", ms(shot("07-categories.png")?), app.get_cat_summary());
    ensure!(app.get_cat_rows().iter().any(|r| r.name == "Income" && r.protected) && !app.get_cat_rows().iter().any(|r| r.protected && r.name != "Income"), "Income should be listed, built in");
    let groups: Vec<String> = app.get_cat_rows().iter().filter(|r| r.is_group).map(|r| r.name.to_string()).collect();
    ensure!(app.get_cat_rows().row_data(0).is_some_and(|r| r.is_group), "list must start with a parent header");
    ensure!(app.get_cat_rows().iter().all(|r| r.name != TRANSFER), "Transfer is built in and must not be listed");
    ensure!(dropdown_has(&state, TRANSFER), "Transfer must stay pickable in the register");
    println!("   parents: {groups:?}");
    app.invoke_cat_select(0);
    ensure!(app.get_cat_selected() == -1, "a parent header must not be selectable");
    // Clicking a row opens Edit category with its name.
    app.invoke_cat_select(1);
    app.set_cat_dialog_open(true);
    ensure!(!app.get_cat_edit_name().is_empty(), "Edit category should start with the name");
    println!("   row 2 opens Edit category with {:?} | render {}", app.get_cat_edit_name(), ms(shot("07b-edit-category.png")?));

    // Rename onto an existing name: asks first, merges on confirm.
    let pair = [
        ("Insurance:Life Insurance", "Bills:Life Insurance"),
        ("Insurance:Tenant Insurance", "Housing:Tenant Insurance"),
    ]
    .into_iter()
    .find_map(|(a, b)| Some((a, b, category(&state, a)?, category(&state, b)?)));
    if let Some((from_name, into_name, (from, from_n, _), (into, into_n, _))) = pair {
        app.invoke_cat_rename(from as i32, into_name.to_lowercase().into());
        ensure!(app.get_cat_merge_pending(), "expected a merge question");
        println!("08 rename onto existing: {}", app.get_cat_message());
    ensure!(app.get_cat_rows().iter().any(|r| r.name == "Income" && r.protected) && !app.get_cat_rows().iter().any(|r| r.protected && r.name != "Income"), "Income should be listed, built in");
        ensure!(category(&state, from_name).is_some(), "nothing may change before confirming");
        shot("08-merge-question.png")?;
        app.invoke_cat_merge_confirm();
        let (_, after_n, _) = category(&state, into_name).context("merge target gone")?;
        ensure!(after_n == from_n + into_n, "merge moved {} of {}", after_n - into_n, from_n);
        ensure!(category(&state, from_name).is_none(), "merged category still listed");
        ensure!(!dropdown_has(&state, from_name), "merged category still in the dropdown");
        ensure!(!app.get_cat_dialog_open(), "the dialog should close after merging");
        println!("   merged: {into_name} {into_n} -> {after_n} transactions | {}", app.get_notice());
        let aliases = state.borrow().db.category_aliases(into)?;
        println!("   old names of {into_name}: {aliases:?}");
    } else {
        println!("08 skipped: none of the merge test pairs is present");
    }

    // Plain rename.
    let (groceries, _, _) = category(&state, "Food:Groceries").context("Food:Groceries missing")?;
    app.invoke_cat_rename(groceries as i32, "Food:Groceries & Household".into());
    ensure!(dropdown_has(&state, "Food:Groceries & Household") && !dropdown_has(&state, "Food:Groceries"), "dropdown not renamed");
    println!("09 rename: {}", app.get_notice());

    // Archive: gone from the dropdown, transactions keep it. Uses the busiest active category
    // other than Transfer, so the check does not depend on which categories are archived today.
    let busiest = state
        .borrow()
        .db
        .categories()?
        .into_iter()
        .filter(|c| !c.archived && !c.built_in && c.tx_count > 0)
        .max_by_key(|c| c.tx_count)
        .context("no active category with transactions")?;
    let (target, target_n, target_name) = (busiest.id, busiest.tx_count, busiest.name);
    ensure!(dropdown_has(&state, &target_name));
    app.invoke_cat_set_archived(target as i32, true);
    ensure!(!dropdown_has(&state, &target_name), "archived category still in the dropdown");
    ensure!(category(&state, &target_name) == Some((target, target_n, true)));
    println!("10 archive: {}", app.get_notice());
    ensure!(app.get_cat_rows().iter().all(|r| r.id as i64 != target), "archived row shown while 'Show archived' is off");
    app.set_cat_show_archived(true);
    app.invoke_cat_refresh();
    app.invoke_cat_filter_changed(target_name.split(':').next().unwrap_or("").to_lowercase().into());
    println!("   show archived + filter: render {}", ms(shot("10-archived-shown.png")?));

    // A transaction in an archived category still shows its name in the register.
    app.set_page(0);
    app.invoke_filter_changed(target_name.to_lowercase().into());
    click(&window, row_x, first_row_y);
    println!("11 register row in archived category: {:?} | render {}", state.borrow().register.category_at(0), ms(shot("11-archived-in-register.png")?));
    click(&window, category_x, first_row_y);
    ensure!(!picker_categories(&app).contains(&target_name), "archived category offered in the picker");
    let first = picker_categories(&app).first().cloned().context("picker is empty")?;
    press(&window, Key::Return);
    let refiled = state.borrow().register.category_at(0).unwrap_or_default();
    ensure!(refiled == first, "Enter filed it under {refiled:?}, expected the first category {first:?}");
    println!("   picker skips the archived category; Enter refiled it to {refiled:?}");

    app.set_page(1);
    app.invoke_cat_set_archived(target as i32, false);
    ensure!(dropdown_has(&state, &target_name));
    println!("12 unarchive: {}", app.get_notice());

    // New category: the dialog closes when it is added, and stays open over a taken name.
    app.invoke_cat_select(-1);
    app.set_cat_dialog_open(true);
    app.set_cat_edit_name("Housing:Parking".into());
    println!("13 new category dialog | render {}", ms(shot("13-new-category.png")?));
    app.invoke_cat_add("Housing:Parking".into());
    ensure!(dropdown_has(&state, "Housing:Parking") && !app.get_cat_dialog_open(), "added, the dialog should close: {}", app.get_cat_message());
    println!("   {}", app.get_notice());
    app.set_cat_dialog_open(true);
    app.invoke_cat_add("housing:parking".into());
    ensure!(app.get_cat_dialog_open() && !app.get_cat_message().is_empty(), "a taken name should be refused in the dialog");
    println!("   duplicate refused with {:?} | render {}", app.get_cat_message(), ms(shot("13a-category-taken.png")?));
    app.set_cat_dialog_open(false);
    // Delete a category: confirmation first, then its transactions are uncategorised.
    app.invoke_cat_add("Testing:Delete me".into());
    let doomed = state.borrow().db.categories()?.into_iter().find(|c| c.name == "Testing:Delete me").context("added category missing")?.id;
    app.invoke_cat_filter_changed("".into());
    let doomed_row = state.borrow().categories.row_of(doomed).context("added category not listed")?;
    app.invoke_cat_select(doomed_row as i32);
    app.set_cat_dialog_open(true);
    app.invoke_cat_delete_start(doomed as i32);
    ensure!(app.get_cat_delete_pending() && app.get_cat_message().starts_with("Delete"), "delete should ask first: {}", app.get_cat_message());
    println!("   delete question | render {}", ms(shot("13c-delete-category.png")?));
    app.invoke_cat_delete_confirm();
    ensure!(!app.get_cat_delete_pending() && !dropdown_has(&state, "Testing:Delete me"), "the category was not deleted: {}", app.get_cat_message());
    ensure!(!app.get_cat_dialog_open(), "the dialog should close after deleting");
    println!("13b delete: {}", app.get_notice());

    // Accounts page: balances, archive / unarchive, totals.
    app.set_page(2);
    println!("15 accounts page: render {} | {} | assets {} debts {} net {}", ms(shot("15-accounts.png")?), app.get_acc_summary(), app.get_acc_assets(), app.get_acc_debts(), app.get_acc_net());
    let casey = state.borrow().db.accounts()?.into_iter().find(|a| a.name == "Casey").context("no Casey account")?;
    // Splitwise's balance; the Sheet still holds a 2-Nov payment deleted in Splitwise (excluded by an override).
    println!("   Casey balance {} (real data: it moves with every Splitwise import)", casey.balance_cents);
    let open = |zero: bool| -> Result<ledgerly_core::Account> {
        state
            .borrow()
            .db
            .accounts()?
            .into_iter()
            .filter(|a| !a.archived && a.tx_count > 0 && (a.balance_cents == 0) == zero)
            .min_by(|a, b| a.last_date.cmp(&b.last_date))
            .context("no such open account")
    };
    let busy = open(false)?;
    let before_refusal = state.borrow().accounts.totals();
    app.invoke_acc_set_archived(busy.id as i32, true);
    ensure!(state.borrow().accounts.totals() == before_refusal, "an account with a balance was archived");
    println!("16 archive {:?} refused: {} | render {}", busy.name, app.get_notice(), ms(shot("16-archive-refused.png")?));
    // Every account at 0.00 may already be archived: reopen one first.
    if open(true).is_err() {
        let parked = state.borrow().db.accounts()?.into_iter().find(|a| a.archived && a.balance_cents == 0 && a.tx_count > 0).context("no account at 0.00")?;
        app.invoke_acc_set_archived(parked.id as i32, false);
    }
    let net_before = state.borrow().accounts.totals();
    let stale = open(true)?;
    app.invoke_acc_set_archived(stale.id as i32, true);
    let net_after = state.borrow().accounts.totals();
    ensure!(net_after.archived == net_before.archived + 1, "archiving {} at $0.00 failed", stale.name);
    ensure!(net_after.assets + net_after.debts == net_before.assets + net_before.debts, "archiving at $0.00 changed the totals");
    ensure!(app.get_acc_rows().iter().all(|r| r.id as i64 != stale.id || r.is_group), "archived account still listed");
    ensure!(state.borrow().register.model_len() > 0 && state.borrow().db.all_transactions()?.iter().any(|t| t.account == stale.name), "archived account lost its transactions");
    println!("   archive {:?} at $0.00: {} | net {}", stale.name, app.get_notice(), app.get_acc_net());
    app.set_acc_show_archived(true);
    app.invoke_acc_refresh();
    println!("   show archived: render {}", ms(shot("16-accounts-archived.png")?));
    app.invoke_acc_set_archived(stale.id as i32, false);
    ensure!(state.borrow().accounts.totals() == net_before, "unarchiving did not restore the totals");
    println!("17 unarchive: {}", app.get_notice());
    app.set_acc_show_archived(false);
    app.invoke_acc_refresh();

    // Right-click → Adjust balance: a row today brings the account to the balance typed.
    let target = app.get_acc_rows().iter().find(|r| !r.is_group && !r.archived && r.name != "Casey").context("no open account")?;
    let name = target.name.to_string();
    let now = |name: &str| -> Result<i64> {
        Ok(state.borrow().db.accounts()?.into_iter().find(|a| a.name == name).context("account gone")?.balance_cents)
    };
    let was = now(&name)?;
    app.invoke_acc_adjust_balance(name.clone().into(), "1,234.56".into());
    ensure!(now(&name)? == 123_456 && app.get_notice().contains("balance adjustment"), "adjusting {name}: {}", app.get_notice());
    println!("17a adjust {name} from {}: {}", target.balance, app.get_notice());
    app.invoke_acc_adjust_balance(name.clone().into(), "1234.56".into());
    ensure!(app.get_notice().contains("already at"), "the same balance again: {}", app.get_notice());
    app.invoke_acc_adjust_balance(name.clone().into(), "lots".into());
    ensure!(now(&name)? == 123_456 && app.get_notice().contains("not a balance"), "a balance that is not one: {}", app.get_notice());
    let rows: Vec<crate::AccRow> = app.get_acc_rows().iter().collect();
    let at = rows.iter().position(|r| !r.is_group && r.name == name.as_str()).context("the account left the list")?;
    ensure!(rows[at].typed == "1,234.56", "the menu starts from {}", rows[at].typed);
    let above: f32 = rows[..at].iter().map(|r| if r.is_group { 36.0 } else { 58.0 }).sum();
    let position = LogicalPosition::new(400.0, app.get_probe_acc_y() + above + 29.0);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Right });
    window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Right });
    println!("   menu | render {}", ms(shot("17a-adjust-balance-menu.png")?));
    window.dispatch_event(WindowEvent::KeyPressed { text: Key::Escape.into() });
    window.dispatch_event(WindowEvent::KeyReleased { text: Key::Escape.into() });
    // Later steps count on the demo's balances: the adjustment goes again.
    {
        let mut guard = state.borrow_mut();
        let st = &mut *guard;
        let added: Vec<String> = st.db.all_transactions()?.into_iter().filter(|t| t.account == name && t.source == "manual" && t.payee == ledgerly_core::splits::ADJUSTMENT).map(|t| t.id).collect();
        ensure!(added.len() == 1, "one adjustment row, got {}", added.len());
        st.db.delete_transaction(&added[0])?;
        crate::controller::after_import(&app, st);
    }
    ensure!(now(&name)? == was, "the adjustment was not taken back");

    // New account: a name is needed, a taken one is refused, a new one is listed.
    app.set_acc_dialog_id(-1);
    app.set_acc_dialog_open(true);
    app.invoke_acc_add("  ".into());
    ensure!(app.get_acc_dialog_open() && !app.get_acc_dialog_message().is_empty(), "an empty name should be refused");
    let taken = open_names(&state)?.into_iter().next().context("no account")?;
    app.invoke_acc_add(taken.to_uppercase().into());
    ensure!(app.get_acc_dialog_message().contains(&taken), "{taken} in capitals should be taken: {}", app.get_acc_dialog_message());
    app.set_acc_edit_name("Headless Savings".into());
    println!("17b new account: render {}", ms(shot("17b-new-account.png")?));
    app.invoke_acc_add("Headless Savings".into());
    ensure!(!app.get_acc_dialog_open(), "adding failed: {}", app.get_acc_dialog_message());
    ensure!(app.get_acc_rows().iter().any(|r| r.name == "Headless Savings"), "the new account is not listed");
    println!("   {}", app.get_notice());
    // Clicking it opens Edit account; renaming onto another account asks before merging.
    let savings = app.get_acc_rows().iter().find(|r| r.name == "Headless Savings").context("no row")?.id;
    app.invoke_acc_edit(savings);
    ensure!(app.get_acc_dialog_open() && app.get_acc_edit_name() == "Headless Savings", "Edit account did not open with the name");
    app.invoke_acc_rename(savings, "Headless Reserve".into());
    ensure!(!app.get_acc_dialog_open() && app.get_acc_rows().iter().any(|r| r.name == "Headless Reserve"), "rename failed: {}", app.get_acc_dialog_message());
    println!("   {}", app.get_notice());
    app.invoke_acc_edit(savings);
    app.invoke_acc_rename(savings, taken.clone().into());
    ensure!(app.get_acc_merge_pending() && app.get_acc_dialog_open(), "renaming onto {taken} should ask first");
    println!("   merge question: {} | render {}", app.get_acc_dialog_message(), ms(shot("17c-account-merge.png")?));
    app.invoke_acc_dialog_close();
    ensure!(app.get_acc_rows().iter().any(|r| r.name == "Headless Reserve"), "cancel should leave it alone");

    // Sorting: by name A to Z, then by balance biggest first.
    let first_account = |app: &AppWindow| app.get_acc_rows().iter().find(|r| !r.is_group).map(|r| r.name.to_string()).unwrap_or_default();
    let open: Vec<ledgerly_core::Account> = state.borrow().db.accounts()?.into_iter().filter(|a| !a.archived).collect();
    app.invoke_acc_sort_by(1);
    let by_name = open.iter().map(|a| a.name.clone()).min_by_key(|n| n.to_lowercase()).unwrap_or_default();
    ensure!(first_account(&app) == by_name, "sorted by name, first is {:?} not {by_name:?}", first_account(&app));
    app.invoke_acc_sort_by(2);
    let richest = open.iter().max_by_key(|a| a.balance_cents).map(|a| a.name.clone()).unwrap_or_default();
    ensure!(first_account(&app) == richest, "sorted by balance, first is {:?} not {richest:?}", first_account(&app));
    println!("18 sort by name starts with {by_name:?}; by balance with {richest:?} | render {}", ms(shot("18-accounts-by-balance.png")?));
    app.invoke_acc_sort_by(0);

    // Budget: this month with the Sheet's plans, a plan typed in, notes, filling, the year.
    app.set_page(4);
    app.invoke_page_shown(4);
    let ui = app.global::<BudgetUi>();
    ensure!(ui.get_rows().row_count() > 10, "budget month has {} rows", ui.get_rows().row_count());
    let net = ui.get_rows().row_data(0).context("no rows")?;
    ensure!(ui.get_view() == 2 && net.section == 3 && !net.year.budget.is_empty(), "the Months view should open with the year's net first: {:?}", net.name);
    println!(
        "23 budget {}: {} | net {}: budget {} spent {} forecast {} ({}) | render {}",
        ui.get_title(), ui.get_subtitle(), ui.get_year_head(), net.year.budget, net.year.spent, net.year.forecast, net.year.diff, ms(shot("23-budget-month.png")?)
    );
    // An earlier step renamed Groceries.
    let row = |name: &str| ui.get_rows().iter().find(|r| !r.is_group && r.name.starts_with(name));
    let groceries = row("Groceries").context("no Groceries row")?;
    println!("   Groceries: planned {} actual {} left {}", groceries.plan, groceries.actual, groceries.left);
    ui.invoke_plan_edited(groceries.id, "800".into());
    let after = row("Groceries").context("Groceries gone")?;
    ensure!(after.plan == "$800.00", "typed 800, plan shows {:?}", after.plan);
    ui.invoke_open_detail(groceries.id);
    ensure!(ui.get_detail_open(), "the side panel did not open");
    let suggestions: Vec<String> = ui.get_detail_suggestions().iter().map(|s| format!("{} {}", s.label, s.value)).collect();
    println!("   panel: {} | {} transactions | suggestions {suggestions:?}", ui.get_detail_summary(), ui.get_detail_lines().row_count());
    ui.set_detail_note("Costco stock-up before the trip".into());
    ui.invoke_save_note(ui.get_detail_note());
    ensure!(row("Groceries").is_some_and(|r| r.note == "Costco stock-up before the trip"), "note not saved");
    println!("   note saved | render {}", ms(shot("24-budget-detail.png")?));
    ui.invoke_plan_edited(groceries.id, groceries.plan.clone());
    ui.invoke_open_month_note();
    println!("   month note panel: {} | {} over plan | render {}", ui.get_detail_summary(), ui.get_detail_lines().row_count(), ms(shot("24b-budget-month-note.png")?));
    ui.set_detail_open(false);

    // Months side by side: as many as fit (two at this window size), plans typed in any of them.
    ui.invoke_fit_changed(2);
    ui.invoke_set_view(2);
    let heads: Vec<String> = ui.get_month_heads().iter().map(|h| h.to_string()).collect();
    ensure!(heads.len() == 2 && ui.get_rows().iter().any(|r| r.months.row_count() == 2), "Months view shows {heads:?}");
    let g = row("Groceries").context("no Groceries row")?;
    let before = g.months.row_data(1).context("no second block")?.plan;
    ui.invoke_plan_edited_at(1, g.id, "765".into());
    ensure!(row("Groceries").and_then(|r| r.months.row_data(1)).is_some_and(|c| c.plan == "$765.00"), "plan typed in the second block did not stick");
    ui.invoke_plan_edited_at(1, g.id, before.clone());
    println!("23c months view {heads:?}: render {}", ms(shot("23c-budget-months.png")?));

    // Order: drag rows by their handle (the drop is worked out from the distance moved).
    let rows_now = || -> Vec<crate::BudgetRow> { ui.get_rows().iter().collect() };
    let at = |rows: &[crate::BudgetRow], f: &dyn Fn(&crate::BudgetRow) -> bool| rows.iter().position(|r| f(r));
    let height = |r: &crate::BudgetRow| if r.is_group { 40.0 } else { 48.0 };
    let distance = |rows: &[crate::BudgetRow], from: usize, to: usize| -> f32 {
        if to > from { rows[from + 1..=to].iter().map(height).sum::<f32>() - 4.0 } else { -rows[to..from].iter().map(height).sum::<f32>() + 4.0 }
    };
    let rows = rows_now();
    let restaurants = at(&rows, &|r| !r.is_group && r.name == "Restaurants").context("no Restaurants")?;
    let groceries = at(&rows, &|r| !r.is_group && r.name.starts_with("Groceries")).context("no Groceries")?;
    ui.invoke_dropped(restaurants as i32, distance(&rows, restaurants, groceries));
    let rows = rows_now();
    ensure!(
        at(&rows, &|r| r.name == "Restaurants") < at(&rows, &|r| r.name.starts_with("Groceries")),
        "dragging Restaurants above Groceries did not reorder"
    );
    let food = at(&rows, &|r| r.is_group && r.name == "Food").context("no Food header")?;
    let first_group = at(&rows, &|r| r.is_group && r.draggable).context("no movable group")?;
    let first_name = rows[first_group].name.to_string();
    ui.invoke_dropped(food as i32, distance(&rows, food, first_group));
    let groups: Vec<String> = rows_now().iter().filter(|r| r.is_group).map(|r| r.name.to_string()).collect();
    ensure!(groups.iter().position(|g| g == "Food") < groups.iter().position(|g| *g == first_name), "Food did not move above {first_name}: {groups:?}");
    println!("29 drag: Restaurants above Groceries, Food group first: {groups:?}");

    // Into another group: the category is renamed, keeping its old name as an alias.
    let rows = rows_now();
    let restaurants = at(&rows, &|r| r.name == "Restaurants").context("no Restaurants")?;
    let mortgage = at(&rows, &|r| r.name == "Mortgage").context("no Mortgage")?;
    let id = rows[restaurants].id;
    ui.invoke_dropped(restaurants as i32, distance(&rows, restaurants, mortgage));
    let moved = state.borrow().db.categories()?.into_iter().find(|c| c.id == i64::from(id)).context("category gone")?;
    ensure!(moved.name == "Housing:Restaurants", "moved to {:?}", moved.name);
    ensure!(state.borrow().picker.contains("Housing:Restaurants"), "the register's picker did not follow");
    println!("   into Housing: {} | {}", moved.name, ui.get_message());
    let rows = rows_now();
    let from = at(&rows, &|r| r.id == id && !r.is_group).context("moved row gone")?;
    let back = at(&rows, &|r| r.name.starts_with("Groceries")).context("no Groceries")?;
    ui.invoke_dropped(from as i32, distance(&rows, from, back));
    ensure!(state.borrow().db.categories()?.iter().any(|c| c.id == i64::from(id) && c.name == "Food:Restaurants"), "could not drag it back");

    // Groups and categories added and renamed on the page.
    ui.invoke_new_category("".into());
    ensure!(app.get_cat_dialog_open() && app.get_cat_edit_name().is_empty(), "New category should open empty");
    app.invoke_cat_add("Pets:Food".into());
    ensure!(rows_now().iter().any(|r| r.is_group && r.name == "Pets"), "a category in a new group should show the group: {}", app.get_cat_message());
    ui.invoke_new_category("Pets".into());
    ensure!(app.get_cat_dialog_open() && app.get_cat_edit_name() == "Pets:", "+ on a group should fill it in: {:?}", app.get_cat_edit_name());
    app.set_cat_edit_name("Pets:Vet".into());
    println!("30 new category in a group | render {}", ms(shot("30-budget-new-category.png")?));
    app.invoke_cat_add("Pets:Vet".into());
    ensure!(!app.get_cat_dialog_open(), "the dialog should close: {}", app.get_cat_message());
    let vet = rows_now().into_iter().find(|r| !r.is_group && r.name == "Vet" && r.group == "Pets").context("Vet not added")?;
    ui.invoke_rename_group_start("Pets".into());
    ensure!(rows_now().iter().any(|r| r.renaming), "group rename field not shown");
    ui.invoke_rename_group("Pets".into(), "Animals".into());
    ensure!(state.borrow().db.categories()?.iter().any(|c| c.name == "Animals:Vet"), "group rename did not rename its categories");
    ui.invoke_open_detail(vet.id);
    ui.invoke_rename_category("Vet bills".into());
    ensure!(state.borrow().db.categories()?.iter().any(|c| c.name == "Animals:Vet bills"), "category rename failed: {}", ui.get_message());
    ui.set_detail_open(false);
    state.borrow().db.add_group("Empty one")?;
    app.invoke_page_shown(4);
    ensure!(rows_now().iter().any(|r| r.is_group && r.name == "Empty one" && r.removable), "an empty group should be removable");
    ui.invoke_remove_group("Empty one".into());
    ensure!(rows_now().iter().all(|r| r.name != "Empty one"), "empty group not removed");
    println!("   {} | render {}", ui.get_message(), ms(shot("31-budget-ordered.png")?));

    // A month whose plan the Sheet overwrote: fill it from the 3-month average.
    ui.invoke_step(-1);
    ensure!(ui.get_rows().iter().all(|r| r.plan == "" || r.is_group), "October should have no plan yet");
    println!("25 {} before filling: {} | render {}", ui.get_title(), ui.get_subtitle(), ms(shot("25-budget-unplanned.png")?));
    ui.invoke_fill(2);
    ensure!(ui.get_rows().iter().any(|r| !r.is_group && r.plan != ""), "fill planned nothing");
    println!("   {} | {} | render {}", ui.get_message(), ui.get_subtitle(), ms(shot("25b-budget-filled.png")?));

    // Year view, then plan the next year from bills, plans and averages.
    ui.invoke_set_view(1);
    ensure!(ui.get_year_rows().row_count() > 10, "year view is empty");
    println!("26 year {}: {} | render {}", ui.get_title(), ui.get_subtitle(), ms(shot("26-budget-year.png")?));
    ui.invoke_plan_year(1);
    let next = ui.get_title();
    ensure!(ui.get_year_rows().iter().any(|r| r.kind == 0 && r.cells.iter().any(|c| c.state == 3)), "{next} has no plan");
    println!("   {} | render {}", ui.get_message(), ms(shot("26b-budget-next-year.png")?));
    let mortgage = ui.get_year_rows().iter().find(|r| r.name == "Mortgage").context("no Mortgage row")?;
    // The year grid runs December to January: the last column is January.
    ui.invoke_year_cell_clicked(mortgage.id, 11);
    ensure!(ui.get_view() == 2 && ui.get_detail_open(), "clicking a month did not open it");
    println!("   clicked Mortgage, Jan: {} | {}", ui.get_title(), ui.get_detail_summary());
    ui.set_detail_open(false);
    ui.invoke_go_today();

    // A category budgeted for the year: one amount, typed in the year block; its months hold
    // what is expected in them. A monthly category's budget stays put while its months change.
    let row = |name: &str| ui.get_rows().iter().find(|r| !r.is_group && r.name.starts_with(name));
    let gifts = row("Gifts").context("no Gifts row")?;
    ensure!(gifts.yearly && gifts.year.yearly && gifts.plan == "$450.00" && gifts.months.iter().all(|c| c.yearly), "the demo's Gifts should be yearly, expected in December: {:?}", gifts.plan);
    ui.invoke_year_plan_edited(gifts.id, "1200".into());
    let g = row("Gifts").context("Gifts gone")?;
    ensure!(g.year.budget == "$1,200" && g.year.forecast == "$1,200", "typed 1200 for the year: {:?} / {:?} ({})", g.year.budget, g.year.forecast, ui.get_message());
    println!("27 yearly Gifts: budget {} spent {} forecast {} ({}) | {} | render {}", g.year.budget, g.year.spent, g.year.forecast, g.year.diff, g.sub, ms(shot("27-budget-yearly.png")?));
    // Expected in November, nothing spent: flagged, and still counted as to come.
    ui.invoke_step(-1);
    ui.invoke_plan_edited_at(ui.get_picked_head(), gifts.id, "100".into());
    let nov = row("Gifts").context("Gifts gone")?;
    ensure!(nov.left_state == 4 && nov.year.forecast == "$1,200", "November's 100 should be flagged: state {}, forecast {}", nov.left_state, nov.year.forecast);
    ui.invoke_go_today();
    ui.invoke_open_detail(gifts.id);
    let expected: Vec<String> = ui.get_detail_expected().iter().map(|e| format!("{} {}{}", e.month, e.amount, if e.flagged { " !" } else { "" })).collect();
    ensure!(ui.get_detail_yearly() && ui.get_detail_plan() == "$1,200.00" && expected.iter().any(|e| e.starts_with("Nov") && e.ends_with('!')), "panel: {:?} {expected:?}", ui.get_detail_plan());
    println!("   panel: {} | expected {expected:?} | suggestions {:?} | render {}", ui.get_detail_summary(),
        ui.get_detail_suggestions().iter().map(|s| format!("{} {}", s.label, s.value)).collect::<Vec<_>>(), ms(shot("27b-budget-yearly-panel.png")?));
    ui.invoke_set_view(1);
    let grid = ui.get_year_rows().iter().find(|r| r.name == "Gifts").context("no Gifts in the year grid")?;
    ensure!(grid.cells.row_data(1).is_some_and(|c| c.state == 4), "the year grid should flag November");
    // Tall, so the Gifts rows are on screen.
    window.set_size(PhysicalSize::new(W, 1900));
    render(&window, None)?;
    println!("   year grid flags November | render {}", ms(shot("27c-budget-year-flag.png")?));
    ui.invoke_set_view(2);
    ui.invoke_step(-1);
    render(&window, None)?;
    // A tooltip as hovering shows it, next to the CATEGORY (i).
    let tip = app.global::<crate::TipUi>();
    tip.set_text("The year's budget is typed once in the year block and stays put; the months are what you expect, and the forecast follows them.".into());
    tip.set_x(370.0);
    tip.set_y(160.0);
    shot("27f-budget-months-flag.png")?;
    tip.set_text("".into());
    ui.invoke_go_today();
    window.set_size(PhysicalSize::new(W, H));
    render(&window, None)?;
    ui.invoke_open_detail(gifts.id);
    ui.invoke_set_yearly(false);
    ensure!(row("Gifts").is_some_and(|r| !r.yearly && r.plan == "$450.00"), "back to monthly: this year's months are its plans: {:?} ({})",
        row("Gifts").map(|r| (r.yearly, r.plan)), ui.get_message());
    ui.invoke_set_yearly(true);
    ensure!(row("Gifts").is_some_and(|r| r.yearly && r.year.budget == "$1,200"), "yearly again: the amount should be kept");
    ui.set_detail_open(false);
    let groceries = row("Groceries").context("no Groceries row")?;
    let plan_before = groceries.plan.clone();
    ui.invoke_year_plan_edited(groceries.id, "9000".into());
    let g = row("Groceries").context("Groceries gone")?;
    ensure!(g.year.budget == "$9,000" && g.plan == plan_before && g.year.info.starts_with("The months add up to"), "9,000 for a planned year: budget {}, plan {} (was {plan_before}), info {:?}", g.year.budget, g.plan, g.year.info);
    println!("   Groceries 9,000 for the year: plans kept, {}", g.year.info);
    ui.invoke_step(13);
    ui.invoke_year_plan_edited(groceries.id, "9000".into());
    let g = row("Groceries").context("Groceries gone")?;
    ensure!(g.plan == "$750.00", "an empty year is spread: {} ({})", g.plan, ui.get_message());
    println!("   {}: {}", ui.get_title(), ui.get_message());
    ui.invoke_go_today();
    ui.invoke_step(-1);
    ensure!(ui.get_year_head() == ui.get_title().split(' ').last().unwrap_or(""), "the year block follows the picked month");
    ui.invoke_go_today();
    // A wide window: full-size columns and more months. The first render lays it out.
    window.set_size(PhysicalSize::new(1920, 1080));
    render(&window, None)?;
    let wide = ms(shot("27d-budget-wide.png")?);
    ensure!(ui.get_month_heads().row_count() >= 3, "a wide window should show at least three months");
    ui.invoke_set_view(1);
    println!("   wide: {} months | render {wide} | year {}", ui.get_month_heads().row_count(), ms(shot("27e-budget-year-wide.png")?));
    ui.invoke_set_view(2);
    window.set_size(PhysicalSize::new(W, H));
    render(&window, None)?;

    // Bills: the Cashflow items, matched to this month's transactions; add and delete one.
    app.set_page(5);
    app.invoke_page_shown(5);
    let bills = app.global::<BillsUi>();
    let listed: Vec<String> = bills.get_rows().iter().map(|r| format!("{} {} [{}]", r.name, r.amount, r.status)).collect();
    println!("27 bills: {} | {listed:?} | render {}", bills.get_summary(), ms(shot("27-bills.png")?));
    let before = bills.get_rows().row_count();
    bills.invoke_edit(-1);
    ensure!(bills.get_editing(), "New bill did not open the editor");
    bills.set_e_name("Gym".into());
    bills.set_e_amount("45".into());
    bills.set_e_repeat(0);
    bills.set_e_start("2026-12-03".into());
    println!("   editor | render {}", ms(shot("28-bill-editor.png")?));
    bills.invoke_save();
    ensure!(!bills.get_editing() && bills.get_rows().row_count() == before + 1, "saving did not add the bill: {}", bills.get_e_message());
    let gym = bills.get_rows().iter().find(|r| r.name == "Gym").context("no Gym")?;
    bills.invoke_edit(gym.id);
    bills.invoke_delete();
    ensure!(bills.get_rows().row_count() == before, "delete did not remove the bill");
    println!("   added and deleted a bill: {}", bills.get_message());
    println!("   register line: {:?}", app.get_reg_upcoming());
    // The search box, then one date of a bill set to nothing from its right-click menu.
    bills.set_filter("mortgage".into());
    bills.invoke_filter_changed("mortgage".into());
    let found: Vec<String> = bills.get_rows().iter().map(|r| r.name.to_string()).collect();
    ensure!(!found.is_empty() && found.len() < before && found.iter().all(|n| n.to_lowercase().contains("mortgage")), "the search keeps the mortgage: {found:?}");
    println!("27b search {:?}: {found:?} · {} | render {}", bills.get_filter(), bills.get_summary(), ms(shot("27b-bills-search.png")?));
    bills.set_filter("".into());
    bills.invoke_filter_changed("".into());
    ensure!(bills.get_rows().row_count() == before, "every bill again");
    let (i, due) = bills.get_rows().iter().enumerate().find(|(_, r)| r.state == 0 && !r.due.is_empty() && !r.usual.contains("estimate")).context("no bill due this month")?;
    bills.invoke_set_amount(due.id, due.due.clone(), "0".into(), due.sign);
    let after = bills.get_rows().iter().find(|r| r.id == due.id).context("the bill went away")?;
    ensure!(after.custom && after.status.starts_with("Nothing") && after.state == 1, "nothing to pay on {}: {}", due.due_label, after.status);
    let at = bills.get_rows().iter().position(|r| r.id == due.id).unwrap_or(i);
    let position = LogicalPosition::new(app.get_probe_row_x(), app.get_probe_bills_y() + at as f32 * 56.0 + 28.0);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Right });
    window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Right });
    println!("27c {} on {}: {} | render {}", due.name, due.due_label, after.status, ms(shot("27c-bills-amount-menu.png")?));
    window.dispatch_event(WindowEvent::KeyPressed { text: slint::platform::Key::Escape.into() });
    window.dispatch_event(WindowEvent::KeyReleased { text: slint::platform::Key::Escape.into() });
    bills.invoke_clear_amount(due.id, due.due.clone());
    let back = bills.get_rows().iter().find(|r| r.id == due.id).context("the bill went away")?;
    ensure!(!back.custom && back.status == due.status, "back to {}: {}", due.status, back.status);

    // Reports: net worth by month, groups switched on and off, an account left out.
    // Earlier steps may have saved Reports choices; start from the defaults.
    state.borrow().db.set_setting("reports.range", "1")?;
    state.borrow().db.set_setting("reports.groups", "liquid,investments")?;
    state.borrow().db.set_setting("reports.lines", "liquid,investments,net")?;
    // The Labels step left the page on Labels.
    app.global::<ReportsUi>().set_report(0);
    app.set_page(8);
    app.invoke_page_shown(8);
    // An event lets the page's change handlers run, as the event loop would: the chart then
    // reports its size and the lines are redrawn for it.
    window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(1.0, 1.0) });
    render(&window, None)?;
    let rep = app.global::<ReportsUi>();
    ensure!(rep.get_message().is_empty(), "net worth: {}", rep.get_message());
    ensure!(rep.get_points().row_count() == 36 && rep.get_months().row_count() == 36, "3 years should be 36 months, got {}", rep.get_points().row_count());
    ensure!(!rep.get_net_line().contains("L700.0"), "the lines were drawn for the default size, not the plot's");
    let stat = |i: usize| rep.get_stats().row_data(i).map(|s| s.value.to_string()).unwrap_or_default();
    let stats: Vec<String> = rep.get_stats().iter().map(|s| format!("{} {}", s.label, s.value)).collect();
    println!("36 net worth {}: {stats:?} | render {}", rep.get_subtitle(), ms(shot("36-net-worth.png")?));
    // RESP alone: switch Liquid and Investments off, RESP on.
    rep.invoke_group_toggled(0);
    rep.invoke_group_toggled(1);
    rep.invoke_group_toggled(2);
    ensure!(stat(0) == stat(4) && rep.get_total_label() == "RESP", "RESP alone should total the RESP tile: {} vs {}", stat(0), stat(4));
    ensure!(state.borrow().db.setting("reports.groups")?.as_deref() == Some("resp"), "the groups switched on were not remembered");
    println!("   RESP alone: {} | render {}", stat(0), ms(shot("36b-resp-alone.png")?));
    rep.invoke_group_toggled(0);
    rep.invoke_group_toggled(1);
    rep.invoke_group_toggled(2);
    let net_now = stat(0);
    // Hiding lines leaves the total: the net worth line alone, then no line for it either.
    rep.invoke_line_toggled(0);
    rep.invoke_line_toggled(1);
    ensure!(stat(0) == net_now && rep.get_total_name() == "Net worth", "hiding lines changed the total: {} vs {net_now}", stat(0));
    ensure!(rep.get_liquid_line() == "M0 0" && rep.get_investments_line() == "M0 0" && rep.get_net_line() != "M0 0", "the net worth line should be drawn alone");
    ensure!(state.borrow().db.setting("reports.lines")?.as_deref() == Some("net"), "the lines shown were not remembered");
    println!("   net worth line alone | render {}", ms(shot("36b2-net-worth-line.png")?));
    rep.invoke_line_toggled(3);
    ensure!(rep.get_net_line() == "M0 0" && stat(0) == net_now, "hiding the net worth line should keep its tile");
    rep.invoke_line_toggled(0);
    rep.invoke_line_toggled(1);
    rep.invoke_line_toggled(3);
    // The total is the latest month's, so the account left out needs a balance then too (on the
    // first of a month the settle-up can bring Casey to $0).
    rep.invoke_month_picked(35);
    let held_now: Vec<slint::SharedString> = rep.get_accounts().iter().filter(|a| a.kind == 0 && a.balance != "$0.00").map(|a| a.name).collect();
    rep.invoke_month_picked(12);
    ensure!(rep.get_selected() == 12 && rep.get_accounts_title().contains("END OF"), "picking a month did not select it");
    let account = rep
        .get_accounts()
        .iter()
        .find(|a| a.kind == 0 && a.counted && a.balance != "$0.00" && held_now.contains(&a.name))
        .context("no counted account")?
        .name;
    rep.invoke_account_counted(account.clone(), false);
    ensure!(stat(0) != net_now && rep.get_accounts().iter().any(|a| a.name == account && !a.counted), "leaving {account} out did nothing");
    println!("   left out {account}: {} | {} | render {}", stat(0), rep.get_accounts_title(), ms(shot("36c-left-out.png")?));
    rep.invoke_account_counted(account.clone(), true);
    ensure!(stat(0) == net_now, "counting {account} again did not restore the total");
    rep.invoke_range_changed(3);
    render(&window, None)?;
    println!("   all history: {} months | render {}", rep.get_points().row_count(), ms(shot("36d-net-worth-all.png")?));
    rep.invoke_range_changed(1);

    // Cashflow: Chequing's balance through its unpaid bills, with the Casey settle-up estimated.
    app.set_page(6);
    app.invoke_page_shown(6);
    let cf = app.global::<CashflowUi>();
    let lines: Vec<String> = cf.get_rows().iter().filter(|r| r.kind == 0).map(|r| format!("{} {} {} -> {}", r.date, r.name, r.amount, r.balance)).collect();
    ensure!(!lines.is_empty(), "cashflow is empty");
    // Card statements are estimates too: pick the settle-up bill itself.
    let settle_ids: Vec<i32> = state.borrow().db.bills()?.iter().filter(|b| b.is_settle_up()).map(|b| b.id as i32).collect();
    let settle = cf.get_rows().iter().find(|r| r.estimated && settle_ids.contains(&r.bill_id)).context("no estimated settle-up")?;
    let stats: Vec<String> = cf.get_stats().iter().map(|s| format!("{} {} ({})", s.label, s.value, s.note)).collect();
    println!("33 cashflow {}: {stats:?}", cf.get_subtitle());
    // Each month's heading carries its lowest balance, the LOWEST tile's among them.
    let headings = |cf: &CashflowUi| cf.get_rows().iter().filter(|r| r.kind == 1).collect::<Vec<_>>();
    let lows = headings(&cf);
    let lowest = cf.get_stats().iter().nth(1).map(|s| s.value).unwrap_or_default();
    ensure!(lows.len() >= 3 && lows.iter().any(|l| l.balance == lowest), "lowest each month, overall {lowest}: {lows:?}");
    println!("   lowest each month: {}", lows.iter().map(|l| format!("{} {} ({})", l.name, l.balance, l.detail)).collect::<Vec<_>>().join(" | "));
    println!("   settle-up {} {} | {}", settle.date, settle.amount, settle.detail);
    for l in lines.iter().take(12) {
        println!("   {l}");
    }
    shot("33-cashflow.png")?;
    cf.set_min_balance("500".into());
    cf.invoke_min_balance_edited("500".into());
    ensure!(state.borrow().db.min_balance(&state.borrow().cashflow_account)? == Some(50_000), "minimum not stored");
    println!("   minimum 500: {} below | render {}", cf.get_rows().iter().filter(|r| r.below).count(), ms(shot("33b-cashflow-min.png")?));
    cf.set_horizon(2);
    cf.invoke_horizon_changed(2);
    ensure!(headings(&cf).len() >= 6 && headings(&cf).iter().all(|r| !r.balance.is_empty()), "every month heading has its lowest");
    // The best month's lowest as the minimum: the other headings turn red. It is read off the page,
    // as the demo's balances move with today's date.
    app.set_notice("".into());
    let cents = |r: &crate::FlowRow| ledgerly_core::money::parse_cents(&r.balance).unwrap_or(i64::MIN);
    let best = headings(&cf).iter().map(cents).max().filter(|b| *b > 0).context("no month stays above zero")?;
    cf.invoke_min_balance_edited(format!("{}.{:02}", best / 100, best % 100).into());
    ensure!(headings(&cf).iter().any(|r| r.below) && headings(&cf).iter().any(|r| !r.below), "some months below the minimum, some not");
    shot("33d-cashflow-month-lows.png")?;
    cf.invoke_min_balance_edited("500".into());
    cf.set_horizon(1);
    cf.invoke_horizon_changed(1);
    // A bill's amount for one date, set by hand: nothing to pay this time, then a lower e-bill,
    // then back to the usual amount.
    let flows = |cf: &CashflowUi| cf.get_rows().iter().collect::<Vec<_>>();
    let fixed = flows(&cf).into_iter().find(|r| r.kind == 0 && !r.estimated && !r.positive).context("no fixed bill on Cashflow")?;
    let this = |cf: &CashflowUi| flows(cf).into_iter().find(|r| r.kind == 0 && r.bill_id == fixed.bill_id && r.due == fixed.due);
    let end = |cf: &CashflowUi| cf.get_stats().iter().nth(2).map(|s| s.value.to_string()).unwrap_or_default();
    let before_end = end(&cf);
    cf.invoke_set_amount(fixed.bill_id, fixed.due.clone(), "0".into(), fixed.sign);
    let zero = this(&cf).context("the bill's line went away")?;
    ensure!(zero.custom && zero.late.is_empty() && zero.detail.starts_with("Nothing to pay"), "nothing to pay: {:?} {:?}", zero.late, zero.detail);
    ensure!(end(&cf) != before_end, "the balance at the end should move: {before_end}");
    println!("33c {} on {}: {} · {} | {}", fixed.name, fixed.due_label, zero.amount, zero.detail, app.get_notice());
    cf.invoke_set_amount(fixed.bill_id, fixed.due.clone(), "12.34".into(), fixed.sign);
    let low = this(&cf).context("the bill's line went away")?;
    ensure!(low.custom && low.amount == crate::register::money(-1_234).as_str(), "a typed amount goes out like the bill: {}", low.amount);
    // Right-click the line: its menu, with the amount in the box.
    let mut y = app.get_probe_flow_y();
    for r in flows(&cf) {
        if r.kind == 0 && r.bill_id == fixed.bill_id && r.due == fixed.due {
            break;
        }
        y += if r.kind == 1 { 34.0 } else if r.estimated { 72.0 } else { 52.0 };
    }
    let position = LogicalPosition::new(app.get_probe_row_x(), y + 20.0);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Right });
    window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Right });
    println!("   {} then {} | render {}", zero.amount, low.amount, ms(shot("33c-cashflow-amount-menu.png")?));
    window.dispatch_event(WindowEvent::KeyPressed { text: slint::platform::Key::Escape.into() });
    window.dispatch_event(WindowEvent::KeyReleased { text: slint::platform::Key::Escape.into() });
    cf.invoke_clear_amount(fixed.bill_id, fixed.due.clone());
    let back = this(&cf).context("the bill's line went away")?;
    ensure!(!back.custom && back.amount == fixed.amount && end(&cf) == before_end, "back to the usual amount: {}", back.amount);
    ensure!(state.borrow().db.bills()?.iter().all(|b| b.amounts.is_empty()), "nothing left set by hand");

    // The settle-up bill in the editor: estimated amount, shared categories ticked.
    app.global::<BillsUi>().invoke_edit(settle.bill_id);
    let bills_ui = app.global::<BillsUi>();
    let shared: Vec<String> = bills_ui.get_e_shared().iter().filter(|r| r.shared).map(|r| format!("{} [{}]", r.name, r.auto)).collect();
    ensure!(bills_ui.get_e_settles() > 0 && !shared.is_empty(), "settle-up editor shows no shared categories");
    println!("34 settle-up editor: {shared:?} | render {}", ms(shot("34-settle-editor.png")?));
    bills_ui.set_editing(false);

    // Zoom: two steps smaller (Ctrl+scroll and Ctrl+− call this from winit, which a headless run
    // does not have); Ctrl+0 goes back.
    app.set_page(4);
    app.invoke_page_shown(4);
    app.invoke_zoom(-1);
    app.invoke_zoom(-1);
    let zoomed = state.borrow().zoom;
    ensure!((zoomed - 0.8).abs() < 0.01, "Ctrl+scroll left the zoom at {zoomed}");
    println!("32 zoom {}: render {}", app.get_zoom_label(), ms(shot("32-zoom-80.png")?));
    app.invoke_zoom(0);
    ensure!((state.borrow().zoom - 1.0).abs() < 0.01 && app.get_zoom_label().is_empty(), "Ctrl+0 did not reset the zoom");

    // The same two pages in the light scheme.
    app.set_theme_override(1);
    app.invoke_cat_filter_changed("".into());
    app.set_cat_show_archived(false);
    app.invoke_cat_refresh();
    app.invoke_cat_select(-1);
    shot("14-categories-light.png")?;
    app.set_page(0);
    app.invoke_filter_changed("".into());
    shot("15-register-light.png")?;
    app.set_page(2);
    shot("17-accounts-light.png")?;
    app.set_page(4);
    app.invoke_page_shown(4);
    shot("23b-budget-light.png")?;
    println!("14 light scheme screenshots written");

    app.set_theme_override(2);
    sync_check(&app, &state, &work, &window, &shot)?;

    drop(app);
    drop(state);
    let _ = std::fs::remove_dir_all(&work);
    println!("done; ran on the demo household ({})", copy.display());
    Ok(())
}

/// Splitwise as the headless check sees it: one group with one other person; expenses made
/// here or added by `add` (as if typed in Splitwise).
#[derive(Default)]
struct FakeSplitwise {
    made: std::cell::RefCell<Vec<serde_json::Value>>,
}

impl FakeSplitwise {
    const ME: i64 = 1;
    const OTHER: i64 = 2;
    const GROUP: i64 = 77;

    /// `payer` paid; the other member owes `their_share_cents`.
    fn expense(&self, description: &str, date: &str, their_share_cents: i64, payer: i64) -> serde_json::Value {
        let other = if payer == Self::ME { Self::OTHER } else { Self::ME };
        let share = format!("{}.{:02}", their_share_cents / 100, their_share_cents % 100);
        serde_json::json!({
            "id": 900_000 + self.made.borrow().len() as i64,
            "group_id": Self::GROUP,
            "description": description,
            "date": format!("{date}T12:00:00Z"),
            "payment": false,
            "deleted_at": null,
            "users": [
                {"user_id": payer, "net_balance": share},
                {"user_id": other, "net_balance": format!("-{share}")},
            ],
        })
    }

    fn add(&self, description: &str, cost_cents: i64) {
        let v = self.expense(description, &chrono::Local::now().date_naive().to_string(), cost_cents / 2, Self::ME);
        self.made.borrow_mut().push(v);
    }
}

impl ledgerly_core::splitwise::Api for FakeSplitwise {
    fn current_user(&self) -> Result<i64> {
        Ok(Self::ME)
    }
    fn groups(&self) -> Result<Vec<ledgerly_core::splitwise::Group>> {
        Ok(vec![ledgerly_core::splitwise::Group { id: Self::GROUP, name: "Test group".into(), members: vec![(Self::ME, "Alex".into()), (Self::OTHER, "Tester".into())] }])
    }
    fn expenses(&self, _group_id: i64, _since: Option<chrono::NaiveDate>) -> Result<Vec<serde_json::Value>> {
        Ok(self.made.borrow().clone())
    }
    fn create(&self, new: &ledgerly_core::splitwise::NewExpense) -> Result<serde_json::Value> {
        let v = self.expense(&new.description, &new.date.to_string(), new.their_share_cents, new.payer);
        self.made.borrow_mut().push(v.clone());
        Ok(v)
    }
}

/// Dropbox sync against `sync::Memory`, run inline: connect to an empty folder, upload an edit,
/// hand over to another computer when it asks (read-only, edits refused), take it back.
fn sync_check(app: &AppWindow, state: &Shared, work: &Path, window: &MinimalSoftwareWindow, shot: &dyn Fn(&str) -> Result<Duration>) -> Result<()> {
    use crate::sync_ui::{self, Mode};
    use ledgerly_core::sync::{self, Holder, Memory};
    use std::sync::Arc;
    let mem = Arc::new(Memory::default());
    {
        let mut st = state.borrow_mut();
        st.sync.inline = true;
        st.sync.device = "box".into();
        st.sync.local_path = work.join("sync.json");
        st.sync.handover = Duration::ZERO;
    }
    sync_ui::start(app, state, Some(mem.clone()));
    ensure!(state.borrow().sync.mode == Mode::Off, "sync must start off");
    sync_ui::connected(app, state);
    ensure!(state.borrow().sync.mode == Mode::Holding, "connecting to an empty folder should publish and hold: {:?}", state.borrow().sync.status);
    ensure!(mem.has(sync::DATABASE) && mem.has(sync::MANIFEST), "nothing went up");
    let files = state.borrow().db.all_attachments()?.len();
    ensure!(files > 0 && sync::remote_attachments(&*mem)?.len() == files, "the attachment files did not all go up");
    let first = state.borrow().sync.local.db_rev.clone();

    let cat = state.borrow().db.categories()?.into_iter().next().context("no categories")?;
    state.borrow().db.set_archived(cat.id, cat.archived)?;
    sync_ui::tick(app, state, true);
    ensure!(state.borrow().sync.local.db_rev != first, "the edit was not uploaded");
    ensure!(app.global::<crate::SyncUi>().get_side().starts_with("Dropbox · saved"), "sidebar says {:?}", app.global::<crate::SyncUi>().get_side());
    println!("39 Dropbox: connected and holding; an edit went up ({:?}); sidebar {:?}", state.borrow().sync.local.db_rev, app.global::<crate::SyncUi>().get_side());

    sync::ask(&*mem, "surface")?;
    sync_ui::changed(app, state);
    ensure!(matches!(state.borrow().sync.mode, Mode::ReadOnly { .. }), "asked, the box should hand over: {:?}", state.borrow().sync.mode);
    let lock = sync::read_lock(&*mem)?;
    ensure!(lock.lock.as_ref().is_some_and(|l| l.released), "the lock was not released");
    // Looking around a read-only copy writes nothing: every page shows without an error.
    app.set_notice("".into());
    crate::controller::reload_pages(app, &mut state.borrow_mut());
    for page in 0..=8 {
        app.set_page(page);
        app.invoke_page_shown(page);
        ensure!(!app.get_notice().contains("Not saved"), "page {page}, read-only: {:?}", app.get_notice());
        ensure!(!app.global::<BudgetUi>().get_message().contains("readonly"), "page {page}, read-only: {:?}", app.global::<BudgetUi>().get_message());
    }
    let refused = state.borrow().db.set_archived(cat.id, cat.archived).err().context("a read-only database took an edit")?;
    crate::notice::show(app, format!("{refused:#}").into());
    ensure!(app.get_notice().starts_with("Not saved"), "refusal said {:?}", app.get_notice());
    app.set_page(0);
    println!("   asked by surface: read-only | {} | render {}", app.get_notice(), ms(shot("39-sync-read-only.png")?));

    sync::take(&*mem, "surface", &lock)?;
    app.global::<crate::SyncUi>().invoke_act();
    ensure!(matches!(state.borrow().sync.mode, Mode::Asking { .. }), "Take over should ask first: {:?}", state.borrow().sync.mode);
    sync_ui::tick(app, state, true);
    ensure!(state.borrow().sync.mode == Mode::Holding, "no answer: the box should take it anyway: {:?}", state.borrow().sync.mode);
    ensure!(sync::read_lock(&*mem)?.holder("box") == Holder::Me, "the lock is not the box's");
    state.borrow().db.set_archived(cat.id, cat.archived)?;
    app.set_page(7);
    // Tall enough to show the Dropbox card under Splitwise.
    window.set_size(PhysicalSize::new(W, 1100));
    println!("   took over again: {} | render {}", app.global::<crate::SyncUi>().get_status(), ms(shot("39b-sync-settings.png")?));
    window.set_size(PhysicalSize::new(W, H));

    sync_ui::closing(state);
    ensure!(sync::read_lock(&*mem)?.holder("box") == Holder::Free, "closing did not let go");

    // What a second computer would download: every attachment file, unchanged.
    let names: Vec<String> = state.borrow().db.all_attachments()?.into_iter().map(|a| a.file).collect();
    let r: &dyn ledgerly_core::dropbox::Remote = &*mem;
    for name in &names {
        let bytes = sync::download_attachment(r, name)?.context("an attachment is missing in Dropbox")?;
        ensure!(bytes == std::fs::read(state.borrow().sync.attachments_dir.join(name))?, "{name} differs in Dropbox");
    }
    println!("   {} attachment files are in Dropbox, byte for byte", names.len());
    println!("   closing let go of the lock");

    // Changed while not syncing (an older Ledgerly, say): the next start sends it.
    let before = state.borrow().sync.local.db_rev.clone();
    {
        let other = ledgerly_core::Db::open(&state.borrow().sync.db_path)?;
        other.set_archived(cat.id, !cat.archived)?;
        other.set_archived(cat.id, cat.archived)?;
        let cats = other.categories()?;
        let last = cats.last().context("no categories")?;
        other.set_archived(last.id, !last.archived)?;
    }
    sync_ui::start(app, state, Some(mem.clone()));
    ensure!(state.borrow().sync.mode == Mode::Holding, "restarted: {:?}", state.borrow().sync.mode);
    ensure!(state.borrow().sync.local.db_rev != before, "the change made while not syncing was not sent");
    let (bytes, _) = sync::download_db(&*mem)?.context("no database in Dropbox")?;
    let sent = work.join("sent.db");
    std::fs::write(&sent, bytes)?;
    ensure!(ledgerly_core::Db::fingerprint_file(&sent)? == state.borrow().db.fingerprint()?, "Dropbox's copy differs from this computer's");
    println!("   a change made while not syncing went up at the next start");
    sync_ui::closing(state);
    Ok(())
}

/// A one-page PDF saying `text` in Helvetica (not embedded), built by hand: header, five objects,
/// the cross-reference table with their offsets, trailer.
fn tiny_pdf(text: &str) -> Vec<u8> {
    let content = format!("BT /F1 28 Tf 72 700 Td ({text}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{object}\nendobj\n", i + 1).bytes());
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for offset in offsets {
        out.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).bytes());
    out
}
