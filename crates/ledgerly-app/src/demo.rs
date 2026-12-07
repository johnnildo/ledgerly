//! A made-up household, for showing Ledgerly without anyone's real data and for the headless
//! check. `ledgerly-app --demo-shots <dir>` saves screenshots of the main pages filled with it;
//! the headless check (`--screenshots`) runs on it too. Everything lives in a temporary folder;
//! the user's database is never opened.

use crate::controller::build;
use crate::headless::{Headless, render};
use crate::{BudgetUi, LabelsUi, ReportsUi};
use anyhow::{Context, Result};
use chrono::{Datelike, Days, Local, NaiveDate, Weekday};
use ledgerly_core::reports::WorthGroup;
use ledgerly_core::{Db, Every, Kind, Month, NewBill, NewTx, Tx};
use slint::platform::WindowEvent;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::{ComponentHandle, LogicalPosition, PhysicalSize};
use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

/// A small deterministic generator, so the demo looks the same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    /// Cents between `lo` and `hi` dollars.
    fn cents(&mut self, lo: f64, hi: f64) -> i64 {
        let f = (self.next() % 10_000) as f64 / 10_000.0;
        ((lo + (hi - lo) * f) * 100.0).round() as i64
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[(self.next() % items.len() as u64) as usize]
    }
    fn chance(&mut self, p: f64) -> bool {
        (self.next() % 10_000) as f64 / 10_000.0 < p
    }
}

struct Book {
    rows: Vec<NewTx>,
}

impl Book {
    fn add(&mut self, account: &str, date: NaiveDate, payee: &str, category: &str, cents: i64) {
        let n = self.rows.len();
        self.rows.push(NewTx {
            id: format!("demo:{n}"),
            source: "demo".into(),
            account: account.into(),
            date: date.format("%Y-%m-%d").to_string(),
            payee: payee.into(),
            category: category.into(),
            memo: String::new(),
            amount_cents: cents,
            external_id: String::new(),
        });
    }

    /// Both sides of a transfer; they are linked once loaded.
    fn transfer(&mut self, from: &str, to: &str, date: NaiveDate, cents: i64) {
        self.add(from, date, &format!("Transfer to {to}"), "Transfer", -cents);
        self.add(to, date, &format!("Transfer from {from}"), "Transfer", cents);
    }

    fn balance(&self, account: &str, upto: NaiveDate) -> i64 {
        let upto = upto.format("%Y-%m-%d").to_string();
        self.rows.iter().filter(|t| t.account == account && t.date <= upto).map(|t| t.amount_cents).sum()
    }
}

fn day(m: Month, d: u32) -> NaiveDate {
    let last = m.last_day().day();
    NaiveDate::from_ymd_opt(m.year, m.month, d.min(last)).expect("valid day")
}

/// The first month of the demo's history: four years back, so every report range has data.
pub fn first_month(today: NaiveDate) -> Month {
    Month::new(today.year() - 4, today.month()).add(1)
}

/// Four years of a made-up household's money, up to today: a couple paying a mortgage, a card
/// paid monthly, savings, a TFSA, an RRSP and an RESP; costs shared with a partner through a
/// Splitwise-style account (Casey) and a co-parent's account (Sam).
pub fn household(today: NaiveDate) -> Vec<NewTx> {
    let mut rng = Rng(0x5eed_1234_abcd);
    let mut b = Book { rows: Vec::new() };
    let first = first_month(today);
    let start = first.first_day();
    for (account, cents) in [("Chequing", 320_000), ("Savings", 800_000), ("Visa", -45_000), ("TFSA", 1_200_000), ("RRSP", 1_850_000), ("RESP", 600_000)] {
        b.add(account, start, "Starting Balance", "", cents);
    }
    // An old card, paid off and closed in the first year; a gift card spent to zero.
    b.add("Old Visa", start + Days::new(3), "Hardware Depot", "Purchases:Household", -21_550);
    b.transfer("Chequing", "Old Visa", start + Days::new(40), 21_550);
    b.add("Gift card", start + Days::new(10), "Gift from family", "Income", 5_000);
    b.add("Gift card", start + Days::new(25), "Book Nook", "Purchases:Gifts", -5_000);
    // Tenant insurance, filed under an old category before the categories were reorganised.
    b.add("Visa", start + Days::new(9), "Shield Insurance", "Insurance:Tenant Insurance", -2_800);
    b.add("Visa", start + Days::new(9), "Life Co", "Insurance:Life Insurance", -4_500);
    // A loan from family, still owed.
    b.transfer("Casey loan", "Chequing", today - Days::new(150), 600_000);

    let mut m = first;
    while m.first_day() <= today {
        let winter = matches!(m.month, 11 | 12 | 1 | 2 | 3);
        // Income and fixed costs.
        b.add("Chequing", day(m, 15), "Acme Corp Payroll", "Income", 265_000);
        b.add("Chequing", day(m, 31), "Acme Corp Payroll", "Income", 265_000);
        b.add("Chequing", day(m, 1), "Maple Bank Mortgage", "Housing:Mortgage", -185_000);
        b.add("Chequing", day(m, 8), "City Hydro", "Housing:Utilities", -rng.cents(if winter { 120.0 } else { 70.0 }, if winter { 165.0 } else { 105.0 }));
        b.add("Chequing", day(m, 3), "Metro Transit", "Transportation:Transit", -5_000);
        b.add("Chequing", day(m, 4), "Life Co", "Bills:Life Insurance", -4_500);
        b.add("Visa", day(m, 10), "Shield Insurance", "Housing:Tenant Insurance", -2_800);
        b.add("Visa", day(m, 12), "FastNet Internet", "Bills:Internet", -6_500);
        b.add("Visa", day(m, 20), "Mobile Co", "Bills:Phone", -4_500);
        b.add("Visa", day(m, 5), "StreamFlix", "Bills:Streaming", -1_699);
        b.add("Visa", day(m, 22), "MusicBox", "Bills:Streaming", -1_099);
        // Everyday spending on the card.
        let mut d = m.first_day();
        while d <= m.last_day() {
            if d.weekday() == Weekday::Sat {
                b.add("Visa", d, rng.pick(&["Fresh Market", "Green Grocer", "Bulk Club"]), "Food:Groceries", -rng.cents(55.0, 185.0));
            }
            if rng.chance(0.2) {
                b.add("Visa", d, rng.pick(&["Corner Café", "Noodle House", "Pizza Place", "Taco Stand", "Sushi Bar"]), "Food:Restaurants", -rng.cents(12.0, 78.0));
            }
            if d.day() % 10 == 4 {
                b.add("Visa", d, "City Gas", "Transportation:Gas", -rng.cents(45.0, 72.0));
            }
            if rng.chance(0.06) {
                b.add("Visa", d, rng.pick(&["Hardware Depot", "Home Goods"]), "Purchases:Household", -rng.cents(15.0, 120.0));
            }
            if rng.chance(0.04) {
                b.add("Visa", d, rng.pick(&["Cinema 8", "Bowling Lanes", "City Museum"]), "Entertainment:Outings", -rng.cents(20.0, 90.0));
            }
            if rng.chance(0.03) {
                b.add("Visa", d, "Pharmacy Plus", "Health:Pharmacy", -rng.cents(12.0, 45.0));
            }
            if rng.chance(0.025) {
                b.add("Visa", d, rng.pick(&["Style Co", "Shoe Shop"]), "Purchases:Clothing", -rng.cents(30.0, 140.0));
            }
            if m.month == 12 && d.day() > 5 && d.day() < 24 && rng.chance(0.3) {
                b.add("Visa", d, rng.pick(&["Toy Town", "Book Nook", "Gift Gallery"]), "Purchases:Gifts", -rng.cents(25.0, 110.0));
            }
            d = d + Days::new(1);
        }
        if rng.chance(0.15) {
            b.add("Visa", day(m, 18), "Smile Dental", "Health:Dentist", -rng.cents(90.0, 260.0));
        }
        // Shared with Casey: half of the groceries and restaurants Casey paid for is owed to
        // Casey (negative), half of the internet bill is Casey's to pay (positive). Casey settles
        // the balance on the 1st.
        b.add("Casey", day(m, 6), "Costco", "Food:Groceries", -rng.cents(40.0, 90.0));
        b.add("Casey", day(m, 19), rng.pick(&["Sushi Bar", "Pizza Place"]), "Food:Restaurants", -rng.cents(15.0, 40.0));
        b.add("Casey", day(m, 12), "Internet (Casey's share)", "Bills:Internet", 3_250);
        // Sam, the kids' other parent: activities split between both.
        b.add("Sam", day(m, 14), rng.pick(&["Swimming lessons", "Soccer club", "School trip"]), "Kids:Activities", rng.cents(-40.0, 60.0));
        // Savings.
        b.transfer("Chequing", "Savings", day(m, 16), 60_000);
        b.transfer("Chequing", "RRSP", day(m, 31), 25_000);
        b.transfer("Chequing", "RESP", day(m, 20), 20_000);
        if m.month % 3 == 0 {
            b.transfer("Savings", "TFSA", day(m, 20), 50_000);
        }
        b.add("TFSA", day(m, 28), "Market growth", "Investment growth", rng.cents(-60.0, 140.0));
        b.add("RRSP", day(m, 28), "Market growth", "Investment growth", rng.cents(-80.0, 180.0));
        b.add("RESP", day(m, 28), "Market growth", "Investment growth", rng.cents(-20.0, 60.0));
        m = m.add(1);
    }
    // A trip to the coast, labelled in `load`.
    let trip = today - Days::new(110);
    for (days, payee, category, cents) in TRIP {
        b.add("Visa", trip + Days::new(days), payee, category, cents);
    }
    // Casey settles up on the 1st: whatever the shared account says.
    let mut m = first.add(1);
    while day(m, 1) <= today {
        let owed = b.balance("Casey", day(m, 1) - Days::new(1));
        if owed > 0 {
            b.transfer("Casey", "Chequing", day(m, 1), owed);
        } else if owed < 0 {
            b.transfer("Chequing", "Casey", day(m, 1), -owed);
        }
        m = m.add(1);
    }
    // The card is paid in full on the 25th: what was charged from the 21st to the 20th before.
    let mut m = first.add(1);
    while day(m, 25) <= today {
        let (from, to) = (day(m.add(-1), 21), day(m, 20));
        let owed: i64 = -b
            .rows
            .iter()
            .filter(|t| t.account == "Visa" && t.category != "Transfer" && t.payee != "Starting Balance")
            .filter(|t| NaiveDate::parse_from_str(&t.date, "%Y-%m-%d").is_ok_and(|d| d >= from && d <= to))
            .map(|t| t.amount_cents)
            .sum::<i64>();
        if owed > 0 {
            b.transfer("Chequing", "Visa", day(m, 25), owed);
        }
        m = m.add(1);
    }
    let last = today.format("%Y-%m-%d").to_string();
    b.rows.retain(|t| t.date <= last);
    b.rows
}

/// The coast trip: (days after it starts, payee, category, amount).
const TRIP: [(u64, &str, &str, i64); 5] = [
    (0, "SkyHigh Air", "Travel:Flights", -128_400),
    (2, "Harbour Hotel", "Travel:Lodging", -61_200),
    (3, "Harbour Fish Shack", "Food:Restaurants", -8_650),
    (4, "City Cab", "Transportation:Taxi", -3_420),
    (5, "Harbour Hotel", "Travel:Lodging", -30_600),
];

/// Fills `db` with the demo household: transactions, budget, bills, groups and settings.
pub fn load(db: &mut Db, today: NaiveDate) -> Result<()> {
    db.replace_source("demo", &household(today))?;
    // Groups exist once their categories do; this sets their order on the Budget page.
    for (i, g) in ["Housing", "Food", "Bills", "Transportation", "Health", "Kids", "Entertainment", "Purchases"].into_iter().enumerate() {
        db.move_group(g, i)?;
    }
    // Categories in a sensible order within their groups.
    let order: Vec<String> = [
        "Housing:Mortgage", "Housing:Utilities", "Housing:Tenant Insurance",
        "Food:Groceries", "Food:Restaurants",
        "Bills:Internet", "Bills:Phone", "Bills:Streaming", "Bills:Life Insurance",
        "Transportation:Gas", "Transportation:Transit",
        "Health:Pharmacy", "Health:Dentist",
        "Kids:Activities",
        "Entertainment:Outings",
        "Purchases:Household", "Purchases:Clothing", "Purchases:Gifts",
    ]
    .map(String::from)
    .into();
    db.set_order(&order)?;
    db.pair_transfers()?;
    for (name, kind) in [
        ("Income", Kind::Income),
        ("Housing:Mortgage", Kind::Fixed),
        ("Housing:Tenant Insurance", Kind::Fixed),
        ("Bills:Internet", Kind::Fixed),
        ("Bills:Phone", Kind::Fixed),
        ("Bills:Streaming", Kind::Fixed),
        ("Bills:Life Insurance", Kind::Fixed),
        ("Transportation:Transit", Kind::Fixed),
        ("Investment growth", Kind::Off),
    ] {
        db.set_budget_kind(name, kind)?;
    }
    for name in ["Housing:Utilities", "Food:Groceries", "Food:Restaurants", "Transportation:Gas", "Health:Pharmacy", "Entertainment:Outings", "Purchases:Household", "Purchases:Clothing", "Purchases:Gifts", "Kids:Activities"] {
        db.set_budget_kind(name, Kind::Variable)?;
    }
    let ids: HashMap<String, i64> = db.categories()?.into_iter().map(|c| (c.name, c.id)).collect();
    let id = |n: &str| ids.get(n).copied().with_context(|| format!("no category {n}"));
    // A plan for each month of the past year and the rest of this one; last month is left
    // unplanned (to fill from averages), and so is the dentist.
    let mut plans = Vec::new();
    let now = Month::of(today);
    let mut m = now.add(-13);
    while m <= Month::new(now.year, 12) {
        if m != now.add(-1) {
            for (name, dollars) in [
                ("Income", 5_300.0),
                ("Housing:Mortgage", -1_850.0),
                ("Housing:Utilities", -120.0),
                ("Housing:Tenant Insurance", -28.0),
                ("Bills:Internet", -65.0),
                ("Bills:Phone", -45.0),
                ("Bills:Streaming", -28.0),
                ("Bills:Life Insurance", -45.0),
                ("Transportation:Transit", -50.0),
                ("Food:Groceries", -650.0),
                ("Food:Restaurants", -250.0),
                ("Transportation:Gas", -220.0),
                ("Health:Pharmacy", -40.0),
                ("Kids:Activities", -30.0),
                ("Entertainment:Outings", -100.0),
                ("Purchases:Household", -120.0),
                ("Purchases:Clothing", -80.0),
                ("Purchases:Gifts", if m.month == 12 { -450.0 } else { -40.0 }),
            ] {
                plans.push((m, id(name)?, (dollars * 100.0) as i64));
            }
        }
        m = m.add(1);
    }
    db.set_plans(&plans)?;
    // Gifts are budgeted for the year as a whole (each year starts from its months' plans), and
    // expected in December.
    db.set_yearly(id("Purchases:Gifts")?, true, now)?;
    // The trip's rows carry a label, and its anniversary dinner one of its own.
    let start = (today - Days::new(110)).format("%Y-%m-%d").to_string();
    let trip: Vec<Tx> = db
        .all_transactions()?
        .into_iter()
        .filter(|t| t.date >= start && TRIP.iter().any(|(_, p, _, c)| *p == t.payee && *c == t.amount_cents))
        .collect();
    let coast = db.add_label("Coast trip")?;
    db.set_label(&trip.iter().map(|t| t.id.clone()).collect::<Vec<_>>(), coast, true)?;
    let dinner = db.add_label("Anniversary dinner")?;
    db.set_label(&trip.iter().filter(|t| t.payee == "Harbour Fish Shack").map(|t| t.id.clone()).collect::<Vec<_>>(), dinner, true)?;
    db.set_plan(Month::new(now.year, 12), id("Purchases:Gifts")?, -45_000)?;
    db.set_note(now, 0, "A birthday dinner pushed restaurants over; hydro is up with the cold.")?;
    db.set_note(now, id("Food:Restaurants")?, "Birthday dinner with friends.")?;
    // Bills for the Cashflow page and the budget.
    let bill = |name: &str, account: &str, category: &str, cents: i64, start: NaiveDate, matcher: &str| NewBill {
        name: name.into(),
        account: account.into(),
        category: category.into(),
        amount_cents: cents,
        every: Every::Month,
        interval: 1,
        start,
        until: None,
        matcher: matcher.into(),
        settles: String::new(),
        window_days: None,
        card: String::new(),
        closing_day: None,
    };
    let from = now.add(-3);
    for b in [
        bill("Paycheque (mid-month)", "Chequing", "Income", 265_000, day(from, 15), "Acme"),
        bill("Paycheque (month end)", "Chequing", "Income", 265_000, day(from, 31), "Acme"),
        bill("Mortgage", "Chequing", "Housing:Mortgage", -185_000, day(from, 1), "Maple Bank"),
        bill("Hydro", "Chequing", "Housing:Utilities", -12_000, day(from, 8), "Hydro"),
        bill("Transit pass", "Chequing", "Transportation:Transit", -5_000, day(from, 3), "Metro"),
        bill("Life insurance", "Chequing", "Bills:Life Insurance", -4_500, day(from, 4), "Life Co"),
        bill("Internet", "Visa", "Bills:Internet", -6_500, day(from, 12), "FastNet"),
        bill("Phone", "Visa", "Bills:Phone", -4_500, day(from, 20), "Mobile Co"),
        bill("StreamFlix", "Visa", "Bills:Streaming", -1_699, day(from, 5), "StreamFlix"),
        bill("Internet (Casey's share)", "Casey", "Bills:Internet", 3_250, day(from, 12), "Internet"),
        NewBill { card: "Visa".into(), closing_day: Some(20), ..bill("Visa payment", "Chequing", "Transfer", 0, day(from, 25), "Transfer to Visa") },
        NewBill { settles: "Casey".into(), window_days: Some(6), ..bill("Casey settle-up", "Chequing", "", 2_000, day(from, 1), "") },
    ] {
        db.save_bill(None, &b)?;
    }
    db.set_shared_categories("Casey", &[(id("Food:Groceries")?, None), (id("Food:Restaurants")?, None)])?;
    for (account, group) in [("TFSA", WorthGroup::Investments), ("RRSP", WorthGroup::Investments), ("RESP", WorthGroup::Resp)] {
        db.set_worth_group(account, group)?;
    }
    db.set_min_balance("Chequing", Some(100_000))?;
    let old = db.accounts()?.into_iter().find(|a| a.name == "Old Visa").context("no Old Visa")?;
    db.set_account_archived(old.id, true)?;
    Ok(())
}

/// A fresh demo database in `dir`, as of today.
pub fn create(dir: &Path) -> Result<std::path::PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("demo.db");
    let _ = std::fs::remove_file(&path);
    load(&mut Db::open(&path)?, Local::now().date_naive())?;
    Ok(path)
}

pub fn run(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let root = std::env::temp_dir().join(format!("ledgerly-demo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let db_path = create(&root)?;

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    window.set_size(PhysicalSize::new(1440, 900));
    slint::platform::set_platform(Box::new(Headless { window: window.clone(), start: Instant::now() })).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let (app, _state) = build(&db_path, &root.join("attachments"))?;
    app.set_theme_override(2);
    app.show()?;
    let settle = || -> Result<()> {
        // An event lets change handlers run, as the event loop would (the chart's size).
        window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(2000.0, 2000.0) });
        render(&window, None)?;
        Ok(())
    };
    for (page, name) in [(4, "budget"), (0, "register"), (6, "cashflow"), (8, "reports")] {
        app.set_page(page);
        app.invoke_page_shown(page);
        settle()?;
        if page == 4 {
            app.global::<BudgetUi>().set_detail_open(false);
        }
        if page == 8 {
            app.global::<ReportsUi>().invoke_range_changed(0);
            settle()?;
        }
        let path = dir.join(format!("demo-{name}.png"));
        render(&window, Some(&path))?;
        println!("{}", path.display());
    }
    // Reports → Labels on the coast trip.
    app.global::<ReportsUi>().set_report(1);
    let labels = app.global::<LabelsUi>();
    labels.invoke_shown();
    if let Some(first) = slint::Model::row_data(&labels.get_lines(), 0) {
        labels.invoke_select(first.id);
    }
    settle()?;
    let path = dir.join("demo-labels.png");
    render(&window, Some(&path))?;
    println!("{}", path.display());
    drop(app);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
