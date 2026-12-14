//! Budget: a plan per category per month, kept as entered. Nothing is zeroed when a month ends;
//! the year forecast is computed instead (actual for months that are over, the plan for the
//! rest). Notes explain a month or one category in a month. Bills are scheduled items that feed
//! the plan, show what is still due, and are matched to imported transactions.
//!
//! A category can instead be budgeted for the year as a whole (repairs, travel, gifts): one amount
//! per year and no monthly plans. Its months show only what was spent, and its year forecast is
//! the bigger of the year's amount and what was spent so far, so the amount counts as still to be
//! spent until it is used up or the year ends.
//!
//! Amounts are signed like transactions: an expense plan is negative, an income plan positive.
//! A line's balance is actual − plan (+ carry-over), so positive is good for both.

use crate::db::{Db, Tx, is_non_budget};
use anyhow::{Context, Result, bail, ensure};
use chrono::{Datelike, Days, NaiveDate};
use rusqlite::{OptionalExtension, params};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Month {
    pub year: i32,
    /// 1–12.
    pub month: u32,
}

impl Month {
    pub fn new(year: i32, month: u32) -> Self {
        assert!((1..=12).contains(&month), "month {month}");
        Self { year, month }
    }

    pub fn of(d: NaiveDate) -> Self {
        Self::new(d.year(), d.month())
    }

    pub fn today() -> Self {
        Self::of(chrono::Local::now().date_naive())
    }

    /// "2026-11".
    pub fn parse(s: &str) -> Option<Self> {
        let (y, m) = s.trim().split_once('-')?;
        let (y, m) = (y.parse().ok()?, m.get(..2).unwrap_or(m).parse().ok()?);
        (1..=12).contains(&m).then(|| Self::new(y, m))
    }

    pub fn add(self, n: i32) -> Self {
        let i = self.year * 12 + self.month as i32 - 1 + n;
        Self::new(i.div_euclid(12), (i.rem_euclid(12) + 1) as u32)
    }

    pub fn first_day(self) -> NaiveDate {
        NaiveDate::from_ymd_opt(self.year, self.month, 1).expect("valid month")
    }

    pub fn last_day(self) -> NaiveDate {
        self.add(1).first_day().pred_opt().expect("not the first day ever")
    }

    /// "November 2026".
    pub fn label(self) -> String {
        self.first_day().format("%B %Y").to_string()
    }

    /// "Nov".
    pub fn short(self) -> String {
        self.first_day().format("%b").to_string()
    }
}

impl fmt::Display for Month {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}", self.year, self.month)
    }
}

/// How a category takes part in the budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Income,
    Fixed,
    Variable,
    /// An expense not marked fixed or variable.
    Expense,
    /// Left out: Transfer, Split, Equity, or set by the user (e.g. investment growth).
    Off,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Income => "income",
            Kind::Fixed => "fixed",
            Kind::Variable => "variable",
            Kind::Expense => "expense",
            Kind::Off => "off",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_lowercase().as_str() {
            "income" => Kind::Income,
            "fixed" => Kind::Fixed,
            "variable" => Kind::Variable,
            "expense" | "" => Kind::Expense,
            "off" => Kind::Off,
            _ => return None,
        })
    }

    pub fn is_expense(self) -> bool {
        matches!(self, Kind::Fixed | Kind::Variable | Kind::Expense)
    }
}

/// The kind of a category: built-in rules first, then what the user stored, then the name.
pub fn kind_of(name: &str, stored: &str) -> Kind {
    if is_non_budget(name) {
        return Kind::Off;
    }
    // Income is always money in, whatever was stored.
    if name.eq_ignore_ascii_case(crate::db::INCOME) {
        return Kind::Income;
    }
    match Kind::parse(stored) {
        Some(k) if !stored.trim().is_empty() => k,
        _ if name.eq_ignore_ascii_case("Income") || name.to_lowercase().starts_with("income:") => Kind::Income,
        _ => Kind::Expense,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetCategory {
    pub id: i64,
    pub name: String,
    pub archived: bool,
    pub kind: Kind,
    /// Unspent (or overspent) money carries into the next month.
    pub rollover: bool,
    /// Budgeted for the year as a whole instead of month by month.
    pub yearly: bool,
    pub tx_count: i64,
    pub last_date: Option<String>,
}

/// Category id used for transactions without a category.
pub const UNCATEGORISED: i64 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Every {
    Week,
    Month,
    Year,
}

impl Every {
    pub fn as_str(self) -> &'static str {
        match self {
            Every::Week => "week",
            Every::Month => "month",
            Every::Year => "year",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_lowercase().as_str() {
            "week" | "weekly" => Every::Week,
            "month" | "monthly" => Every::Month,
            "year" | "yearly" => Every::Year,
            _ => return None,
        })
    }
}

/// A scheduled payment or deposit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bill {
    pub id: i64,
    pub name: String,
    /// Empty when any account will do.
    pub account: String,
    /// Empty when uncategorised.
    pub category: String,
    pub category_id: Option<i64>,
    /// Signed: negative for a bill, positive for a paycheque.
    pub amount_cents: i64,
    pub every: Every,
    /// Every `interval` weeks, months or years.
    pub interval: u32,
    /// The first occurrence; monthly bills fall on its day of the month (the last day when the
    /// month is shorter), so a bill starting on the 31st falls on every month's last day.
    pub start: NaiveDate,
    pub until: Option<NaiveDate>,
    /// Text the bank payee or memo contains ("HYDRO"); empty matches by category and amount.
    pub matcher: String,
    /// A settle-up: pays out the balance of this shared account (e.g. a Splitwise account);
    /// its amount is estimated (see cashflow::estimate_settle). Empty for a fixed bill.
    pub settles: String,
    pub settles_id: Option<i64>,
    /// How many days from its date a payment may land and still count; None: the default for
    /// its schedule.
    pub window_days: Option<u32>,
    /// A card payment: pays this card's statement (see cashflow::estimate_statement); empty
    /// otherwise.
    pub card: String,
    pub card_id: Option<i64>,
    /// The day of the month the card's statement closes.
    pub closing_day: Option<u32>,
    /// Amounts set by hand for single dates, in place of the usual one (or the estimate);
    /// 0: nothing to pay that time.
    pub amounts: BTreeMap<NaiveDate, i64>,
}

pub(crate) fn clamp_day(year: i32, month: u32, day: u32) -> NaiveDate {
    let m = Month::new(year, month);
    NaiveDate::from_ymd_opt(year, month, day).unwrap_or_else(|| m.last_day())
}

fn ordinal(n: u32) -> String {
    let suffix = match (n % 10, n % 100) {
        (1, 11) | (2, 12) | (3, 13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

impl Bill {
    /// What it comes to on `due`: the amount set by hand for that date, or the usual one.
    pub fn amount_on(&self, due: NaiveDate) -> i64 {
        self.amounts.get(&due).copied().unwrap_or(self.amount_cents)
    }

    /// Dates it falls on between `from` and `to`, both included.
    pub fn occurrences(&self, from: NaiveDate, to: NaiveDate) -> Vec<NaiveDate> {
        let to = self.until.map_or(to, |u| u.min(to));
        let mut out = Vec::new();
        let n = self.interval.max(1);
        match self.every {
            Every::Week => {
                let step = 7 * u64::from(n);
                let mut d = self.start;
                if d < from {
                    let behind = (from - d).num_days() as u64;
                    d = d + Days::new(behind.div_ceil(step) * step);
                }
                while d <= to {
                    out.push(d);
                    d = d + Days::new(step);
                }
            }
            Every::Month | Every::Year => {
                let n = if self.every == Every::Year { 12 * n } else { n };
                let first = Month::of(self.start);
                let mut k = 0;
                if Month::of(from) > first {
                    let gap = (Month::of(from).year - first.year) * 12 + Month::of(from).month as i32 - first.month as i32;
                    k = (gap.max(0) as u32 / n) * n;
                }
                loop {
                    let m = first.add(k as i32);
                    let d = clamp_day(m.year, m.month, self.start.day());
                    if d > to {
                        break;
                    }
                    if d >= from && d >= self.start {
                        out.push(d);
                    }
                    k += n;
                }
            }
        }
        out
    }

    /// "Monthly on the 1st", "Every 2 weeks (Fridays)", "Yearly on 15 Mar".
    pub fn describe(&self) -> String {
        let n = self.interval.max(1);
        match self.every {
            Every::Month => {
                let day = if self.start.day() >= 31 { "last day".to_string() } else { ordinal(self.start.day()) };
                if n == 1 { format!("Monthly on the {day}") } else { format!("Every {n} months on the {day}") }
            }
            Every::Week => {
                let weekday = self.start.format("%As");
                if n == 1 { format!("Weekly ({weekday})") } else { format!("Every {n} weeks ({weekday})") }
            }
            Every::Year => {
                let on = self.start.format("%-d %b");
                if n == 1 { format!("Yearly on {on}") } else { format!("Every {n} years on {on}") }
            }
        }
    }

    /// How far from its date a payment may land and still count, in days.
    /// How far from its date a payment may land and still count, in days.
    pub fn window(&self) -> i64 {
        if let Some(w) = self.window_days {
            return i64::from(w);
        }
        match self.every {
            Every::Week => 2,
            Every::Month => 6,
            Every::Year => 10,
        }
    }

    pub fn is_settle_up(&self) -> bool {
        !self.settles.is_empty()
    }

    pub fn is_card(&self) -> bool {
        !self.card.is_empty()
    }

    /// Whether `tx` could be its payment of `amount` (the amount of the date it is matched to).
    fn matches(&self, tx: &Tx, amount: i64) -> bool {
        // A settle-up is paid when the shared account records a payment (a Transfer), whatever
        // the bank shows and whoever sent it.
        if self.is_settle_up() {
            return tx.account.eq_ignore_ascii_case(&self.settles) && tx.category.eq_ignore_ascii_case(crate::db::TRANSFER);
        }
        if !self.account.is_empty() && !tx.account.eq_ignore_ascii_case(&self.account) {
            return false;
        }
        if amount != 0 && tx.amount_cents.signum() != amount.signum() {
            return false;
        }
        if !self.matcher.trim().is_empty() {
            // Filed under another category, it is something else sent to the same payee (an
            // e-transfer to the same person); one without a category may still be it.
            let filed = |c: Option<i64>| c.filter(|&id| id != UNCATEGORISED);
            if let (Some(mine), Some(its)) = (filed(self.category_id), filed(tx.category_id))
                && mine != its
            {
                return false;
            }
            let m = self.matcher.trim().to_lowercase();
            return tx.payee.to_lowercase().contains(&m) || tx.memo.to_lowercase().contains(&m);
        }
        let same_category = self.category_id.is_some() && tx.category_id == self.category_id;
        let close = (tx.amount_cents - amount).abs() * 100 <= amount.abs() * 15;
        same_category && close
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Paid { tx_id: String, date: NaiveDate, amount_cents: i64 },
    /// Today or later, or at most three days late.
    Upcoming,
    Late,
    /// Its amount for this date was set to 0 by hand: nothing to pay, nothing to wait for.
    NothingDue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    /// Index into the bills slice.
    pub bill: usize,
    pub date: NaiveDate,
    pub status: Status,
}

/// Every occurrence of `bills` between `from` and `to`, each matched to at most one transaction
/// (the closest in date), each transaction used once.
pub fn match_bills(bills: &[Bill], txs: &[Tx], from: NaiveDate, to: NaiveDate, today: NaiveDate) -> Vec<Due> {
    let mut used: HashSet<&str> = HashSet::new();
    let mut out: Vec<Due> = bills
        .iter()
        .enumerate()
        .flat_map(|(i, b)| b.occurrences(from, to).into_iter().map(move |d| Due { bill: i, date: d, status: Status::Upcoming }))
        .collect();
    out.sort_by_key(|d| (d.date, d.bill));
    for due in &mut out {
        let bill = &bills[due.bill];
        if bill.amounts.get(&due.date) == Some(&0) {
            due.status = Status::NothingDue;
            continue;
        }
        let amount = bill.amount_on(due.date);
        let w = bill.window();
        let best = txs
            .iter()
            .filter(|t| !used.contains(t.id.as_str()) && bill.matches(t, amount))
            .filter_map(|t| {
                let d = NaiveDate::parse_from_str(&t.date, "%Y-%m-%d").ok()?;
                let gap = (d - due.date).num_days().abs();
                (gap <= w).then_some((gap, d, t))
            })
            .min_by_key(|(gap, d, _)| (*gap, *d));
        due.status = match best {
            Some((_, d, t)) => {
                used.insert(t.id.as_str());
                Status::Paid { tx_id: t.id.clone(), date: d, amount_cents: t.amount_cents }
            }
            None if (today - due.date).num_days() > 3 => Status::Late,
            None => Status::Upcoming,
        };
    }
    out
}

/// Where a suggested plan comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fill {
    LastMonth,
    /// The same month a year earlier: its plan, or what was spent when there was none.
    LastYear,
    Average3,
    Average12,
    Bills,
}

/// Everything the budget screens need, read once.
#[derive(Debug, Default, Clone)]
pub struct BudgetData {
    pub categories: Vec<BudgetCategory>,
    /// Monthly plans: the projection of a monthly category, the months a yearly one is expected in.
    pub plans: HashMap<(Month, i64), i64>,
    /// Year budgets: a yearly category's amount, or a monthly one's target for the year. Fixed
    /// once set: changing the months moves the forecast, not the budget.
    pub year_plans: HashMap<(i32, i64), i64>,
    /// Sum of transactions per month and category; Off categories are left out.
    pub actuals: HashMap<(Month, i64), i64>,
    /// Category 0 holds the note for the whole month.
    pub notes: HashMap<(Month, i64), String>,
    pub bills: Vec<Bill>,
    pub ordering: crate::order::Ordering,
    /// Labels whose transactions are left out of `actuals`, by name.
    pub excluded: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub category_id: i64,
    pub name: String,
    pub kind: Kind,
    pub archived: bool,
    pub rollover: bool,
    /// Budgeted for the year: `plan` is what is expected this month, if anything.
    pub yearly: bool,
    pub plan: i64,
    pub actual: i64,
    /// Balance carried in from earlier months (rollover categories only).
    pub carry: i64,
    pub note: String,
    /// What this month's bills in this category add up to.
    pub bills: i64,
}

impl Line {
    /// Positive: under budget (expense) or more came in than planned (income).
    pub fn balance(&self) -> i64 {
        self.actual - self.plan + self.carry
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Totals {
    pub income_plan: i64,
    pub income_actual: i64,
    pub expense_plan: i64,
    pub expense_actual: i64,
    pub fixed_plan: i64,
    pub fixed_actual: i64,
    pub variable_plan: i64,
    pub variable_actual: i64,
    /// Spending in categories without a plan this month.
    pub unplanned: i64,
}

impl Totals {
    pub fn add(&mut self, l: &Line) {
        match l.kind {
            Kind::Income => {
                self.income_plan += l.plan;
                self.income_actual += l.actual;
            }
            Kind::Off => {}
            k => {
                self.expense_plan += l.plan;
                self.expense_actual += l.actual;
                if k == Kind::Fixed {
                    self.fixed_plan += l.plan;
                    self.fixed_actual += l.actual;
                }
                if k == Kind::Variable {
                    self.variable_plan += l.plan;
                    self.variable_actual += l.actual;
                }
                if l.plan == 0 && !l.yearly {
                    self.unplanned += l.actual;
                }
            }
        }
    }

    pub fn net_plan(&self) -> i64 {
        self.income_plan + self.expense_plan
    }

    pub fn net_actual(&self) -> i64 {
        self.income_actual + self.expense_actual
    }
}

fn round_dollars(cents: i64) -> i64 {
    ((cents as f64 / 100.0).round() as i64) * 100
}

/// One category's year, signed like transactions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct YearFigures {
    /// The year's budget: the amount set for the year, else (a monthly category without one)
    /// the months' plans, a month that is over and had no plan at all counting what was spent.
    pub plan: i64,
    /// What came in or went out so far.
    pub actual: i64,
    /// How the year should end (see `BudgetData::year_figures`).
    pub forecast: i64,
}

impl YearFigures {
    /// Positive: the year should end under budget (expense) or above it (income).
    pub fn balance(&self) -> i64 {
        self.forecast - self.plan
    }
}

/// A year's amount split over its twelve months: whole dollars each, December takes what is left.
pub fn spread_year(cents: i64) -> [i64; 12] {
    let each = cents / 12 / 100 * 100;
    let mut months = [each; 12];
    months[11] = cents - each * 11;
    months
}

impl BudgetData {
    fn category(&self, id: i64) -> Option<&BudgetCategory> {
        self.categories.iter().find(|c| c.id == id)
    }

    fn kind(&self, id: i64) -> Kind {
        if id == UNCATEGORISED { Kind::Expense } else { self.category(id).map_or(Kind::Off, |c| c.kind) }
    }

    pub fn plan(&self, m: Month, id: i64) -> i64 {
        self.plans.get(&(m, id)).copied().unwrap_or(0)
    }

    pub fn actual(&self, m: Month, id: i64) -> i64 {
        self.actuals.get(&(m, id)).copied().unwrap_or(0)
    }

    pub fn is_yearly(&self, id: i64) -> bool {
        self.category(id).is_some_and(|c| c.yearly)
    }

    /// The budget set for a category's year; 0 when none.
    pub fn year_plan(&self, year: i32, id: i64) -> i64 {
        self.year_plans.get(&(year, id)).copied().unwrap_or(0)
    }

    /// A category's monthly plans over a year added up.
    pub fn months_plan(&self, year: i32, id: i64) -> i64 {
        (1..=12).map(|i| self.plan(Month::new(year, i), id)).sum()
    }

    /// True for a month of this year that is over, in which a yearly category was expected and
    /// nothing was spent: the money still counts as to come, so it likely belongs in a later month.
    pub fn expected_unspent(&self, id: i64, m: Month, today: Month) -> bool {
        m < today && m.year == today.year && self.is_yearly(id) && self.plan(m, id) != 0 && self.actual(m, id) == 0
    }

    /// The next month from `today` on (within a year) that a yearly category is expected in.
    pub fn next_expected(&self, id: i64, today: Month) -> Option<(Month, i64)> {
        (0..12).map(|i| today.add(i)).map(|m| (m, self.plan(m, id))).find(|(_, v)| *v != 0)
    }

    /// What came in or went out in a category over a whole year.
    pub fn year_actual(&self, year: i32, id: i64) -> i64 {
        (1..=12).map(|i| self.actual(Month::new(year, i), id)).sum()
    }

    /// True when some category has a plan in the month.
    pub fn month_planned(&self, m: Month) -> bool {
        self.plans.keys().any(|(pm, _)| *pm == m)
    }

    /// A category's year seen from `today`: its budget, what happened so far, and how it should
    /// end. The forecast adds up the months' forecasts: what happened in months that are over, the
    /// plans (or expected amounts) for the months ahead. A yearly category's forecast is never
    /// below its amount until the year is over, as what was not spent yet is still to come. A
    /// year that is over with no amount set counts what was spent as its budget.
    pub fn year_figures(&self, id: i64, year: i32, today: Month) -> YearFigures {
        let months = (1..=12).map(|i| Month::new(year, i));
        let actual: i64 = months.clone().map(|m| self.actual(m, id)).sum();
        let ahead: i64 = months.clone().map(|m| self.forecast(id, m, today)).sum();
        let over = year < today.year;
        let target = self.year_plan(year, id);
        if self.is_yearly(id) {
            let plan = if target == 0 && over { actual } else { target };
            let forecast = if over || ahead.abs() > plan.abs() { ahead } else { plan };
            return YearFigures { plan, actual, forecast };
        }
        let plan = if target != 0 {
            target
        } else {
            months.map(|m| if m < today && !self.month_planned(m) { self.actual(m, id) } else { self.plan(m, id) }).sum()
        };
        YearFigures { plan, actual, forecast: ahead }
    }

    /// Categories that belong on the budget for `from..=to`: everything with a plan or money in
    /// that period, plus active ones used in the twelve months before (or never used: new ones).
    /// Income first, then in the user's order; Uncategorised last.
    pub fn visible(&self, from: Month, to: Month) -> Vec<i64> {
        let since = from.add(-12).first_day().format("%Y-%m-%d").to_string();
        let in_period = |id: i64| {
            let mut m = from;
            while m <= to {
                if self.plan(m, id) != 0 || self.actual(m, id) != 0 {
                    return true;
                }
                m = m.add(1);
            }
            (from.year..=to.year).any(|y| self.year_plan(y, id) != 0)
        };
        let mut ids: Vec<&BudgetCategory> = self
            .categories
            .iter()
            .filter(|c| c.kind != Kind::Off)
            .filter(|c| {
                in_period(c.id)
                    || (!c.archived && (c.tx_count == 0 || c.last_date.as_deref().is_some_and(|d| d >= since.as_str())))
            })
            .collect();
        ids.sort_by_cached_key(|c| (c.kind != Kind::Income, self.ordering.key(&c.name)));
        let mut out: Vec<i64> = ids.into_iter().map(|c| c.id).collect();
        if in_period(UNCATEGORISED) {
            out.push(UNCATEGORISED);
        }
        out
    }

    /// Balance carried into `m`: for a rollover category, every earlier month's actual − plan
    /// since its first plan.
    pub fn carry_in(&self, id: i64, m: Month) -> i64 {
        if !self.category(id).is_some_and(|c| c.rollover) {
            return 0;
        }
        let Some(first) = self.plans.keys().filter(|(pm, c)| *c == id && *pm < m).map(|(pm, _)| *pm).min() else { return 0 };
        let mut carry = 0;
        let mut k = first;
        while k < m {
            carry += self.actual(k, id) - self.plan(k, id);
            k = k.add(1);
        }
        carry
    }

    pub fn bills_in(&self, id: i64, m: Month) -> i64 {
        self.bills
            .iter()
            .filter(|b| b.category_id == Some(id))
            .map(|b| b.occurrences(m.first_day(), m.last_day()).into_iter().map(|d| b.amount_on(d)).sum::<i64>())
            .sum()
    }

    pub fn line(&self, id: i64, m: Month) -> Line {
        let c = self.category(id);
        Line {
            category_id: id,
            name: c.map_or_else(|| "Uncategorised".to_string(), |c| c.name.clone()),
            kind: self.kind(id),
            archived: c.is_some_and(|c| c.archived),
            rollover: c.is_some_and(|c| c.rollover),
            yearly: c.is_some_and(|c| c.yearly),
            plan: self.plan(m, id),
            actual: self.actual(m, id),
            carry: self.carry_in(id, m),
            note: self.notes.get(&(m, id)).cloned().unwrap_or_default(),
            bills: self.bills_in(id, m),
        }
    }

    pub fn month(&self, m: Month) -> (Vec<Line>, Totals) {
        let lines: Vec<Line> = self.visible(m, m).into_iter().map(|id| self.line(id, m)).collect();
        let mut t = Totals::default();
        lines.iter().for_each(|l| t.add(l));
        (lines, t)
    }

    pub fn month_note(&self, m: Month) -> String {
        self.notes.get(&(m, 0)).cloned().unwrap_or_default()
    }

    /// The best guess for month `m` seen from `today`: what happened for months that are over,
    /// the bigger of plan and actual for the current one, the plan after that.
    pub fn forecast(&self, id: i64, m: Month, today: Month) -> i64 {
        let (plan, actual) = (self.plan(m, id), self.actual(m, id));
        if m < today {
            actual
        } else if m == today {
            if actual.abs() > plan.abs() { actual } else { plan }
        } else {
            plan
        }
    }

    /// Totals for the year: (plan, actual to date, forecast), each summed in both the `plan` and
    /// the `actual` fields; see `year_figures`. A month that is over and had no plan at all counts
    /// what was spent as its plan, like the Sheet's Total Budgeted; so the year's plan stays
    /// comparable before budgeting started.
    pub fn year_totals(&self, year: i32, today: Month) -> (Totals, Totals, Totals) {
        let (mut plan, mut actual, mut forecast) = (Totals::default(), Totals::default(), Totals::default());
        for id in self.visible(Month::new(year, 1), Month::new(year, 12)) {
            let l = self.line(id, Month::new(year, 1));
            let f = self.year_figures(id, year, today);
            plan.add(&Line { plan: f.plan, actual: f.plan, ..l.clone() });
            actual.add(&Line { plan: f.actual, actual: f.actual, ..l.clone() });
            forecast.add(&Line { plan: f.forecast, actual: f.forecast, ..l });
        }
        (plan, actual, forecast)
    }

    /// A suggested plan for one category, or None when there is nothing to go on.
    pub fn suggest(&self, id: i64, m: Month, fill: Fill, today: Month) -> Option<i64> {
        let average = |n: i32| {
            let end = m.min(today);
            let sum: i64 = (1..=n).map(|i| self.actual(end.add(-i), id)).sum();
            round_dollars(sum / i64::from(n))
        };
        let v = match fill {
            Fill::LastMonth => self.plan(m.add(-1), id),
            Fill::LastYear => match self.plan(m.add(-12), id) {
                0 => self.actual(m.add(-12), id),
                p => p,
            },
            Fill::Average3 => average(3),
            Fill::Average12 => average(12),
            Fill::Bills => {
                if !self.bills.iter().any(|b| b.category_id == Some(id)) {
                    return None;
                }
                self.bills_in(id, m)
            }
        };
        (v != 0).then_some(v)
    }

    /// Plans for every visible monthly category of `m` that has none yet.
    pub fn fill_month(&self, m: Month, fill: Fill, today: Month) -> Vec<(Month, i64, i64)> {
        self.visible(m, m)
            .into_iter()
            .filter(|&id| id != UNCATEGORISED && !self.is_yearly(id) && self.plan(m, id) == 0)
            .filter_map(|id| Some((m, id, self.suggest(id, m, fill, today)?)))
            .collect()
    }

    /// Plans for a whole year, only where none exist: bills for categories that have them, else
    /// the same month's plan a year earlier, else the category's plan in the latest planned
    /// month before the year. A category left out of that month stays out. Averages over the
    /// last twelve months are used only when nothing was ever planned.
    pub fn plan_year(&self, year: i32, today: Month) -> Vec<(Month, i64, i64)> {
        let (first, last) = (Month::new(year, 1), Month::new(year, 12));
        let reference = self.plans.keys().map(|(m, _)| *m).filter(|m| *m < first).max();
        let mut out = Vec::new();
        for id in self.visible(first.add(-12), last) {
            if id == UNCATEGORISED || self.category(id).is_some_and(|c| c.archived || c.yearly) {
                continue;
            }
            let latest = reference.map(|r| self.plan(r, id)).filter(|v| *v != 0);
            for m in (1..=12).map(|i| Month::new(year, i)) {
                if self.plan(m, id) != 0 {
                    continue;
                }
                let v = self
                    .suggest(id, m, Fill::Bills, today)
                    .or_else(|| Some(self.plan(m.add(-12), id)).filter(|v| *v != 0))
                    .or(latest)
                    .or_else(|| if reference.is_none() { self.suggest(id, first, Fill::Average12, today) } else { None });
                if let Some(v) = v.filter(|v| *v != 0) {
                    out.push((m, id, v));
                }
            }
        }
        out
    }

    /// Amounts for the yearly categories that have none for `year`: the year before's amount,
    /// else what was spent the year before, in whole dollars.
    pub fn plan_year_amounts(&self, year: i32) -> Vec<(i64, i64)> {
        self.categories
            .iter()
            .filter(|c| c.yearly && !c.archived && c.kind != Kind::Off && self.year_plan(year, c.id) == 0)
            .filter_map(|c| {
                let v = match self.year_plan(year - 1, c.id) {
                    0 => round_dollars(self.year_actual(year - 1, c.id)),
                    v => v,
                };
                (v != 0).then_some((c.id, v))
            })
            .collect()
    }

    /// Year budgets for the monthly categories that have none for `year`: their months' plans
    /// added up, so the year's budget stays put when the months change later.
    pub fn plan_year_targets(&self, year: i32) -> Vec<(i64, i64)> {
        self.categories
            .iter()
            .filter(|c| !c.yearly && !c.archived && c.kind != Kind::Off && self.year_plan(year, c.id) == 0)
            .map(|c| (c.id, self.months_plan(year, c.id)))
            .filter(|(_, v)| *v != 0)
            .collect()
    }
}

/// A bill as entered: account and category by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBill {
    pub name: String,
    pub account: String,
    pub category: String,
    pub amount_cents: i64,
    pub every: Every,
    pub interval: u32,
    pub start: NaiveDate,
    pub until: Option<NaiveDate>,
    pub matcher: String,
    /// The shared account a settle-up pays out; empty for a fixed bill.
    pub settles: String,
    pub window_days: Option<u32>,
    /// The card whose statement it pays, and the day that statement closes.
    pub card: String,
    pub closing_day: Option<u32>,
}

fn date(s: &str) -> rusqlite::Result<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))
}

impl Db {
    pub fn budget_categories(&self) -> Result<Vec<BudgetCategory>> {
        let mut stmt = self.conn.prepare(
            "SELECT c.id, c.name, c.archived, c.budget_kind, c.rollover, COUNT(t.id), MAX(t.date), c.yearly
             FROM categories c LEFT JOIN transactions t ON t.category_id = c.id
             GROUP BY c.id ORDER BY c.name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |r| {
            let name: String = r.get(1)?;
            let stored: String = r.get(3)?;
            Ok(BudgetCategory {
                id: r.get(0)?,
                kind: kind_of(&name, &stored),
                name,
                archived: r.get(2)?,
                rollover: r.get(4)?,
                yearly: r.get(7)?,
                tx_count: r.get(5)?,
                last_date: r.get(6)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    fn find_category(&self, name: &str) -> Result<i64> {
        let name = name.trim();
        self.conn
            .query_row("SELECT id FROM categories WHERE name = ?1", params![name], |r| r.get(0))
            .optional()?
            .or(self.conn.query_row("SELECT category_id FROM category_aliases WHERE name = ?1", params![name], |r| r.get(0)).optional()?)
            .with_context(|| format!("category \"{name}\" not found"))
    }

    pub(crate) fn find_account(&self, name: &str) -> Result<i64> {
        let name = name.trim();
        self.conn
            .query_row("SELECT id FROM accounts WHERE name = ?1", params![name], |r| r.get(0))
            .optional()?
            .or(self.conn.query_row("SELECT account_id FROM account_aliases WHERE name = ?1", params![name], |r| r.get(0)).optional()?)
            .with_context(|| format!("account \"{name}\" not found"))
    }

    pub fn set_budget_kind(&self, category: &str, kind: Kind) -> Result<()> {
        let id = self.find_category(category)?;
        let name: String = self.conn.query_row("SELECT name FROM categories WHERE id = ?1", params![id], |r| r.get(0))?;
        ensure!(!is_non_budget(&name) || kind == Kind::Off, "\"{name}\" is never part of the budget");
        self.conn.execute("UPDATE categories SET budget_kind = ?2 WHERE id = ?1", params![id, kind.as_str()])?;
        Ok(())
    }

    pub fn set_rollover(&self, id: i64, on: bool) -> Result<()> {
        ensure!(!on || !self.is_yearly(id)?, "a category budgeted for the year does not carry money from month to month");
        let n = self.conn.execute("UPDATE categories SET rollover = ?2 WHERE id = ?1", params![id, on])?;
        ensure!(n == 1, "category {id} not found");
        Ok(())
    }

    fn is_yearly(&self, id: i64) -> Result<bool> {
        self.conn
            .query_row("SELECT yearly FROM categories WHERE id = ?1", params![id], |r| r.get(0))
            .optional()?
            .with_context(|| format!("category {id} not found"))
    }

    /// Budgets a category for the year as a whole (`on`) or month by month. Going yearly, a year
    /// with monthly plans and no budget gets their sum as its budget, and the plans from
    /// `today`'s year on are cleared: its months then hold only what is expected in them. Going
    /// back, a year from `today`'s on with a budget and empty months is spread over them.
    /// Rollover goes off.
    pub fn set_yearly(&mut self, id: i64, on: bool, today: Month) -> Result<()> {
        let first = Month::new(today.year, 1).to_string();
        let t = self.conn.transaction()?;
        let n = t.execute("UPDATE categories SET yearly = ?2, rollover = CASE WHEN ?2 THEN 0 ELSE rollover END WHERE id = ?1", params![id, on])?;
        ensure!(n == 1, "category {id} not found");
        let mut spread = Vec::new();
        if on {
            t.execute(
                "INSERT INTO year_plans (year, category_id, cents)
                 SELECT CAST(substr(month, 1, 4) AS INTEGER), category_id, SUM(cents) FROM budget_plans
                 WHERE category_id = ?1 GROUP BY 1 HAVING SUM(cents) != 0
                 ON CONFLICT (year, category_id) DO NOTHING",
                params![id],
            )?;
            t.execute("DELETE FROM budget_plans WHERE category_id = ?1 AND month >= ?2", params![id, first])?;
        } else {
            let mut stmt = t.prepare(
                "SELECT year, cents FROM year_plans y WHERE category_id = ?1 AND year >= ?2
                 AND NOT EXISTS (SELECT 1 FROM budget_plans p WHERE p.category_id = y.category_id AND substr(p.month, 1, 4) = CAST(y.year AS TEXT))",
            )?;
            spread = stmt.query_map(params![id, today.year], |r| Ok((r.get::<_, i32>(0)?, r.get::<_, i64>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        }
        t.commit()?;
        for (year, cents) in spread {
            self.set_year_spread(year, id, cents)?;
        }
        Ok(())
    }

    /// Sets a category's budget for a year (0 clears it). A monthly category with no plans in
    /// that year also gets it spread over its months as a first projection: true then.
    pub fn set_year_budget(&mut self, year: i32, category_id: i64, cents: i64) -> Result<bool> {
        self.set_year_plan(year, category_id, cents)?;
        if cents == 0 || self.is_yearly(category_id)? {
            return Ok(false);
        }
        let planned: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM budget_plans WHERE category_id = ?1 AND substr(month, 1, 4) = ?2)",
            params![category_id, year.to_string()],
            |r| r.get(0),
        )?;
        if planned {
            return Ok(false);
        }
        self.set_year_spread(year, category_id, cents)?;
        Ok(true)
    }

    /// Sets (or with 0 clears) a category's budget for one year.
    pub fn set_year_plan(&self, year: i32, category_id: i64, cents: i64) -> Result<()> {
        ensure!(category_id != UNCATEGORISED, "pick a category to plan for");
        if cents == 0 {
            self.conn.execute("DELETE FROM year_plans WHERE year = ?1 AND category_id = ?2", params![year, category_id])?;
        } else {
            self.conn.execute(
                "INSERT INTO year_plans (year, category_id, cents) VALUES (?1, ?2, ?3)
                 ON CONFLICT (year, category_id) DO UPDATE SET cents = excluded.cents",
                params![year, category_id, cents],
            )?;
        }
        Ok(())
    }

    /// Writes many yearly amounts in one transaction.
    pub fn set_year_plans(&mut self, year: i32, amounts: &[(i64, i64)]) -> Result<()> {
        let t = self.conn.transaction()?;
        for (id, cents) in amounts {
            t.execute(
                "INSERT INTO year_plans (year, category_id, cents) VALUES (?1, ?2, ?3)
                 ON CONFLICT (year, category_id) DO UPDATE SET cents = excluded.cents",
                params![year, id, cents],
            )?;
        }
        t.commit()?;
        Ok(())
    }

    /// A monthly category's amount for a whole year, split over its months (see `spread_year`);
    /// 0 clears the year's plans.
    pub fn set_year_spread(&mut self, year: i32, category_id: i64, cents: i64) -> Result<()> {
        ensure!(category_id != UNCATEGORISED, "pick a category to plan for");
        ensure!(!self.is_yearly(category_id)?, "this category is budgeted for the year as a whole");
        let t = self.conn.transaction()?;
        for (i, v) in spread_year(cents).into_iter().enumerate() {
            let m = Month::new(year, i as u32 + 1).to_string();
            if v == 0 {
                t.execute("DELETE FROM budget_plans WHERE month = ?1 AND category_id = ?2", params![m, category_id])?;
            } else {
                t.execute(
                    "INSERT INTO budget_plans (month, category_id, cents) VALUES (?1, ?2, ?3)
                     ON CONFLICT (month, category_id) DO UPDATE SET cents = excluded.cents",
                    params![m, category_id, v],
                )?;
            }
        }
        t.commit()?;
        Ok(())
    }

    /// Sets (or with 0 clears) the plan of one category for one month.
    pub fn set_plan(&self, m: Month, category_id: i64, cents: i64) -> Result<()> {
        ensure!(category_id != UNCATEGORISED, "pick a category to plan for");
        if cents == 0 {
            self.conn.execute("DELETE FROM budget_plans WHERE month = ?1 AND category_id = ?2", params![m.to_string(), category_id])?;
        } else {
            self.conn.execute(
                "INSERT INTO budget_plans (month, category_id, cents) VALUES (?1, ?2, ?3)
                 ON CONFLICT (month, category_id) DO UPDATE SET cents = excluded.cents",
                params![m.to_string(), category_id, cents],
            )?;
        }
        Ok(())
    }

    /// Writes many plans in one transaction.
    pub fn set_plans(&mut self, plans: &[(Month, i64, i64)]) -> Result<()> {
        let t = self.conn.transaction()?;
        for (m, id, cents) in plans {
            t.execute(
                "INSERT INTO budget_plans (month, category_id, cents) VALUES (?1, ?2, ?3)
                 ON CONFLICT (month, category_id) DO UPDATE SET cents = excluded.cents",
                params![m.to_string(), id, cents],
            )?;
        }
        t.commit()?;
        Ok(())
    }

    /// Sets (or with an empty text deletes) a note; category 0 is the whole month.
    pub fn set_note(&self, m: Month, category_id: i64, text: &str) -> Result<()> {
        let text = text.trim();
        if text.is_empty() {
            self.conn.execute("DELETE FROM budget_notes WHERE month = ?1 AND category_id = ?2", params![m.to_string(), category_id])?;
        } else {
            self.conn.execute(
                "INSERT INTO budget_notes (month, category_id, text) VALUES (?1, ?2, ?3)
                 ON CONFLICT (month, category_id) DO UPDATE SET text = excluded.text",
                params![m.to_string(), category_id, text],
            )?;
        }
        Ok(())
    }

    pub fn bills(&self) -> Result<Vec<Bill>> {
        let mut stmt = self.conn.prepare(
            "SELECT b.id, b.name, COALESCE(a.name, ''), COALESCE(c.name, ''), b.category_id, b.amount_cents, b.every,
                    b.interval, b.start, b.until, b.match, COALESCE(s.name, ''), b.settles_account_id, b.window_days,
                    COALESCE(k.name, ''), b.pays_card_id, b.closing_day
             FROM bills b LEFT JOIN accounts a ON a.id = b.account_id LEFT JOIN categories c ON c.id = b.category_id
                  LEFT JOIN accounts s ON s.id = b.settles_account_id LEFT JOIN accounts k ON k.id = b.pays_card_id
             ORDER BY b.name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |r| {
            let every: String = r.get(6)?;
            let until: Option<String> = r.get(9)?;
            Ok(Bill {
                id: r.get(0)?,
                name: r.get(1)?,
                account: r.get(2)?,
                category: r.get(3)?,
                category_id: r.get(4)?,
                amount_cents: r.get(5)?,
                every: Every::parse(&every).unwrap_or(Every::Month),
                interval: r.get(7)?,
                start: date(&r.get::<_, String>(8)?)?,
                until: until.as_deref().map(date).transpose()?,
                matcher: r.get(10)?,
                settles: r.get(11)?,
                settles_id: r.get(12)?,
                window_days: r.get(13)?,
                card: r.get(14)?,
                card_id: r.get(15)?,
                closing_day: r.get(16)?,
                amounts: BTreeMap::new(),
            })
        })?;
        let mut bills = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut stmt = self.conn.prepare("SELECT bill_id, due, amount_cents FROM bill_amounts")?;
        let set = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))?;
        for row in set {
            let (id, due, cents) = row?;
            if let (Some(b), Ok(d)) = (bills.iter_mut().find(|b| b.id == id), NaiveDate::parse_from_str(&due, "%Y-%m-%d")) {
                b.amounts.insert(d, cents);
            }
        }
        Ok(bills)
    }

    /// Sets what bill `id` comes to on `due` (0: nothing to pay that time), or with None goes
    /// back to its usual amount.
    pub fn set_bill_amount(&self, id: i64, due: NaiveDate, cents: Option<i64>) -> Result<()> {
        let due = due.format("%Y-%m-%d").to_string();
        match cents {
            Some(c) => self.conn.execute(
                "INSERT INTO bill_amounts (bill_id, due, amount_cents) VALUES (?1, ?2, ?3)
                 ON CONFLICT (bill_id, due) DO UPDATE SET amount_cents = excluded.amount_cents",
                params![id, due, c],
            )?,
            None => self.conn.execute("DELETE FROM bill_amounts WHERE bill_id = ?1 AND due = ?2", params![id, due])?,
        };
        Ok(())
    }

    /// Adds a bill (`id` None) or replaces one; returns its id.
    pub fn save_bill(&self, id: Option<i64>, b: &NewBill) -> Result<i64> {
        let name = b.name.trim();
        ensure!(!name.is_empty(), "a bill needs a name");
        ensure!(b.interval >= 1, "the interval must be at least 1");
        if let Some(u) = b.until {
            ensure!(u >= b.start, "it cannot end before it starts");
        }
        let account = if b.account.trim().is_empty() { None } else { Some(self.find_account(&b.account)?) };
        let category = if b.category.trim().is_empty() { None } else { Some(self.find_category(&b.category)?) };
        let settles = if b.settles.trim().is_empty() { None } else { Some(self.find_account(&b.settles)?) };
        let card = if b.card.trim().is_empty() { None } else { Some(self.find_account(&b.card)?) };
        ensure!(card.is_none() || settles.is_none(), "a bill either settles a shared account or pays a card, not both");
        ensure!(card.is_none() || b.closing_day.is_some_and(|d| (1..=31).contains(&d)), "a card payment needs the day its statement closes (1-31)");
        ensure!(settles.is_none() || settles != account, "a settle-up goes into another account than the one it settles");
        let until = b.until.map(|u| u.format("%Y-%m-%d").to_string());
        let start = b.start.format("%Y-%m-%d").to_string();
        let new_id = match id {
            None => {
                self.conn.execute("INSERT INTO bills (name, amount_cents, every, start) VALUES ('', 0, 'month', ?1)", params![start])?;
                self.conn.last_insert_rowid()
            }
            Some(id) => id,
        };
        let n = self.conn.execute(
            "UPDATE bills SET name = ?1, account_id = ?2, category_id = ?3, amount_cents = ?4, every = ?5, interval = ?6,
                 start = ?7, until = ?8, match = ?9, settles_account_id = ?11, window_days = ?12, pays_card_id = ?13, closing_day = ?14
             WHERE id = ?10",
            params![
                name, account, category, b.amount_cents, b.every.as_str(), b.interval, start, until, b.matcher.trim(), new_id, settles,
                b.window_days, card, b.closing_day
            ],
        )?;
        if n == 0 {
            bail!("bill {new_id} not found");
        }
        Ok(new_id)
    }

    pub fn delete_bill(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM bills WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn budget_data(&self) -> Result<BudgetData> {
        let categories = self.budget_categories()?;
        let off: HashSet<i64> = categories.iter().filter(|c| c.kind == Kind::Off).map(|c| c.id).collect();
        let month = |s: String| Month::parse(&s).ok_or_else(|| anyhow::anyhow!("bad month {s:?}"));

        let mut plans = HashMap::new();
        let mut stmt = self.conn.prepare(
            "SELECT p.month, p.category_id, p.cents FROM budget_plans p",
        )?;
        for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))? {
            let (m, id, cents) = r?;
            plans.insert((month(m)?, id), cents);
        }
        let mut year_plans = HashMap::new();
        let mut stmt = self.conn.prepare(
            "SELECT p.year, p.category_id, p.cents FROM year_plans p",
        )?;
        for r in stmt.query_map([], |r| Ok((r.get::<_, i32>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))? {
            let (y, id, cents) = r?;
            year_plans.insert((y, id), cents);
        }
        let mut notes = HashMap::new();
        let mut stmt = self.conn.prepare("SELECT month, category_id, text FROM budget_notes")?;
        for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))? {
            let (m, id, text) = r?;
            notes.insert((month(m)?, id), text);
        }
        let mut actuals = HashMap::new();
        let leave_out = self.excluded_condition()?;
        let filter = if leave_out.is_empty() { String::new() } else { format!("WHERE {leave_out}") };
        let mut stmt = self.conn.prepare(&format!(
            "SELECT substr(t.date, 1, 7), COALESCE(t.category_id, 0), SUM(t.amount_cents) FROM transactions t {filter} GROUP BY 1, 2",
        ))?;
        for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))? {
            let (m, id, cents) = r?;
            if !off.contains(&id) && cents != 0 {
                actuals.insert((month(m)?, id), cents);
            }
        }
        let left_out: HashSet<i64> = self.excluded_labels()?.into_iter().collect();
        let excluded = self.labels()?.into_iter().filter(|l| left_out.contains(&l.id)).map(|l| l.name).collect();
        Ok(BudgetData { categories, plans, year_plans, actuals, notes, bills: self.bills()?, ordering: self.ordering()?, excluded })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewTx;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn bill(every: Every, interval: u32, start: &str) -> Bill {
        Bill {
            id: 1,
            name: "B".into(),
            account: String::new(),
            category: String::new(),
            category_id: None,
            amount_cents: -10_000,
            every,
            interval,
            start: d(start),
            until: None,
            matcher: String::new(),
            settles: String::new(),
            settles_id: None,
            window_days: None,
            card: String::new(),
            card_id: None,
            closing_day: None,
            amounts: Default::default(),
        }
    }

    #[test]
    fn months_step_across_years() {
        let m = Month::new(2026, 11);
        assert_eq!(m.add(2), Month::new(2027, 1));
        assert_eq!(m.add(-11), Month::new(2025, 12));
        assert_eq!(Month::new(2026, 2).last_day(), d("2026-02-28"));
        assert_eq!(Month::parse("2026-11"), Some(m));
        assert_eq!((m.to_string(), m.label()), ("2026-11".to_string(), "November 2026".to_string()));
    }

    #[test]
    fn occurrences_follow_the_schedule() {
        let eom = bill(Every::Month, 1, "2026-01-31");
        assert_eq!(eom.occurrences(d("2026-02-01"), d("2026-04-30")), [d("2026-02-28"), d("2026-03-31"), d("2026-04-30")]);
        assert_eq!(eom.describe(), "Monthly on the last day");
        let biweekly = bill(Every::Week, 2, "2026-10-30");
        assert_eq!(biweekly.occurrences(d("2026-11-01"), d("2026-11-30")), [d("2026-11-13"), d("2026-11-27")]);
        assert_eq!(biweekly.describe(), "Every 2 weeks (Fridays)");
        let quarterly = bill(Every::Month, 3, "2026-01-15");
        assert_eq!(quarterly.occurrences(d("2026-03-01"), d("2026-12-31")), [d("2026-04-15"), d("2026-07-15"), d("2026-10-15")]);
        let yearly = Bill { until: Some(d("2027-12-31")), ..bill(Every::Year, 1, "2024-03-15") };
        assert_eq!(yearly.occurrences(d("2026-01-01"), d("2030-01-01")), [d("2026-03-15"), d("2027-03-15")]);
        assert!(bill(Every::Month, 1, "2026-12-01").occurrences(d("2026-11-01"), d("2026-11-30")).is_empty(), "nothing before it starts");
        assert_eq!(bill(Every::Month, 1, "2026-11-01").describe(), "Monthly on the 1st");
    }

    fn tx(id: &str, date: &str, payee: &str, cents: i64) -> Tx {
        Tx {
            id: id.into(),
            source: "s".into(),
            account: "Chequing".into(),
            date: date.into(),
            payee: payee.into(),
            category_id: Some(7),
            category: "Bills:Electricity".into(),
            memo: String::new(),
            amount_cents: cents,
            edited: false,
        }
    }

    #[test]
    fn bills_match_the_closest_payment_once() {
        let hydro = Bill { matcher: "hydro".into(), account: "chequing".into(), ..bill(Every::Month, 1, "2026-09-30") };
        let txs = [tx("a", "2026-10-02", "CITY HYDRO", -4_820), tx("b", "2026-09-29", "Hydro", -5_130), tx("c", "2026-10-31", "Shell", -4_000)];
        let due = match_bills(&[hydro], &txs, d("2026-09-01"), d("2026-11-30"), d("2026-11-18"));
        let statuses: Vec<_> = due.iter().map(|x| (x.date, x.status.clone())).collect();
        assert_eq!(statuses[0], (d("2026-09-30"), Status::Paid { tx_id: "b".into(), date: d("2026-09-29"), amount_cents: -5_130 }));
        assert_eq!(statuses[1], (d("2026-10-30"), Status::Late), "a is too far from 30 Oct and Shell is not Hydro");
        assert_eq!(statuses[2], (d("2026-11-30"), Status::Upcoming));

        // Without match text: same category and an amount within 15%.
        let hydro = Bill { category_id: Some(7), amount_cents: -5_000, ..bill(Every::Month, 1, "2026-10-01") };
        let due = match_bills(&[hydro], &txs, d("2026-10-01"), d("2026-10-31"), d("2026-11-18"));
        assert!(matches!(&due[0].status, Status::Paid { tx_id, .. } if tx_id == "a"));
    }

    #[test]
    fn match_text_skips_payments_filed_under_another_category() {
        // Support is sent by e-transfer to the same person who gets other e-transfers.
        let support = Bill { matcher: "pat lee".into(), category_id: Some(5), amount_cents: -50_000, ..bill(Every::Month, 1, "2026-10-15") };
        let filed = |id: &str, date: &str, cents: i64, category: Option<i64>| Tx { category_id: category, ..tx(id, date, "E-TRANSFER Pat Lee", cents) };
        let txs = [filed("dentist", "2026-12-03", -20_000, Some(8)), filed("other", "2026-12-14", -9_000, Some(9))];
        let due = match_bills(std::slice::from_ref(&support), &txs, d("2026-12-01"), d("2026-12-31"), d("2026-12-14"));
        assert_eq!(due[0].status, Status::Upcoming, "another category's e-transfer does not pay it");
        let txs = [filed("other", "2026-12-14", -9_000, Some(9)), filed("new", "2026-12-15", -50_000, Some(UNCATEGORISED))];
        let due = match_bills(std::slice::from_ref(&support), &txs, d("2026-12-01"), d("2026-12-31"), d("2026-12-16"));
        assert!(matches!(&due[0].status, Status::Paid { tx_id, .. } if tx_id == "new"), "one not filed yet still counts");
    }

    #[test]
    fn an_amount_set_for_one_date_changes_that_date_only() {
        // Usually $100; a gift card leaves nothing to pay on 4 Dec, and 4 Jan's e-bill says $28.81.
        let mut power = Bill { category_id: Some(7), amount_cents: -10_000, ..bill(Every::Month, 1, "2026-10-04") };
        power.amounts.insert(d("2026-12-04"), 0);
        power.amounts.insert(d("2027-01-04"), -2_881);
        assert_eq!((power.amount_on(d("2026-11-04")), power.amount_on(d("2027-01-04"))), (-10_000, -2_881));
        let mut low = tx("low", "2027-01-05", "Power", -2_881);
        low.category_id = Some(7);
        let due = match_bills(std::slice::from_ref(&power), &[low.clone()], d("2026-11-01"), d("2027-01-31"), d("2027-01-20"));
        let statuses: Vec<_> = due.iter().map(|x| (x.date, x.status.clone())).collect();
        assert_eq!(statuses[0], (d("2026-11-04"), Status::Late), "November keeps its usual amount");
        assert_eq!(statuses[1], (d("2026-12-04"), Status::NothingDue), "nothing to pay is not late");
        assert!(matches!(&statuses[2].1, Status::Paid { tx_id, .. } if tx_id == "low"), "matched against $28.81, not the usual $100");
        let data = BudgetData { bills: vec![power], ..Default::default() };
        assert_eq!((data.bills_in(7, Month::new(2026, 12)), data.bills_in(7, Month::new(2027, 1))), (0, -2_881));
    }

    #[test]
    fn amounts_set_by_hand_are_stored_and_dropped_with_the_bill() {
        let db = Db::open_in_memory().unwrap();
        let id = db.save_bill(None, &db_bill()).unwrap();
        db.set_bill_amount(id, d("2026-12-04"), Some(0)).unwrap();
        db.set_bill_amount(id, d("2027-01-04"), Some(-3_000)).unwrap();
        db.set_bill_amount(id, d("2027-01-04"), Some(-2_881)).unwrap();
        let amounts = |db: &Db| db.bills().unwrap()[0].amounts.clone().into_iter().collect::<Vec<_>>();
        assert_eq!(amounts(&db), [(d("2026-12-04"), 0), (d("2027-01-04"), -2_881)]);
        db.set_bill_amount(id, d("2026-12-04"), None).unwrap();
        assert_eq!(amounts(&db), [(d("2027-01-04"), -2_881)], "back to the usual amount");
        db.delete_bill(id).unwrap();
        let left: i64 = db.conn.query_row("SELECT COUNT(*) FROM bill_amounts", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    fn data() -> BudgetData {
        let cat = |id: i64, name: &str, kind: Kind, rollover: bool| BudgetCategory {
            id, name: name.into(), archived: false, kind, rollover, yearly: false, tx_count: 5, last_date: Some("2026-11-10".into()),
        };
        let m = |i: u32| Month::new(2026, i);
        let mut data = BudgetData {
            categories: vec![
                cat(1, "Income", Kind::Income, false),
                cat(2, "Food:Groceries", Kind::Variable, false),
                cat(3, "Purchases:Gifts", Kind::Variable, true),
                cat(4, "Housing:Mortgage", Kind::Fixed, false),
                BudgetCategory { last_date: Some("2023-01-01".into()), ..cat(5, "Unavoidable:Mortgage", Kind::Expense, false) },
                cat(6, "Transfer", Kind::Off, false),
            ],
            ..Default::default()
        };
        for (month, id, plan, actual) in [
            (9, 2, -75_000, -80_000),
            (10, 2, -75_000, -62_480),
            (11, 2, -75_000, -40_120),
            (9, 3, -5_000, 0),
            (10, 3, -5_000, -15_600),
            (11, 3, -5_000, -1_000),
            (11, 1, 800_000, 400_000),
            (11, 4, -185_000, -185_000),
        ] {
            data.plans.insert((m(month), id), plan);
            data.actuals.insert((m(month), id), actual);
        }
        data.actuals.insert((m(11), UNCATEGORISED), -2_500);
        data.notes.insert((m(10), 3), "Farewell gift".into());
        data
    }

    #[test]
    fn month_lines_and_totals() {
        let data = data();
        let (lines, t) = data.month(Month::new(2026, 11));
        let names: Vec<&str> = lines.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["Income", "Food:Groceries", "Housing:Mortgage", "Purchases:Gifts", "Uncategorised"], "old and Off categories hidden");
        let groceries = &lines[1];
        assert_eq!(groceries.balance(), 34_880);
        // Gifts roll over: Sep +50 left, Oct 106.00 over -> carry -56.00 into Nov.
        let gifts = &lines[3];
        assert_eq!(gifts.carry, 5_000 - 10_600);
        assert_eq!(gifts.balance(), -1_000 + 5_000 - 5_600);
        assert_eq!((t.income_plan, t.income_actual), (800_000, 400_000));
        assert_eq!(t.expense_plan, -75_000 - 185_000 - 5_000);
        assert_eq!(t.unplanned, -2_500);
        assert_eq!((t.fixed_actual, t.variable_plan), (-185_000, -80_000));
    }

    #[test]
    fn forecast_uses_actuals_then_plans() {
        let data = data();
        let today = Month::new(2026, 11);
        assert_eq!(data.forecast(2, Month::new(2026, 10), today), -62_480, "past month: actual");
        assert_eq!(data.forecast(2, today, today), -75_000, "current month under plan: plan");
        assert_eq!(data.forecast(1, today, today), 800_000, "income still to come");
        let (plan, actual, forecast) = data.year_totals(2026, today);
        assert_eq!(plan.expense_plan, -75_000 * 3 - 5_000 * 3 - 185_000);
        assert_eq!(actual.expense_plan, -80_000 - 62_480 - 40_120 - 15_600 - 1_000 - 185_000 - 2_500);
        assert_eq!(forecast.expense_plan, -80_000 - 62_480 - 75_000 - 15_600 - 5_000 - 185_000 - 2_500);
    }

    #[test]
    fn a_yearly_category_counts_its_amount_until_it_is_spent() {
        let mut data = data();
        let repairs = BudgetCategory { id: 8, name: "Housing:Repairs".into(), yearly: true, ..data.categories[1].clone() };
        data.categories.push(repairs);
        data.year_plans.insert((2026, 8), -120_000);
        let today = Month::new(2026, 11);
        let year = |data: &BudgetData| data.year_figures(8, 2026, today);
        assert_eq!(year(&data), YearFigures { plan: -120_000, actual: 0, forecast: -120_000 }, "nothing spent: the whole amount is still to come");
        data.actuals.insert((Month::new(2026, 9), 8), -90_000);
        assert_eq!(year(&data).forecast, -120_000, "900 of 1,200 spent: on budget");
        data.actuals.insert((today, 8), -40_000);
        assert_eq!((year(&data).forecast, year(&data).balance()), (-130_000, -10_000), "1,300 spent: 100 over");
        assert_eq!(data.year_figures(8, 2026, Month::new(2027, 1)).forecast, -130_000, "a year that is over: what was spent");
        data.actuals.remove(&(today, 8));
        assert_eq!(data.year_figures(8, 2026, Month::new(2027, 1)).balance(), 30_000, "300 left over at the end of the year");

        // Its months have no plan: nothing counts as unplanned, nothing is filled.
        let (lines, t) = data.month(today.add(-2));
        assert!(lines.iter().any(|l| l.category_id == 8 && l.yearly && l.plan == 0));
        assert_eq!(t.unplanned, 0);
        assert!(data.fill_month(today.add(1), Fill::Average3, today).iter().all(|(_, id, _)| *id != 8));
        assert!(data.plan_year(2027, today).iter().all(|(_, id, _)| *id != 8));
        assert_eq!(data.plan_year_amounts(2027), [(8, -120_000)], "next year starts from this year's amount");
        data.year_plans.clear();
        assert_eq!(data.plan_year_amounts(2027), [(8, -90_000)], "or from what was spent");

        // The year's totals use the yearly forecast.
        data.year_plans.insert((2026, 8), -120_000);
        let (plan, _, forecast) = data.year_totals(2026, today);
        let (plan_without, _, forecast_without) = { let mut d = data.clone(); d.categories.pop(); d.year_totals(2026, today) };
        assert_eq!(forecast.expense_plan - forecast_without.expense_plan, -120_000);
        assert_eq!(plan.expense_plan - plan_without.expense_plan, -120_000);
    }

    #[test]
    fn a_fixed_year_budget_with_expected_months() {
        // Car service: 2,000 for 2027, 1,000 expected in February and not spent, 1,200 spent in
        // April, then 1,500 expected in November.
        let mut data = data();
        data.categories.push(BudgetCategory { id: 8, name: "Car:Service".into(), yearly: true, ..data.categories[1].clone() });
        data.year_plans.insert((2027, 8), -200_000);
        data.plans.insert((Month::new(2027, 2), 8), -100_000);
        data.plans.insert((Month::new(2027, 10), 8), -100_000);
        let at = |m: u32| Month::new(2027, m);
        let year = |data: &BudgetData, today: Month| data.year_figures(8, 2027, today);
        assert_eq!(year(&data, at(1)).forecast, -200_000);
        assert_eq!(year(&data, at(3)).forecast, -200_000, "February's 1,000 was not spent: it still counts as to come");
        assert!(data.expected_unspent(8, at(2), at(3)) && !data.expected_unspent(8, at(2), Month::new(2028, 1)));
        data.actuals.insert((at(4), 8), -120_000);
        assert_eq!(year(&data, at(5)).balance(), -20_000, "1,200 spent and 1,000 expected: 200 over");
        data.plans.remove(&(at(10), 8));
        data.plans.insert((at(11), 8), -150_000);
        let aug = year(&data, at(8));
        assert_eq!((aug.plan, aug.forecast, aug.balance()), (-200_000, -270_000, -70_000), "700 over, before it is spent");
        assert_eq!(data.next_expected(8, at(8)), Some((at(11), -150_000)));
        data.actuals.insert((at(11), 8), -150_000);
        assert_eq!(year(&data, Month::new(2028, 1)).balance(), -70_000);

        // A monthly category's budget stays put while its months change.
        data.year_plans.insert((2026, 2), -900_000);
        let groceries = data.year_figures(2, 2026, Month::new(2026, 11));
        assert_eq!(groceries.plan, -900_000);
        data.plans.insert((Month::new(2026, 12), 2), -150_000);
        assert_eq!(data.year_figures(2, 2026, Month::new(2026, 11)).plan, -900_000);
        assert_eq!(data.plan_year_targets(2026).iter().find(|(id, _)| *id == 2), None, "it has one already");
    }

    #[test]
    fn a_year_spreads_over_its_months_in_whole_dollars() {
        assert_eq!(spread_year(-900_000), [-75_000; 12]);
        let s = spread_year(100_000);
        assert_eq!((s[0], s[11], s.iter().sum::<i64>()), (8_300, 8_700, 100_000));
        assert_eq!(spread_year(0), [0; 12]);
    }

    #[test]
    fn suggestions_and_planning_a_year() {
        let mut data = data();
        let today = Month::new(2026, 11);
        let dec = Month::new(2026, 12);
        assert_eq!(data.suggest(2, dec, Fill::LastMonth, today), Some(-75_000));
        assert_eq!(data.suggest(2, dec, Fill::Average3, today), Some(-47_500), "Aug-Oct average (Aug empty), whole dollars");
        assert_eq!(data.suggest(2, dec, Fill::Bills, today), None, "no bills for groceries");
        data.bills.push(Bill { category_id: Some(4), amount_cents: -185_000, ..bill(Every::Month, 1, "2026-01-01") });
        assert_eq!(data.suggest(4, dec, Fill::Bills, today), Some(-185_000));

        let filled = data.fill_month(dec, Fill::LastMonth, today);
        assert!(filled.contains(&(dec, 2, -75_000)) && filled.contains(&(dec, 1, 800_000)));

        let plan = data.plan_year(2027, today);
        let jan = Month::new(2027, 1);
        assert!(plan.contains(&(jan, 4, -185_000)), "mortgage from its bill");
        assert!(plan.contains(&(jan, 2, -75_000)), "groceries from their latest plan");
        assert_eq!(plan.iter().filter(|(_, id, _)| *id == 2).count(), 12);
        assert!(plan.iter().all(|(_, id, _)| *id != 5 && *id != 6), "unused and Off categories are not planned");

        // Spending without a plan in the latest planned month is not turned into a plan.
        data.actuals.insert((Month::new(2026, 10), 7), -50_000);
        data.categories.push(BudgetCategory { id: 7, ..data.categories[1].clone() });
        assert!(data.plan_year(2027, today).iter().all(|(_, id, _)| *id != 7));
        data.plans.clear();
        assert!(data.plan_year(2027, today).iter().any(|(_, id, _)| *id == 7), "with no plans at all, averages are used");
    }

    #[test]
    fn plans_notes_and_bills_are_stored() {
        let mut db = Db::open_in_memory().unwrap();
        let t = |id: &str, date: &str, category: &str, cents: i64| NewTx {
            id: id.into(), source: "s".into(), account: "Chequing".into(), date: date.into(), payee: "P".into(),
            category: category.into(), memo: String::new(), amount_cents: cents, external_id: String::new(),
        };
        db.replace_source("s", &[
            t("1", "2026-11-02", "Food:Groceries", -4_000),
            t("2", "2026-11-03", "Food:Groceries", -1_000),
            t("3", "2026-11-04", "Transfer", -9_000),
            t("4", "2026-11-05", "Income", 100_000),
            t("5", "2026-11-06", "Investment Interest", 5_000),
        ]).unwrap();
        db.set_budget_kind("Investment Interest", Kind::Off).unwrap();
        db.set_budget_kind("food:groceries", Kind::Variable).unwrap();
        assert!(db.set_budget_kind("Transfer", Kind::Fixed).is_err());
        let groceries = db.budget_categories().unwrap().into_iter().find(|c| c.name == "Food:Groceries").unwrap();
        let nov = Month::new(2026, 11);
        db.set_plan(nov, groceries.id, -60_000).unwrap();
        db.set_plan(nov, groceries.id, -45_000).unwrap();
        db.set_note(nov, groceries.id, "  Costco run ").unwrap();
        db.set_note(nov, 0, "Brazil trip").unwrap();
        db.set_rollover(groceries.id, true).unwrap();
        let id = db
            .save_bill(None, &NewBill {
                name: "Groceries box".into(), account: "chequing".into(), category: "Food:Groceries".into(), amount_cents: -5_000,
                every: Every::Week, interval: 1, start: d("2026-11-02"), until: None, matcher: String::new(),
                settles: String::new(), window_days: None, card: String::new(), closing_day: None,
            })
            .unwrap();
        assert!(db.save_bill(None, &NewBill { account: "Nowhere".into(), ..db_bill() }).is_err());

        let data = db.budget_data().unwrap();
        let (lines, t) = data.month(nov);
        let g = lines.iter().find(|l| l.category_id == groceries.id).unwrap();
        assert_eq!((g.plan, g.actual, g.note.as_str(), g.kind, g.rollover), (-45_000, -5_000, "Costco run", Kind::Variable, true));
        assert_eq!(g.bills, -5_000 * 5, "five Mondays from 2 Nov");
        assert_eq!(data.month_note(nov), "Brazil trip");
        assert_eq!((t.income_actual, t.expense_actual), (100_000, -5_000), "Transfer and Off categories left out");
        assert_eq!(data.bills[0].id, id);
        db.set_note(nov, 0, "").unwrap();
        db.set_plan(nov, groceries.id, 0).unwrap();
        db.delete_bill(id).unwrap();
        let data = db.budget_data().unwrap();
        assert!(data.plans.is_empty() && data.month_note(nov).is_empty() && data.bills.is_empty());
    }

    #[test]
    fn yearly_categories_are_stored() {
        let mut db = Db::open_in_memory().unwrap();
        let gifts = db.add_category("Purchases:Gifts").unwrap();
        let food = db.add_category("Food:Groceries").unwrap();
        let (nov, dec) = (Month::new(2026, 11), Month::new(2026, 12));
        db.set_plan(nov, gifts, -5_000).unwrap();
        db.set_plan(dec, gifts, -45_000).unwrap();
        db.set_plan(Month::new(2025, 12), gifts, -40_000).unwrap();
        db.set_rollover(gifts, true).unwrap();
        db.set_yearly(gifts, true, nov).unwrap();
        let data = db.budget_data().unwrap();
        assert!(data.is_yearly(gifts) && !data.categories.iter().any(|c| c.id == gifts && c.rollover), "yearly, rollover off");
        assert_eq!((data.year_plan(2026, gifts), data.year_plan(2025, gifts)), (-50_000, -40_000), "each year starts from its months' plans");
        assert_eq!((data.plan(dec, gifts), data.plan(Month::new(2025, 12), gifts)), (0, -40_000), "this year's months are cleared, earlier ones kept");
        db.set_plan(dec, gifts, -30_000).unwrap();
        assert_eq!(db.budget_data().unwrap().plan(dec, gifts), -30_000, "a month it is expected in");
        assert!(db.set_rollover(gifts, true).is_err());
        assert!(db.set_year_plan(2026, UNCATEGORISED, -1_000).is_err());
        assert!(db.set_year_budget(2026, food, -600_000).unwrap(), "no plans in 2026: the budget is spread over its months");
        assert!(!db.set_year_budget(2026, food, -700_000).unwrap(), "with plans, only the budget changes");
        let data = db.budget_data().unwrap();
        assert_eq!((data.year_plan(2026, food), data.months_plan(2026, food)), (-700_000, -600_000));

        db.set_year_plan(2027, gifts, -120_000).unwrap();
        db.set_year_plan(2025, gifts, 0).unwrap();
        db.set_year_plans(2028, &[(gifts, -130_000)]).unwrap();
        let data = db.budget_data().unwrap();
        assert_eq!((data.year_plan(2027, gifts), data.year_plan(2025, gifts), data.year_plan(2028, gifts)), (-120_000, 0, -130_000));

        db.set_yearly(gifts, false, nov).unwrap();
        let data = db.budget_data().unwrap();
        assert_eq!(data.plan(dec, gifts), -30_000, "back to monthly: a year with plans keeps them");
        assert_eq!((data.plan(Month::new(2027, 1), gifts), data.months_plan(2027, gifts), data.year_plan(2027, gifts)), (-10_000, -120_000, -120_000), "an empty year gets its budget spread");
        db.set_yearly(gifts, true, nov).unwrap();
        assert_eq!(db.budget_data().unwrap().year_plan(2027, gifts), -120_000, "the budgets are kept");
        assert!(db.set_year_spread(2027, gifts, -1_000).is_err());

        // Merging adds the year amounts up; deleting takes them away.
        let other = db.add_category("Purchases:Presents").unwrap();
        db.set_yearly(other, true, nov).unwrap();
        db.set_year_plan(2027, other, -10_000).unwrap();
        db.rename_category(other, "Purchases:Gifts", true).unwrap();
        assert_eq!(db.budget_data().unwrap().year_plan(2027, gifts), -130_000);
        db.delete_category(gifts).unwrap();
        assert!(db.budget_data().unwrap().year_plans.keys().all(|(_, id)| *id == food));
    }

    fn db_bill() -> NewBill {
        NewBill {
            name: "X".into(), account: String::new(), category: String::new(), amount_cents: -1, every: Every::Month,
            interval: 1, start: d("2026-01-01"), until: None, matcher: String::new(), settles: String::new(), window_days: None,
            card: String::new(), closing_day: None,
        }
    }

    #[test]
    fn merging_categories_moves_plans_notes_and_bills() {
        let mut db = Db::open_in_memory().unwrap();
        let a = db.add_category("Insurance:Life").unwrap();
        let b = db.add_category("Bills:Life Insurance").unwrap();
        let nov = Month::new(2026, 11);
        db.set_plan(nov, a, -7_650).unwrap();
        db.set_plan(nov, b, -1_000).unwrap();
        db.set_plan(nov.add(1), a, -7_650).unwrap();
        db.set_note(nov, a, "raised").unwrap();
        db.save_bill(None, &NewBill { category: "Insurance:Life".into(), ..db_bill() }).unwrap();
        db.rename_category(a, "Bills:Life Insurance", true).unwrap();
        let data = db.budget_data().unwrap();
        assert_eq!((data.plan(nov, b), data.plan(nov.add(1), b)), (-8_650, -7_650));
        assert_eq!(data.notes.get(&(nov, b)).map(String::as_str), Some("raised"));
        assert_eq!(data.bills[0].category_id, Some(b));
    }
}
