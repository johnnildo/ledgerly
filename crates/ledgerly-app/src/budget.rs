//! Budget page: turns the core's budget figures into rows for the month and year views and
//! the side panel. Amounts are shown without a sign (spending as a positive number); only
//! "left" is signed, so over budget reads as −.

use crate::categories::{UNGROUPED, split_name};
use crate::{BudgetRow, DetailLine, MonthCell, Suggestion, YearBlock, YearCell, YearRow};
use ledgerly_core::{BudgetData, Fill, Kind, Line, Month, Totals, Tx, UNCATEGORISED, YearFigures, money::format_cents, parent_of};
use slint::{ModelRc, VecModel};
use std::cell::RefCell;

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
    /// The twelve months of the picked month's year as a grid; otherwise months side by side.
    pub year_view: bool,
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

/// Whole dollars with a sign either way: "+$173", "−$80", "$0".
fn whole_signed(cents: i64) -> String {
    let w = whole(cents);
    if w == "$0" || w.starts_with('−') { w } else { format!("+{w}") }
}

/// The amount as the page shows it: income as received, spending as spent.
pub fn shown(kind: Kind, cents: i64) -> i64 {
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
            // The page's own starting value: it reports the fit only when it changes, and its
            // first report can come before the handler is set.
            fit: 2,
            first: None,
            detail: None,
            renaming: None,
            rows: RefCell::new(Vec::new()),
        }
    }

    /// 1 year grid, 2 months side by side (BudgetUi.view).
    pub fn view_index(&self) -> i32 {
        if self.year_view { 1 } else { 2 }
    }

    pub fn set_view(&mut self, view: i32) {
        self.first = None;
        self.year_view = view == 1;
    }

    /// True for the view that moves a year at a time.
    pub fn by_year(&self) -> bool {
        self.year_view
    }

    /// The month blocks on screen, newest on the left: the month after the picked one (the next
    /// to plan), the picked one, then older ones. After a block is clicked they stay where they
    /// were, as long as the picked one is among them.
    pub fn shown_months(&self) -> Vec<Month> {
        let n = self.fit.max(2) as i32;
        let first = self.first.filter(|f| self.month <= *f && self.month >= f.add(1 - n)).unwrap_or(self.month.add(1));
        (0..n).map(|i| first.add(-i)).collect()
    }

    /// Picks the `k`th block of the Months view, leaving the blocks where they are.
    pub fn pick_block(&mut self, k: usize) {
        let shown = self.shown_months();
        let (Some(&newest), Some(&picked)) = (shown.first(), shown.get(k)) else { return };
        self.first = Some(newest);
        self.month = picked;
    }

    /// Moves the picked month by `by` months; blocks kept in place by a click move with it.
    pub fn step(&mut self, by: i32) {
        self.month = self.month.add(by);
        self.first = self.first.map(|f| f.add(by));
    }

    /// Which block of the Months view is the picked one.
    pub fn picked_block(&self) -> i32 {
        self.shown_months().iter().position(|m| *m == self.month).map_or(-1, |i| i as i32)
    }

    /// True when not one category has a plan in the month.
    fn unplanned_month(&self, m: Month) -> bool {
        !self.data.month_planned(m)
    }

    /// The year block of one line: its year's budget (typed in for a category), spent so far,
    /// forecast, and how the forecast compares with the budget. `net` shows signed amounts.
    fn year_block(kind: Kind, f: YearFigures, editable: bool, yearly: bool, net: bool) -> YearBlock {
        let show = |c: i64| if net { whole(c) } else { whole(shown(kind, c)) };
        let empty = f.plan == 0 && f.actual == 0 && f.forecast == 0;
        let b = f.balance();
        YearBlock {
            budget: if f.plan == 0 { "".into() } else { show(f.plan).into() },
            spent: if f.actual == 0 { "—".into() } else { show(f.actual).into() },
            forecast: if empty { "".into() } else { show(f.forecast).into() },
            diff: if empty { "".into() } else { whole_signed(b).into() },
            // Within a dollar counts as on budget.
            diff_state: if b >= 100 { 1 } else if b <= -100 { 2 } else { 0 },
            editable,
            yearly,
            info: "".into(),
        }
    }

    /// "The months add up to $9,150", when a monthly category's months differ from its budget.
    fn months_info(&self, l: &Line, year: i32) -> slint::SharedString {
        let (target, months) = (self.data.year_plan(year, l.category_id), self.data.months_plan(year, l.category_id));
        if l.yearly || target == 0 || months == target {
            return "".into();
        }
        format!("The months add up to {}.", whole(shown(l.kind, months))).into()
    }

    /// The small line under a category's name: carried, bills, the next month it is expected in.
    fn sub(&self, l: &Line, today: Month) -> String {
        let carry = if l.rollover && l.carry != 0 { format!("carried {}", signed(l.carry)) } else { String::new() };
        let bills = if l.bills != 0 { format!("bills {}", amount(l.bills)) } else { String::new() };
        let expected = if l.yearly {
            self.data.next_expected(l.category_id, today).map_or(String::new(), |(m, v)| {
                let when = if m.year == today.year { m.short().to_string() } else { format!("{} {}", m.short(), m.year) };
                format!("expected {when} {}", whole(shown(l.kind, v)))
            })
        } else {
            String::new()
        };
        [carry, bills, expected].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ")
    }

    /// A line's year figures, for the year of the picked month.
    fn year_of(&self, id: i64, today: Month) -> YearFigures {
        self.data.year_figures(id, self.month.year, today)
    }

    fn sum_years(figures: impl Iterator<Item = YearFigures>) -> YearFigures {
        figures.fold(YearFigures::default(), |a, f| YearFigures { plan: a.plan + f.plan, actual: a.actual + f.actual, forecast: a.forecast + f.forecast })
    }

    /// "2026": the year the year block shows.
    pub fn year_head(&self) -> String {
        self.month.year.to_string()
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
        // A yearly category is judged on its year: its months have no plan and nothing left.
        let has_figures = !l.yearly && (l.plan != 0 || l.carry != 0 || l.actual != 0);
        let over_by = -balance;
        let ask_why = expense
            && !l.yearly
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
            left_state: if self.data.expected_unspent(l.category_id, m, today) { 4 } else { Self::left_state(l.kind, balance, m, today, planned_month && has_figures) },
            sub: self.sub(l, today).into(),
            rollover: l.rollover,
            yearly: l.yearly,
            carry: if l.rollover && l.carry != 0 { format!("carried {}", signed(l.carry)).into() } else { "".into() },
            note: l.note.as_str().into(),
            ask_why,
            bills: if l.bills != 0 { format!("bills {}", amount(l.bills)).into() } else { "".into() },
            draggable: l.kind != Kind::Income && l.category_id != UNCATEGORISED,
            ..BudgetRow::default()
        }
    }

    fn cells(&self, id: i64, months: &[Month], today: Month) -> ModelRc<MonthCell> {
        let cells: Vec<MonthCell> = months
            .iter()
            .map(|&m| {
                let l = self.data.line(id, m);
                let r = self.row(&l, m, today, !self.unplanned_month(m));
                MonthCell { plan: r.plan, actual: r.actual, left: r.left, left_state: r.left_state, current: m == self.month, yearly: l.yearly }
            })
            .collect();
        ModelRc::new(VecModel::from(cells))
    }

    /// The rows of the Months view: the year's net, then money in and money out, each with
    /// group headers and their totals, categories, empty groups. Also the totals of the picked
    /// month. Every row carries its year block (the picked month's year).
    pub fn month_rows(&self, today: Month) -> (Vec<BudgetRow>, Totals) {
        let blocks = self.shown_months();
        let from = *blocks.iter().min().expect("at least one month");
        let to = *blocks.iter().max().expect("at least one month");
        let year = self.month.year;
        // The year block needs every category with something in the year, too.
        let ids = self.data.visible(from.min(Month::new(year, 1)), to.max(Month::new(year, 12)));
        let lines: Vec<Line> = ids.iter().map(|&id| self.data.line(id, self.month)).collect();
        let years: Vec<YearFigures> = lines.iter().map(|l| self.year_of(l.category_id, today)).collect();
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
        // Some lines' sums for one month, signed like transactions: planned, actual, and left
        // (yearly categories have no monthly plan, so they leave "left" alone).
        let sums = |members: &[usize], p: Month| -> (i64, i64, i64) {
            members.iter().fold((0, 0, 0), |(pl, a, b), &i| {
                let l = self.data.line(lines[i].category_id, p);
                (pl + l.plan, a + l.actual, b + if l.yearly { 0 } else { l.balance() })
            })
        };
        // A header's cell for one month: planned, actual, left and its state, as shown.
        let header = |members: &[usize], kind: Kind, p: Month| -> MonthCell {
            let (plan, actual, balance) = sums(members, p);
            let show = !self.unplanned_month(p) && !members.is_empty();
            let (plan, actual) = (shown(kind, plan), shown(kind, actual));
            MonthCell {
                plan: if plan == 0 { "".into() } else { amount(plan).into() },
                actual: if members.is_empty() || actual == 0 { "".into() } else { signed(actual).into() },
                left: if show { signed(balance).into() } else { "".into() },
                left_state: Self::left_state(kind, balance, p, today, show),
                current: p == self.month,
                yearly: false,
            }
        };
        let header_cells = |members: &[usize], kind: Kind| -> ModelRc<MonthCell> {
            ModelRc::new(VecModel::from(blocks.iter().map(|&p| header(members, kind, p)).collect::<Vec<_>>()))
        };
        let year_sum = |members: &[usize]| Self::sum_years(members.iter().map(|&i| years[i]));
        let header_row = |members: &[usize], kind: Kind| -> BudgetRow {
            let c = header(members, kind, self.month);
            BudgetRow {
                is_group: true,
                id: -1,
                plan: c.plan,
                actual: c.actual,
                left: c.left,
                left_state: c.left_state,
                months: header_cells(members, kind),
                year: Self::year_block(kind, year_sum(members), false, false, false),
                ..BudgetRow::default()
            }
        };

        // The net: money in less money out, for each month and the year.
        let ins: Vec<usize> = (0..lines.len()).filter(|&i| lines[i].kind == Kind::Income).collect();
        let outs: Vec<usize> = (0..lines.len()).filter(|&i| lines[i].kind != Kind::Income).collect();
        let net_cell = |p: Month| -> MonthCell {
            let ((pi, ai, bi), (po, ao, bo)) = (sums(&ins, p), sums(&outs, p));
            let (plan, actual, balance) = (pi + po, ai + ao, bi + bo);
            let show = !self.unplanned_month(p);
            MonthCell {
                plan: if plan == 0 { "".into() } else { signed(plan).into() },
                actual: if actual == 0 { "".into() } else { signed(actual).into() },
                left: if show { signed(balance).into() } else { "".into() },
                left_state: Self::left_state(Kind::Expense, balance, p, today, show),
                current: p == self.month,
                yearly: false,
            }
        };
        let c = net_cell(self.month);
        let mut rows = vec![BudgetRow {
            is_group: true,
            section: 3,
            id: -1,
            name: "Net".into(),
            plan: c.plan,
            actual: c.actual,
            left: c.left,
            left_state: c.left_state,
            months: ModelRc::new(VecModel::from(blocks.iter().map(|&p| net_cell(p)).collect::<Vec<_>>())),
            year: Self::year_block(Kind::Expense, Self::sum_years(years.iter().copied()), false, false, true),
            ..BudgetRow::default()
        }];

        // Money in, then money out, each under a header with its totals.
        let mut section_shown = [false, false];
        for s in &segments {
            let kind = s.members.first().map_or(Kind::Expense, |&i| lines[i].kind);
            let section = usize::from(kind != Kind::Income);
            if !section_shown[section] {
                section_shown[section] = true;
                let members = if section == 0 { &ins } else { &outs };
                rows.push(BudgetRow {
                    section: section as i32 + 1,
                    name: if section == 0 { "Money in".into() } else { "Money out".into() },
                    ..header_row(members, kind)
                });
            }
            // "Income" holding only "Income" needs no header of its own.
            let redundant = s.members.len() == 1 && leaf(&lines[s.members[0]]) == s.title;
            if !redundant {
                let movable = s.place.0 == 1;
                rows.push(BudgetRow {
                    name: s.title.as_str().into(),
                    group: s.key.as_str().into(),
                    draggable: movable,
                    renaming: movable && self.renaming.as_deref().is_some_and(|g| g.eq_ignore_ascii_case(&s.key)),
                    removable: movable && s.members.is_empty(),
                    ..header_row(&s.members, kind)
                });
            }
            for &i in &s.members {
                let l = &lines[i];
                let mut r = self.row(l, self.month, today, planned_month);
                r.months = self.cells(l.category_id, &blocks, today);
                r.year = Self::year_block(l.kind, years[i], l.category_id != UNCATEGORISED, l.yearly, false);
                r.year.info = self.months_info(l, self.month.year);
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

    /// "Oct 2026" over each block of the Months view.
    pub fn month_heads(&self) -> Vec<slint::SharedString> {
        self.shown_months().iter().map(|m| m.first_day().format("%b %Y").to_string().into()).collect()
    }

    pub fn subtitle(&self, today: Month, totals: &Totals) -> String {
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

    fn cell(&self, id: i64, kind: Kind, m: Month, today: Month) -> YearCell {
        let (plan, actual) = (self.data.plan(m, id), self.data.actual(m, id));
        let note = self.data.notes.contains_key(&(m, id)) && id != UNCATEGORISED;
        if self.data.expected_unspent(id, m, today) {
            return YearCell { text: whole(shown(kind, plan)).into(), state: 4, note };
        }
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
        let years: Vec<YearFigures> = lines.iter().map(|l| self.data.year_figures(l.category_id, y, today)).collect();

        // Totals per month: actual up to now, plan after.
        let sum = |pick: &dyn Fn(&Line) -> bool, m: Month| -> i64 {
            lines.iter().filter(|l| pick(l)).map(|l| if m > today { self.data.plan(m, l.category_id) } else { self.data.actual(m, l.category_id) }).sum()
        };
        let total_row = |name: &str, pick: &dyn Fn(&Line) -> bool, kind: Kind, net: bool| {
            let sign = if kind == Kind::Income || net { 1 } else { -1 };
            let cells: Vec<YearCell> = months
                .iter()
                .map(|&m| {
                    let v = sign * sum(pick, m);
                    YearCell { text: if v == 0 { "".into() } else { whole(v).into() }, state: if m > today { 3 } else { 0 }, note: false }
                })
                .collect();
            let figures = Self::sum_years(lines.iter().zip(&years).filter(|(l, _)| pick(l)).map(|(_, f)| *f));
            YearRow {
                kind: 2,
                id: -1,
                name: name.into(),
                cells: std::rc::Rc::new(slint::VecModel::from(cells)).into(),
                year: Self::year_block(kind, figures, false, false, net),
            }
        };
        let mut rows = vec![
            total_row("Net", &|l: &Line| l.kind != Kind::Off, Kind::Expense, true),
            total_row("Money in", &|l: &Line| l.kind == Kind::Income, Kind::Income, false),
            total_row("Money out", &|l: &Line| l.kind.is_expense(), Kind::Expense, false),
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
            if !(members.len() == 1 && leaf(&lines[i]) == group) {
                rows.push(YearRow {
                    kind: 1,
                    id: -1,
                    name: group.as_str().into(),
                    cells: std::rc::Rc::new(slint::VecModel::from(cells)).into(),
                    year: Self::year_block(kind, Self::sum_years(years[i..j].iter().copied()), false, false, false),
                });
            }
            for (k, l) in lines[i..j].iter().enumerate() {
                let id = l.category_id;
                let cells: Vec<YearCell> = months.iter().map(|&m| self.cell(id, l.kind, m, today)).collect();
                rows.push(YearRow {
                    kind: 0,
                    id: id as i32,
                    name: leaf(l).into(),
                    cells: std::rc::Rc::new(slint::VecModel::from(cells)).into(),
                    year: YearBlock { info: self.months_info(l, y), ..Self::year_block(l.kind, years[i + k], id != UNCATEGORISED, l.yearly, false) },
                });
            }
            i = j;
        }
        rows
    }

    pub fn month_labels() -> Vec<slint::SharedString> {
        (1..=12).rev().map(|i| Month::new(2000, i).short().to_uppercase().into()).collect()
    }

    /// Suggested plans for one category, as (label, amount as typed). For a yearly category:
    /// last year's amount and what was spent last year.
    pub fn suggestions(&self, id: i64, today: Month) -> Vec<Suggestion> {
        let kind = self.data.categories.iter().find(|c| c.id == id).map_or(Kind::Expense, |c| c.kind);
        if self.data.is_yearly(id) {
            let last = self.month.year - 1;
            return [(format!("{last}'s budget"), self.data.year_plan(last, id)), (format!("Spent in {last}"), self.data.year_actual(last, id))]
                .into_iter()
                .filter(|(_, v)| *v != 0)
                .map(|(label, v)| Suggestion { label: label.into(), value: signed(shown(kind, v)).replace('−', "-").into() })
                .collect();
        }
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
    pub fn line_summary(&self, l: &Line, today: Month) -> String {
        if l.yearly {
            let y = self.month.year;
            let f = self.data.year_figures(l.category_id, y, today);
            let verb = if l.kind == Kind::Income { "Received" } else { "Spent" };
            let month = if l.actual == 0 { String::new() } else { format!(" {verb} {} in {}.", signed(shown(l.kind, l.actual)), self.month.first_day().format("%B")) };
            if f.plan == 0 && y >= today.year {
                return format!("Budgeted for the year as a whole; nothing set for {y} yet.{month}");
            }
            let b = f.balance();
            let how = match (l.kind == Kind::Income, b >= 0) {
                (true, true) => "more than budgeted",
                (true, false) => "short",
                (false, true) => "under",
                (false, false) => "over",
            };
            let tail = format!("forecast {} · {} {how}", amount(shown(l.kind, f.forecast)), amount(b));
            return format!("{verb} {} of {} for {y} · {tail}.{month}", signed(shown(l.kind, f.actual)), amount(shown(l.kind, f.plan)));
        }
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
    use slint::Model;

    #[test]
    fn clicking_a_block_picks_it_and_leaves_the_blocks_in_place() {
        let mut b = Budget::new(Month::new(2026, 12));
        b.fit = 4;
        let months = |b: &Budget| b.shown_months().into_iter().map(|m| m.month).collect::<Vec<_>>();
        assert_eq!((months(&b), b.picked_block()), (vec![1, 12, 11, 10], 1));
        b.pick_block(3);
        assert_eq!((b.month, months(&b), b.picked_block()), (Month::new(2026, 10), vec![1, 12, 11, 10], 3), "October is picked where it was");
        b.step(1);
        assert_eq!((months(&b), b.picked_block()), (vec![2, 1, 12, 11], 3), "an arrow moves the blocks with the pick");
        b.month = Month::new(2025, 1);
        assert_eq!(months(&b)[0], 2, "a pick outside the blocks lays them out from it again");
    }

    #[test]
    fn the_year_block_shows_the_picked_months_year() {
        let mut b = Budget::new(Month::new(2026, 12));
        let cat = |id: i64, name: &str, kind: Kind, yearly: bool| ledgerly_core::BudgetCategory {
            id, name: name.into(), archived: false, kind, rollover: false, yearly, tx_count: 1, last_date: Some("2026-11-01".into()),
        };
        b.data.categories = vec![cat(1, "Income", Kind::Income, false), cat(2, "Home:Repairs", Kind::Expense, true), cat(3, "Food:Groceries", Kind::Variable, false)];
        for i in 1..=12 {
            b.data.plans.insert((Month::new(2026, i), 1), 500_000);
            b.data.plans.insert((Month::new(2026, i), 3), -75_000);
            b.data.actuals.insert((Month::new(2026, i), 3), -70_000);
        }
        b.data.year_plans.insert((2026, 2), -120_000);
        b.data.year_plans.insert((2027, 2), -150_000);
        b.data.actuals.insert((Month::new(2026, 9), 2), -130_000);
        let today = Month::new(2026, 12);
        let (rows, _) = b.month_rows(today);
        let find = |rows: &[BudgetRow], name: &str| rows.iter().find(|r| r.name == name).cloned().unwrap();
        let repairs = find(&rows, "Repairs");
        assert_eq!((repairs.year.budget.as_str(), repairs.year.spent.as_str(), repairs.year.forecast.as_str(), repairs.year.diff.as_str()), ("$1,200", "$1,300", "$1,300", "−$100"));
        assert!(repairs.year.yearly && repairs.year.editable && repairs.year.diff_state == 2);
        assert!(repairs.plan.is_empty() && repairs.left.is_empty(), "a yearly category has no monthly plan or left");
        let sept = { b.month = Month::new(2026, 9); let (rows, _) = b.month_rows(today); find(&rows, "Repairs") };
        assert!(sept.months.iter().all(|c| c.left.is_empty() && c.yearly), "nor in any month block");
        let net = &b.month_rows(today).0[0];
        assert_eq!((net.section, net.name.as_str()), (3, "Net"), "the net comes first");
        assert_eq!(net.year.budget.as_str(), "$49,800", "60,000 in, 9,000 groceries and 1,200 repairs out");

        b.month = Month::new(2027, 1);
        let (rows, _) = b.month_rows(today);
        assert_eq!((b.year_head().as_str(), find(&rows, "Repairs").year.budget.as_str(), find(&rows, "Repairs").year.forecast.as_str()), ("2027", "$1,500", "$1,500"));
        b.set_view(1);
        let year = b.year_rows(today);
        assert_eq!(year.iter().find(|r| r.name == "Repairs").map(|r| r.year.budget.to_string()), Some("$1,500".into()), "the Year view has it too");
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
