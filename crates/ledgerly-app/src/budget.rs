//! Budget page: turns the core's budget figures into rows for the month and year views and
//! the side panel. Amounts are shown without a sign (spending as a positive number); only
//! "left" is signed, so over budget reads as −.

use crate::categories::{UNGROUPED, split_name};
use crate::{BudgetRow, DetailLine, MonthCell, Stat, Suggestion, YearCell, YearRow};
use ledgerly_core::{BudgetData, Fill, Kind, Line, Month, Totals, Tx, UNCATEGORISED, money::format_cents, parent_of};
use slint::{ModelRc, VecModel};
use std::cell::RefCell;

/// How an amount is written: whole dollars, or with cents.
type Fmt = fn(i64) -> String;

/// What the side panel shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    Category(i64),
    Month,
}

pub struct Budget {
    pub data: BudgetData,
    /// The picked month (the highlighted one in the Months view).
    pub month: Month,
    pub year_view: bool,
    /// Several months side by side.
    pub months_view: bool,
    /// Several years side by side.
    pub years_view: bool,
    /// How many month blocks fit the window.
    pub fit: usize,
    /// The newest block on screen, kept when a block is clicked so the blocks stay put; None
    /// lays them out from the picked month.
    pub first: Option<Month>,
    pub detail: Option<Detail>,
    /// The group being renamed.
    pub renaming: Option<String>,
    /// The rows on screen, to work out where a dragged row lands.
    pub rows: RefCell<Vec<BudgetRow>>,
}

/// One block of the Months or Years view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    Month(Month),
    Year(i32),
}

impl Period {
    pub fn months(self) -> Vec<Month> {
        match self {
            Period::Month(m) => vec![m],
            Period::Year(y) => (1..=12).map(|i| Month::new(y, i)).collect(),
        }
    }

    fn last(self) -> Month {
        *self.months().last().expect("a period has months")
    }
}

/// Where a dragged row goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Move {
    Category { id: i64, group: String, to: usize },
    Group { name: String, to: usize },
}

/// "$1,234.56", no sign.
pub fn amount(cents: i64) -> String {
    format!("${}", format_cents(cents.abs()))
}

/// "$1,234.56" or "−$56.00".
pub fn signed(cents: i64) -> String {
    if cents < 0 { format!("−${}", format_cents(-cents)) } else { format!("${}", format_cents(cents)) }
}

/// Whole dollars with grouping: "$1,235", "−$80".
pub fn whole(cents: i64) -> String {
    let dollars = (cents.abs() + 50) / 100;
    let body = format_cents(dollars * 100);
    let body = body.trim_end_matches(".00");
    if cents < 0 && dollars > 0 { format!("−${body}") } else { format!("${body}") }
}

/// The amount as the page shows it: income as received, spending as spent.
fn shown(kind: Kind, cents: i64) -> i64 {
    if kind == Kind::Income { cents } else { -cents }
}

/// A line's plan as the page shows it in an input: "750.00", "" when there is none.
pub fn plan_text(l: &Line) -> String {
    if l.plan == 0 { String::new() } else { amount(shown(l.kind, l.plan)) }
}

/// The plan typed in the page (no sign needed) as stored: negative for spending.
pub fn parse_plan(kind: Kind, text: &str) -> anyhow::Result<i64> {
    let v = ledgerly_core::money::parse_cents(text)?;
    Ok(if kind == Kind::Income { v } else { -v })
}

fn group_of(l: &Line) -> String {
    if l.kind == Kind::Income {
        "Income".into()
    } else if l.category_id == UNCATEGORISED {
        "Uncategorised".into()
    } else {
        split_name(&l.name).0.to_string()
    }
}

fn leaf(l: &Line) -> String {
    if l.category_id == UNCATEGORISED { "Transactions without a category".into() } else { split_name(&l.name).1.to_string() }
}

fn kind_label(k: Kind) -> &'static str {
    match k {
        Kind::Fixed => "Fixed",
        Kind::Variable => "Variable",
        _ => "",
    }
}

pub fn kind_index(k: Kind) -> i32 {
    match k {
        Kind::Income => 0,
        Kind::Fixed => 1,
        Kind::Variable => 2,
        Kind::Expense => 3,
        Kind::Off => 4,
    }
}

pub fn kind_from_index(i: i32) -> Kind {
    match i {
        0 => Kind::Income,
        1 => Kind::Fixed,
        2 => Kind::Variable,
        4 => Kind::Off,
        _ => Kind::Expense,
    }
}

pub fn fill_from_index(i: i32) -> Fill {
    match i {
        0 => Fill::LastMonth,
        1 => Fill::LastYear,
        2 => Fill::Average3,
        3 => Fill::Average12,
        _ => Fill::Bills,
    }
}

fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

impl Budget {
    pub fn new(today: Month) -> Self {
        Self {
            data: BudgetData::default(),
            month: today,
            year_view: false,
            months_view: true,
            years_view: false,
            fit: 3,
            first: None,
            detail: None,
            renaming: None,
            rows: RefCell::new(Vec::new()),
        }
    }

    /// 0 one month, 1 year grid, 2 months side by side, 3 years side by side (BudgetUi.view).
    pub fn view_index(&self) -> i32 {
        if self.year_view {
            1
        } else if self.months_view {
            2
        } else if self.years_view {
            3
        } else {
            0
        }
    }

    pub fn set_view(&mut self, view: i32) {
        self.first = None;
        self.year_view = view == 1;
        self.months_view = view == 2;
        self.years_view = view == 3;
    }

    /// True for the views that move a year at a time.
    pub fn by_year(&self) -> bool {
        self.year_view || self.years_view
    }

    /// The blocks on screen, newest on the left: in the Months view the month after the picked
    /// one (the next to plan), the picked one, then older ones; the same with years. After a
    /// block is clicked they stay where they were, as long as the picked one is among them.
    pub fn shown_periods(&self) -> Vec<Period> {
        let n = self.fit.max(2) as i32;
        if self.months_view {
            let first = self.first.filter(|f| self.month <= *f && self.month >= f.add(1 - n)).unwrap_or(self.month.add(1));
            (0..n).map(|i| Period::Month(first.add(-i))).collect()
        } else if self.years_view {
            let year = self.month.year;
            let first = self.first.map(|f| f.year).filter(|f| year <= *f && year > *f - n).unwrap_or(year + 1);
            (0..n).map(|i| Period::Year(first - i)).collect()
        } else {
            vec![Period::Month(self.month)]
        }
    }

    /// Picks the `k`th block of the Months or Years view, leaving the blocks where they are.
    pub fn pick_block(&mut self, k: usize) {
        let shown = self.shown_periods();
        let (Some(newest), Some(picked)) = (shown.first(), shown.get(k)) else { return };
        self.first = Some(match newest {
            Period::Month(m) => *m,
            Period::Year(y) => Month::new(*y, 1),
        });
        self.month = match picked {
            Period::Month(m) => *m,
            Period::Year(y) => Month::new(*y, self.month.month),
        };
    }

    /// Moves the picked month by `by` months; blocks kept in place by a click move with it.
    pub fn step(&mut self, by: i32) {
        self.month = self.month.add(by);
        self.first = self.first.map(|f| f.add(by));
    }

    /// Which block of the Months or Years view is the picked one.
    pub fn picked_block(&self) -> i32 {
        self.shown_periods().iter().position(|p| self.is_current(*p)).map_or(-1, |i| i as i32)
    }

    fn is_current(&self, p: Period) -> bool {
        match p {
            Period::Month(m) => m == self.month,
            Period::Year(y) => y == self.month.year,
        }
    }

    /// True when some category has a plan in the period.
    fn period_planned(&self, p: Period) -> bool {
        p.months().iter().any(|&m| !self.unplanned_month(m))
    }

    /// A category's figures for a period. For a year: actual for the year so far, and as its
    /// plan the months' plans, where a month that is over and had no plan counts what was spent.
    fn period_line(&self, id: i64, p: Period, today: Month) -> Line {
        match p {
            Period::Month(m) => self.data.line(id, m),
            Period::Year(y) => {
                let base = self.data.line(id, Month::new(y, 1));
                let (mut plan, mut actual) = (0, 0);
                for m in p.months() {
                    let a = self.data.actual(m, id);
                    actual += a;
                    plan += if m < today && self.unplanned_month(m) { a } else { self.data.plan(m, id) };
                }
                Line { plan, actual, carry: 0, note: String::new(), bills: 0, ..base }
            }
        }
    }

    /// True when not one category has a plan in the month.
    fn unplanned_month(&self, m: Month) -> bool {
        !self.data.plans.keys().any(|(pm, _)| *pm == m)
    }

    fn left_state(kind: Kind, balance: i64, m: Month, today: Month, show: bool) -> i32 {
        if !show || balance == 0 {
            0
        } else if balance > 0 {
            1
        } else if kind == Kind::Income && m >= today {
            3
        } else {
            2
        }
    }

    fn row(&self, l: &Line, m: Month, today: Month, planned_month: bool) -> BudgetRow {
        let (plan, actual) = (shown(l.kind, l.plan), shown(l.kind, l.actual));
        let balance = l.balance();
        let expense = l.kind.is_expense();
        let available = plan + if expense { l.carry } else { 0 };
        let progress = if available > 0 { actual as f32 / available as f32 } else if actual > 0 { 1.0 } else { 0.0 };
        let has_figures = l.plan != 0 || l.carry != 0 || l.actual != 0;
        let over_by = -balance;
        let ask_why = expense
            && planned_month
            && m <= today
            && l.note.is_empty()
            && l.category_id != UNCATEGORISED
            && over_by >= 2_500.max(l.plan.abs() / 10);
        BudgetRow {
            is_group: false,
            id: l.category_id as i32,
            name: leaf(l).into(),
            group: if l.kind == Kind::Income { "".into() } else { parent_of(&l.name).into() },
            kind: kind_label(l.kind).into(),
            income: l.kind == Kind::Income,
            archived: l.archived,
            plan: if l.plan == 0 { "".into() } else { amount(plan).into() },
            actual: if l.actual == 0 { "—".into() } else { signed(actual).into() },
            left: if planned_month && has_figures { signed(balance).into() } else { "".into() },
            left_state: Self::left_state(l.kind, balance, m, today, planned_month && has_figures),
            progress,
            rollover: l.rollover,
            carry: if l.rollover && l.carry != 0 { format!("carried {}", signed(l.carry)).into() } else { "".into() },
            note: l.note.as_str().into(),
            ask_why,
            bills: if l.bills != 0 { format!("bills {}", amount(l.bills)).into() } else { "".into() },
            draggable: l.kind != Kind::Income && l.category_id != UNCATEGORISED,
            ..BudgetRow::default()
        }
    }

    fn cells(&self, id: i64, periods: &[Period], today: Month) -> ModelRc<MonthCell> {
        let cells: Vec<MonthCell> = periods
            .iter()
            .map(|&p| {
                let l = self.period_line(id, p, today);
                let r = self.row(&l, p.last(), today, self.period_planned(p));
                let (plan, actual, left) = if matches!(p, Period::Year(_)) {
                    // A year's totals in whole dollars, so they fit the column.
                    (
                        if l.plan == 0 { "".into() } else { whole(shown(l.kind, l.plan)).into() },
                        if l.actual == 0 { "—".into() } else { whole(shown(l.kind, l.actual)).into() },
                        if r.left.is_empty() { "".into() } else { whole(l.balance()).into() },
                    )
                } else {
                    (r.plan, r.actual, r.left)
                };
                MonthCell { plan, actual, left, left_state: r.left_state, current: self.is_current(p) }
            })
            .collect();
        ModelRc::new(VecModel::from(cells))
    }

    /// The rows of the Month and Months views: group headers with their totals, categories,
    /// empty groups, and the field for a new category. Also the totals of the picked month.
    pub fn month_rows(&self, today: Month) -> (Vec<BudgetRow>, Totals) {
        let periods = self.shown_periods();
        let from = periods.iter().flat_map(|p| p.months()).min().expect("at least one month");
        let to = periods.iter().flat_map(|p| p.months()).max().expect("at least one month");
        let ids = self.data.visible(from, to);
        let blocks = self.months_view || self.years_view;
        let lines: Vec<Line> = ids.iter().map(|&id| self.data.line(id, self.month)).collect();
        let mut totals = Totals::default();
        lines.iter().for_each(|l| totals.add(l));
        let ordering = &self.data.ordering;

        // Runs of lines that share a group, plus groups that have no category yet.
        struct Segment {
            title: String,
            key: String,
            place: (u8, usize, String),
            members: Vec<usize>,
        }
        let segment_of = |l: &Line| -> (String, String, u8) {
            if l.kind == Kind::Income {
                ("Income".into(), String::new(), 0)
            } else if l.category_id == UNCATEGORISED {
                ("Uncategorised".into(), String::new(), 3)
            } else if parent_of(&l.name).is_empty() {
                (UNGROUPED.into(), String::new(), 2)
            } else {
                (parent_of(&l.name).to_string(), parent_of(&l.name).to_string(), 1)
            }
        };
        let mut segments: Vec<Segment> = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            let (title, key, order) = segment_of(l);
            match segments.last_mut() {
                Some(s) if s.title.eq_ignore_ascii_case(&title) => s.members.push(i),
                _ => segments.push(Segment {
                    place: (order, if order == 1 { ordering.group_rank(&key) } else { 0 }, title.to_lowercase()),
                    title,
                    key,
                    members: vec![i],
                }),
            }
        }
        for g in &ordering.groups {
            let used = self.data.categories.iter().any(|c| parent_of(&c.name).eq_ignore_ascii_case(g));
            if !used {
                segments.push(Segment { place: (1, ordering.group_rank(g), g.to_lowercase()), title: g.clone(), key: g.clone(), members: Vec::new() });
            }
        }
        segments.sort_by(|a, b| a.place.cmp(&b.place));

        let planned_month = !self.unplanned_month(self.month);
        // A header's sums over some lines, for one period: planned, actual, left and its state.
        let header = |members: &[usize], kind: Kind, p: Period| -> (String, String, String, i32) {
            let (plan, actual, balance) = members.iter().fold((0, 0, 0), |(pl, a, b), &i| {
                let l = self.period_line(lines[i].category_id, p, today);
                (pl + shown(kind, l.plan), a + shown(kind, l.actual), b + l.balance())
            });
            let show = self.period_planned(p) && !members.is_empty();
            let (money, signed_money): (Fmt, Fmt) =
                if matches!(p, Period::Year(_)) { (whole, whole) } else { (amount, signed) };
            (
                if plan == 0 { String::new() } else { money(plan) },
                if members.is_empty() || actual == 0 { String::new() } else { signed_money(actual) },
                if show { signed_money(balance) } else { String::new() },
                Self::left_state(kind, balance, p.last(), today, show),
            )
        };
        let header_cells = |members: &[usize], kind: Kind| -> Vec<MonthCell> {
            if !blocks {
                return Vec::new();
            }
            periods
                .iter()
                .map(|&p| {
                    let (plan, actual, left, left_state) = header(members, kind, p);
                    MonthCell { plan: plan.into(), actual: actual.into(), left: left.into(), left_state, current: self.is_current(p) }
                })
                .collect()
        };
        let mut rows = Vec::new();
        // Money in, then money out, each under a header with its totals.
        let mut section_shown = [false, false];
        for s in &segments {
            let kind = s.members.first().map_or(Kind::Expense, |&i| lines[i].kind);
            let section = usize::from(kind != Kind::Income);
            if !section_shown[section] {
                section_shown[section] = true;
                let members: Vec<usize> = (0..lines.len()).filter(|&i| usize::from(lines[i].kind != Kind::Income) == section).collect();
                let (plan, actual, left, left_state) = header(&members, kind, Period::Month(self.month));
                rows.push(BudgetRow {
                    is_group: true,
                    section: section as i32 + 1,
                    id: -1,
                    name: if section == 0 { "Money in".into() } else { "Money out".into() },
                    plan: plan.into(),
                    actual: actual.into(),
                    left: left.into(),
                    left_state,
                    months: ModelRc::new(VecModel::from(header_cells(&members, kind))),
                    ..BudgetRow::default()
                });
            }
            // "Income" holding only "Income" needs no header of its own.
            let redundant = s.members.len() == 1 && leaf(&lines[s.members[0]]) == s.title;
            if !redundant {
                let (plan, actual, left, left_state) = header(&s.members, kind, Period::Month(self.month));
                let cells = header_cells(&s.members, kind);
                let movable = s.place.0 == 1;
                rows.push(BudgetRow {
                    is_group: true,
                    id: -1,
                    name: s.title.as_str().into(),
                    group: s.key.as_str().into(),
                    plan: plan.into(),
                    actual: actual.into(),
                    left: left.into(),
                    left_state,
                    draggable: movable,
                    renaming: movable && self.renaming.as_deref().is_some_and(|g| g.eq_ignore_ascii_case(&s.key)),
                    removable: movable && s.members.is_empty(),
                    months: ModelRc::new(VecModel::from(cells)),
                    ..BudgetRow::default()
                });
            }
            for &i in &s.members {
                let mut r = self.row(&lines[i], self.month, today, planned_month);
                if blocks {
                    r.months = self.cells(lines[i].category_id, &periods, today);
                }
                rows.push(r);
            }
        }
        (rows, totals)
    }

    /// Where a row dragged `dy` pixels from row `from` of `self.rows` lands.
    pub fn plan_drop(&self, from: usize, dy: f32) -> Option<Move> {
        let rows = self.rows.borrow();
        let height = |r: &BudgetRow| if r.is_group { 40.0 } else { 48.0 };
        let src = rows.get(from)?;
        if !src.draggable {
            return None;
        }
        let mut tops = Vec::with_capacity(rows.len());
        let mut top = 0.0;
        for r in rows.iter() {
            tops.push(top);
            top += height(r);
        }
        let y = tops[from] + height(src) / 2.0 + dy;
        let t = rows.iter().enumerate().position(|(i, r)| y < tops[i] + height(r)).unwrap_or(rows.len() - 1);
        if t == from {
            return None;
        }
        let down = t > from;
        let target = &rows[t];
        let ordering = &self.data.ordering;
        if src.is_group {
            let groups: Vec<&String> = ordering.groups.iter().filter(|g| !g.eq_ignore_ascii_case(&src.group)).collect();
            let to = if target.group.is_empty() {
                if down { groups.len() } else { 0 }
            } else {
                let p = groups.iter().position(|g| g.eq_ignore_ascii_case(&target.group))?;
                if down { p + 1 } else { p }
            };
            return Some(Move::Group { name: src.group.to_string(), to });
        }
        enum At {
            First,
            Last,
            Near(i64),
        }
        let (group, at) = if target.is_group {
            if down {
                (target.group.to_string(), At::First)
            } else {
                // Up past a header: the end of the group above.
                (rows[..t].iter().rev().find(|r| !r.group.is_empty())?.group.to_string(), At::Last)
            }
        } else {
            (target.group.to_string(), At::Near(i64::from(target.id)))
        };
        if group.is_empty() {
            return None;
        }
        let id = i64::from(src.id);
        let mut members: Vec<&ledgerly_core::BudgetCategory> =
            self.data.categories.iter().filter(|c| c.id != id && parent_of(&c.name).eq_ignore_ascii_case(&group)).collect();
        members.sort_by_cached_key(|c| ordering.key(&c.name));
        let to = match at {
            At::First => 0,
            At::Last => members.len(),
            At::Near(near) => {
                let p = members.iter().position(|c| c.id == near)?;
                if down { p + 1 } else { p }
            }
        };
        Some(Move::Category { id, group, to })
    }

    pub fn title(&self) -> String {
        if self.by_year() { self.month.year.to_string() } else { self.month.label() }
    }

    /// "Oct 2026" or "2026" over each block of the Months and Years views.
    pub fn month_heads(&self) -> Vec<slint::SharedString> {
        self.shown_periods()
            .iter()
            .map(|p| match p {
                Period::Month(m) => m.first_day().format("%b %Y").to_string().into(),
                Period::Year(y) => y.to_string().into(),
            })
            .collect()
    }

    pub fn subtitle(&self, today: Month, totals: &Totals) -> String {
        if self.years_view {
            return "Whole years, newest on the left. A month that is over and had no plan counts what was spent as its plan.".into();
        }
        if self.year_view {
            let y = self.month.year;
            return if y < today.year {
                format!("{y} is over: every month shows what was spent")
            } else if y > today.year {
                format!("{y} is ahead: every month shows its plan")
            } else {
                format!("Spending to date, then the plan from {}", today.label())
            };
        }
        let (lines, _) = self.data.month(self.month);
        let plannable = lines.iter().filter(|l| l.category_id != UNCATEGORISED).count();
        let planned = lines.iter().filter(|l| l.plan != 0).count();
        let when = if self.month < today {
            "Month closed".to_string()
        } else if self.month > today {
            "Coming up".to_string()
        } else {
            let left = (self.month.last_day() - chrono::Local::now().date_naive()).num_days() + 1;
            count(left.max(0) as usize, "day left", "days left")
        };
        let unplanned = if totals.unplanned != 0 && planned > 0 { format!(" · {} spent without a plan", amount(totals.unplanned)) } else { String::new() };
        format!("{when} · {planned} of {plannable} categories planned{unplanned}")
    }

    pub fn month_stats(&self, t: &Totals, today: Month) -> Vec<Stat> {
        let (_, _, forecast) = self.data.year_totals(self.month.year, today);
        let spent = -t.expense_actual;
        let spend_plan = -t.expense_plan;
        let spent_note = if spend_plan == 0 {
            "nothing planned".to_string()
        } else if spent > spend_plan {
            format!("of {} planned · {} over", amount(spend_plan), amount(spent - spend_plan))
        } else {
            format!("of {} planned · {} left", amount(spend_plan), amount(spend_plan - spent))
        };
        let net = t.net_actual();
        let fnet = forecast.net_plan();
        vec![
            Stat {
                label: "INCOME".into(),
                value: amount(t.income_actual).into(),
                note: if t.income_plan == 0 { "nothing planned".into() } else { format!("of {} planned", amount(t.income_plan)).into() },
                tone: 1,
            },
            Stat { label: "SPENT".into(), value: amount(spent).into(), note: spent_note.into(), tone: if spend_plan != 0 && spent > spend_plan { 2 } else { 0 } },
            Stat {
                label: "NET".into(),
                value: signed(net).into(),
                note: format!("plan {}", signed(t.net_plan())).into(),
                tone: if net >= 0 { 1 } else { 2 },
            },
            Stat {
                label: format!("{} FORECAST", self.month.year).into(),
                value: signed(fnet).into(),
                note: "net: actual to date + plan for the rest".into(),
                tone: if fnet >= 0 { 1 } else { 2 },
            },
        ]
    }

    pub fn year_stats(&self, today: Month) -> Vec<Stat> {
        let (plan, actual, forecast) = self.data.year_totals(self.month.year, today);
        let y = self.month.year;
        vec![
            Stat {
                label: format!("{y} PLAN").into(),
                value: signed(plan.net_plan()).into(),
                note: "net; months without a plan count what was spent".into(),
                tone: if plan.net_plan() >= 0 { 1 } else { 2 },
            },
            Stat {
                label: "ACTUAL TO DATE".into(),
                value: signed(actual.net_plan()).into(),
                note: format!("income {} · spending {}", amount(actual.income_plan), amount(actual.expense_plan)).into(),
                tone: if actual.net_plan() >= 0 { 1 } else { 2 },
            },
            Stat {
                label: "FORECAST".into(),
                value: signed(forecast.net_plan()).into(),
                note: "actual to date + plan for the rest".into(),
                tone: if forecast.net_plan() >= 0 { 1 } else { 2 },
            },
            Stat {
                label: "SPENDING FORECAST".into(),
                value: amount(forecast.expense_plan).into(),
                note: format!("{} against the plan", signed(forecast.expense_plan - plan.expense_plan)).into(),
                tone: if forecast.expense_plan < plan.expense_plan { 2 } else { 1 },
            },
        ]
    }

    fn cell(&self, id: i64, kind: Kind, m: Month, today: Month) -> YearCell {
        let (plan, actual) = (self.data.plan(m, id), self.data.actual(m, id));
        let note = self.data.notes.contains_key(&(m, id)) && id != UNCATEGORISED;
        if m > today {
            return YearCell { text: if plan == 0 { "".into() } else { whole(shown(kind, plan)).into() }, state: if plan == 0 { 0 } else { 3 }, note };
        }
        let balance = actual - plan + self.data.carry_in(id, m);
        let state = if plan == 0 || (m == today && balance >= 0) {
            0
        } else if balance < -100 {
            2
        } else {
            1
        };
        YearCell { text: if actual == 0 { "".into() } else { whole(shown(kind, actual)).into() }, state, note }
    }

    pub fn year_rows(&self, today: Month) -> Vec<YearRow> {
        let y = self.month.year;
        // Newest on the left: December first.
        let months: Vec<Month> = (1..=12).rev().map(|i| Month::new(y, i)).collect();
        let ids = self.data.visible(months[11], months[0]);
        let lines: Vec<Line> = ids.iter().map(|&id| self.data.line(id, months[11])).collect();
        let to_date = |m: &Month| *m <= today;

        // Totals per month: actual up to now, plan after.
        let sum = |pick: &dyn Fn(&Line) -> bool, m: Month| -> i64 {
            lines.iter().filter(|l| pick(l)).map(|l| if m > today { self.data.plan(m, l.category_id) } else { self.data.actual(m, l.category_id) }).sum()
        };
        let total_row = |name: &str, pick: &dyn Fn(&Line) -> bool, sign: i64| {
            let cells: Vec<YearCell> = months
                .iter()
                .map(|&m| {
                    let v = sign * sum(pick, m);
                    YearCell { text: if v == 0 { "".into() } else { whole(v).into() }, state: if m > today { 3 } else { 0 }, note: false }
                })
                .collect();
            let actual: i64 = months.iter().filter(|m| to_date(m)).map(|&m| sign * sum(pick, m)).sum();
            let forecast: i64 = months.iter().map(|&m| sign * sum(pick, m)).sum();
            YearRow {
                kind: 2,
                id: -1,
                name: name.into(),
                cells: std::rc::Rc::new(slint::VecModel::from(cells)).into(),
                total: whole(actual).into(),
                sub: format!("forecast {}", whole(forecast)).into(),
                over: false,
            }
        };
        let mut rows = vec![
            total_row("Money in", &|l: &Line| l.kind == Kind::Income, 1),
            total_row("Money out", &|l: &Line| l.kind.is_expense(), -1),
            total_row("Net", &|l: &Line| l.kind != Kind::Off, 1),
        ];

        let mut i = 0;
        let mut section_shown = [false, false];
        while i < lines.len() {
            let group = group_of(&lines[i]);
            let j = (i..lines.len()).find(|&k| group_of(&lines[k]) != group).unwrap_or(lines.len());
            let kind = lines[i].kind;
            // The categories under a "Money in" and a "Money out" label.
            let section = usize::from(kind != Kind::Income);
            if !section_shown[section] {
                section_shown[section] = true;
                rows.push(YearRow { kind: 3 + section as i32, id: -1, name: if section == 0 { "↓  MONEY IN".into() } else { "↑  MONEY OUT".into() }, ..YearRow::default() });
            }
            let members: Vec<i64> = lines[i..j].iter().map(|l| l.category_id).collect();
            let gsum = |m: Month| -> i64 {
                members.iter().map(|&id| shown(kind, if m > today { self.data.plan(m, id) } else { self.data.actual(m, id) })).sum()
            };
            let cells: Vec<YearCell> = months
                .iter()
                .map(|&m| YearCell { text: match gsum(m) { 0 => "".into(), v => whole(v).into() }, state: if m > today { 3 } else { 0 }, note: false })
                .collect();
            let group_actual: i64 = months.iter().filter(|m| to_date(m)).map(|&m| gsum(m)).sum();
            if !(members.len() == 1 && leaf(&lines[i]) == group) {
                rows.push(YearRow {
                    kind: 1,
                    id: -1,
                    name: group.as_str().into(),
                    cells: std::rc::Rc::new(slint::VecModel::from(cells)).into(),
                    total: whole(group_actual).into(),
                    ..YearRow::default()
                });
            }
            for l in &lines[i..j] {
                let id = l.category_id;
                let cells: Vec<YearCell> = months.iter().map(|&m| self.cell(id, l.kind, m, today)).collect();
                let actual: i64 = months.iter().filter(|m| to_date(m)).map(|&m| shown(l.kind, self.data.actual(m, id))).sum();
                let plan_to_date: i64 = months.iter().filter(|m| to_date(m)).map(|&m| shown(l.kind, self.data.plan(m, id))).sum();
                let plan: i64 = months.iter().map(|&m| shown(l.kind, self.data.plan(m, id))).sum();
                rows.push(YearRow {
                    kind: 0,
                    id: id as i32,
                    name: leaf(l).into(),
                    cells: std::rc::Rc::new(slint::VecModel::from(cells)).into(),
                    total: whole(actual).into(),
                    sub: if plan == 0 { "".into() } else { format!("plan {}", whole(plan)).into() },
                    over: l.kind.is_expense() && plan_to_date != 0 && actual - plan_to_date > 100,
                });
            }
            i = j;
        }
        rows
    }

    pub fn month_labels() -> Vec<slint::SharedString> {
        (1..=12).rev().map(|i| Month::new(2000, i).short().to_uppercase().into()).collect()
    }

    /// Suggested plans for one category, as (label, amount as typed).
    pub fn suggestions(&self, id: i64, today: Month) -> Vec<Suggestion> {
        let kind = self.data.categories.iter().find(|c| c.id == id).map_or(Kind::Expense, |c| c.kind);
        let year_ago = self.month.add(-12);
        [
            (Fill::LastMonth, format!("{}'s plan", self.month.add(-1).first_day().format("%B"))),
            (Fill::LastYear, format!("{} ({})", year_ago.label(), if self.data.plan(year_ago, id) != 0 { "plan" } else { "actual" })),
            (Fill::Average3, "Average of the last 3 months".to_string()),
            (Fill::Average12, "Average of the last 12 months".to_string()),
            (Fill::Bills, "Scheduled bills this month".to_string()),
        ]
        .into_iter()
        .filter_map(|(fill, label)| {
            let v = self.data.suggest(id, self.month, fill, today)?;
            Some(Suggestion { label: label.into(), value: signed(shown(kind, v)).replace('−', "-").into() })
        })
        .collect()
    }

    /// The side panel's summary for a category line.
    pub fn line_summary(&self, l: &Line) -> String {
        let (plan, actual) = (shown(l.kind, l.plan), shown(l.kind, l.actual));
        let verb = if l.kind == Kind::Income { "Received" } else { "Spent" };
        let mut s = if l.plan == 0 {
            format!("{verb} {} with nothing planned.", signed(actual))
        } else {
            let b = l.balance();
            let tail = match (l.kind == Kind::Income, b >= 0) {
                (true, true) => format!("{} more than planned", amount(b)),
                (true, false) => format!("{} still to come", amount(b)),
                (false, true) => format!("{} left", amount(b)),
                (false, false) => format!("{} over", amount(b)),
            };
            format!("{verb} {} of {} planned · {tail}.", signed(actual), amount(plan))
        };
        if l.carry != 0 {
            s.push_str(&format!(" Includes {} carried from earlier months.", signed(l.carry)));
        }
        if l.bills != 0 {
            s.push_str(&format!(" Bills this month: {}.", amount(l.bills)));
        }
        s
    }

    /// The month's transactions in one category (0 for uncategorised), newest first.
    pub fn lines_for<'a>(&self, txs: impl Iterator<Item = &'a Tx>, id: i64) -> Vec<DetailLine> {
        let prefix = self.month.to_string();
        txs.filter(|t| t.date.starts_with(&prefix) && t.category_id.unwrap_or(UNCATEGORISED) == id)
            .map(|t| DetailLine {
                date: crate::register::pretty_date(&t.date).into(),
                text: if t.memo.is_empty() { t.payee.as_str().into() } else { format!("{} · {}", t.payee, t.memo).into() },
                amount: crate::register::money(t.amount_cents).into(),
                positive: t.amount_cents > 0,
            })
            .collect()
    }

    /// For the month note: categories over their plan, most over first.
    pub fn overs(&self) -> Vec<DetailLine> {
        let (lines, _) = self.data.month(self.month);
        let mut over: Vec<&Line> = lines.iter().filter(|l| l.kind.is_expense() && l.plan != 0 && l.balance() < 0).collect();
        over.sort_by_key(|l| l.balance());
        over.into_iter()
            .map(|l| DetailLine {
                date: "".into(),
                text: l.name.as_str().into(),
                amount: format!("{} over", amount(l.balance())).into(),
                positive: false,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicking_a_block_picks_it_and_leaves_the_blocks_in_place() {
        let mut b = Budget::new(Month::new(2026, 12));
        b.fit = 4;
        let months = |b: &Budget| b.shown_periods().into_iter().map(|p| match p { Period::Month(m) => m.month, Period::Year(y) => y as u32 }).collect::<Vec<_>>();
        assert_eq!((months(&b), b.picked_block()), (vec![1, 12, 11, 10], 1));
        b.pick_block(3);
        assert_eq!((b.month, months(&b), b.picked_block()), (Month::new(2026, 10), vec![1, 12, 11, 10], 3), "October is picked where it was");
        b.step(1);
        assert_eq!((months(&b), b.picked_block()), (vec![2, 1, 12, 11], 3), "an arrow moves the blocks with the pick");
        b.month = Month::new(2025, 1);
        assert_eq!(months(&b)[0], 2, "a pick outside the blocks lays them out from it again");
        b.set_view(3);
        b.month = Month::new(2026, 12);
        b.pick_block(2);
        assert_eq!((b.month, months(&b), b.picked_block()), (Month::new(2025, 12), vec![2027, 2026, 2025, 2024], 2), "years too");
    }

    #[test]
    fn amounts_read_well() {
        assert_eq!(whole(105_579), "$1,056");
        assert_eq!(whole(-8_049), "−$80");
        assert_eq!(whole(-20), "$0");
        assert_eq!(signed(-5_600), "−$56.00");
        assert_eq!(amount(-75_000), "$750.00");
        assert_eq!(parse_plan(Kind::Variable, "$750.00").unwrap(), -75_000, "a plan shown with $ reads back");
        assert_eq!(parse_plan(Kind::Variable, "750").unwrap(), -75_000);
        assert_eq!(parse_plan(Kind::Income, "8,000.00").unwrap(), 800_000);
        assert_eq!(parse_plan(Kind::Fixed, "").unwrap(), 0);
    }
}
