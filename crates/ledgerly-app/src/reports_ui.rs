//! The Reports page. Net worth: the month-end balances from ledgerly-core turned into stat
//! tiles, chart paths, a month table and the accounts behind the month picked. The range, the
//! groups in the total and the lines shown are remembered in the settings table.

use crate::accounts::balance;
use crate::register::money;
use crate::{AppWindow, NwAccountRow, NwMonthRow, NwPoint, ReportsUi, Stat, Tick};
use anyhow::Result;
use ledgerly_core::reports::{NetWorth, WorthGroup, first_month, net_worth};
use ledgerly_core::{Db, Month};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

/// Months back from this one for each range; None is all of history.
const RANGES: [Option<i32>; 4] = [Some(11), Some(35), Some(59), None];
const RANGE_KEY: &str = "reports.range";
const GROUPS_KEY: &str = "reports.groups";
const LINES_KEY: &str = "reports.lines";
/// Index of the total's line in `ReportsState::lines`; the groups' lines come first.
pub const NET_LINE: usize = 3;

pub struct ReportsState {
    pub range: usize,
    /// Groups in the total, indexed like `WorthGroup::ALL`.
    pub on: [bool; 3],
    /// Lines drawn on the chart: the groups, indexed like `WorthGroup::ALL`, then the total
    /// (`NET_LINE`). Hiding a line leaves the total as it is.
    pub lines: [bool; 4],
    /// Index into the months; None for the latest.
    pub selected: Option<usize>,
    pub data: Option<NetWorth>,
    /// The chart's plot area in logical pixels, as the page reports it.
    pub plot: (f64, f64),
    prefs_read: bool,
}

impl Default for ReportsState {
    fn default() -> Self {
        Self { range: 1, on: [true, true, false], lines: [true, true, false, true], selected: None, data: None, plot: (700.0, 260.0), prefs_read: false }
    }
}

pub fn load(db: &Db, st: &mut ReportsState) -> Result<()> {
    if !st.prefs_read {
        st.prefs_read = true;
        if let Some(r) = db.setting(RANGE_KEY)?.and_then(|r| r.parse::<usize>().ok()).filter(|r| *r < RANGES.len()) {
            st.range = r;
        }
        if let Some(groups) = db.setting(GROUPS_KEY)? {
            st.on = WorthGroup::ALL.map(|g| groups.split(',').any(|k| k == g.key()));
        }
        if let Some(lines) = db.setting(LINES_KEY)? {
            let shown = |key: &str| lines.split(',').any(|k| k == key);
            st.lines = [shown(WorthGroup::Liquid.key()), shown(WorthGroup::Investments.key()), shown(WorthGroup::Resp.key()), shown("net")];
        }
    }
    let txs = db.all_transactions()?;
    let to = Month::today();
    let oldest = first_month(&txs).unwrap_or(to);
    let from = match RANGES[st.range.min(RANGES.len() - 1)] {
        Some(back) => to.add(-back).max(oldest),
        None => oldest,
    };
    st.data = Some(net_worth(&txs, &db.worth_accounts()?, from, to));
    Ok(())
}

pub fn save_prefs(db: &Db, st: &ReportsState) -> Result<()> {
    db.set_setting(RANGE_KEY, &st.range.to_string())?;
    let on: Vec<&str> = WorthGroup::ALL.into_iter().filter(|g| st.on[g.index()]).map(|g| g.key()).collect();
    db.set_setting(GROUPS_KEY, &on.join(","))?;
    let mut lines: Vec<&str> = WorthGroup::ALL.into_iter().filter(|g| st.lines[g.index()]).map(|g| g.key()).collect();
    if st.lines[NET_LINE] {
        lines.push("net");
    }
    db.set_setting(LINES_KEY, &lines.join(","))
}

/// "$48k", "−$1.5k", "$0".
fn compact(cents: i64) -> String {
    let dollars = cents as f64 / 100.0;
    let sign = if dollars < 0.0 { "−" } else { "" };
    let a = dollars.abs();
    let body = if a >= 1_000_000.0 {
        format!("{:.1}M", a / 1_000_000.0)
    } else if a >= 10_000.0 {
        format!("{:.0}k", a / 1000.0)
    } else if a >= 1000.0 {
        format!("{:.1}k", a / 1000.0)
    } else {
        format!("{a:.0}")
    };
    format!("{sign}${}", body.replace(".0k", "k").replace(".0M", "M"))
}

fn tone(cents: i64) -> i32 {
    match cents.signum() {
        1 => 1,
        -1 => 2,
        _ => 0,
    }
}

/// "Liquid + Investments", "RESP", "nothing".
fn groups_text(on: [bool; 3]) -> String {
    let names: Vec<&str> = WorthGroup::ALL.into_iter().filter(|g| on[g.index()]).map(|g| g.label()).collect();
    if names.is_empty() { "no group".into() } else { names.join(" + ") }
}

/// What the chart draws and its vertical scale: gridlines every `step` from `bottom` to `top`.
struct Chart {
    total: Vec<i64>,
    /// Per group, indexed like `WorthGroup::ALL`.
    groups: [Vec<i64>; 3],
    bottom: i64,
    top: i64,
    step: i64,
}

impl Chart {
    fn new(nw: &NetWorth, on: [bool; 3], lines: [bool; 4]) -> Self {
        let n = nw.months.len();
        let groups = WorthGroup::ALL.map(|g| (0..n).map(|i| nw.eom(g, i)).collect::<Vec<_>>());
        let total: Vec<i64> = (0..n).map(|i| nw.total(i, on)).collect();
        // The scale fits the lines drawn; with none, the total.
        let drawn = WorthGroup::ALL.into_iter().filter(|g| lines[g.index()]).flat_map(|g| groups[g.index()].iter());
        let net_drawn = lines[NET_LINE] || !lines.iter().any(|l| *l);
        let (low, high) = total.iter().filter(|_| net_drawn).chain(drawn).fold((0i64, 0i64), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
        // A round step giving about four gridlines.
        let span = (high - low).max(100) as f64 / 4.0;
        let magnitude = 10f64.powf(span.log10().floor());
        let step = [1.0, 2.0, 2.5, 5.0, 10.0].into_iter().map(|m| m * magnitude).find(|s| *s >= span).unwrap_or(10.0 * magnitude) as i64;
        let bottom = low.div_euclid(step) * step;
        let top = (high + step - 1).div_euclid(step) * step;
        Self { total, groups, bottom, top, step }
    }

    /// 0 at the top of the plot, 1 at the bottom.
    fn y(&self, v: i64) -> f64 {
        (self.top - v) as f64 / (self.top - self.bottom).max(1) as f64
    }

    fn x(&self, i: usize) -> f64 {
        let n = self.total.len();
        if n == 1 { 0.5 } else { i as f64 / (n - 1) as f64 }
    }

    fn path(&self, vals: &[i64], (w, h): (f64, f64)) -> String {
        let mut d = String::new();
        for (i, v) in vals.iter().enumerate() {
            d.push_str(&format!("{}{:.1} {:.1} ", if i == 0 { "M" } else { "L" }, self.x(i) * w, self.y(*v) * h));
        }
        if vals.len() == 1 {
            d.push_str(&format!("L{w:.1} {:.1}", self.y(vals[0]) * h));
        }
        d
    }
}

/// Redraws the lines for the plot's current size; a line hidden gets no path.
pub fn push_paths(app: &AppWindow, st: &ReportsState) {
    let Some(nw) = st.data.as_ref().filter(|d| !d.months.is_empty()) else { return };
    let c = Chart::new(nw, st.on, st.lines);
    let ui = app.global::<ReportsUi>();
    let size = st.plot;
    if st.lines[NET_LINE] {
        let total = c.path(&c.total, size);
        let base = c.y(c.bottom.max(0).min(c.top)) * size.1;
        ui.set_net_area(format!("{total}L{:.1} {base:.1} L0 {base:.1} Z", size.0).into());
        ui.set_net_line(total.into());
    } else {
        ui.set_net_area("M0 0".into());
        ui.set_net_line("M0 0".into());
    }
    let line = |g: WorthGroup| -> SharedString { if st.lines[g.index()] { c.path(&c.groups[g.index()], size).into() } else { "M0 0".into() } };
    ui.set_liquid_line(line(WorthGroup::Liquid));
    ui.set_investments_line(line(WorthGroup::Investments));
    ui.set_resp_line(line(WorthGroup::Resp));
}

pub fn push(app: &AppWindow, st: &ReportsState) {
    let ui = app.global::<ReportsUi>();
    ui.set_range(st.range as i32);
    ui.set_groups_on(ModelRc::new(VecModel::from(st.on.to_vec())));
    ui.set_lines_on(ModelRc::new(VecModel::from(st.lines.to_vec())));
    ui.set_group_names(ModelRc::new(VecModel::from(WorthGroup::ALL.iter().map(|g| SharedString::from(g.label())).collect::<Vec<_>>())));
    let Some(nw) = st.data.as_ref().filter(|d| !d.months.is_empty()) else {
        ui.set_message("No transactions yet.".into());
        return;
    };
    ui.set_message(if st.on.iter().any(|o| *o) { "" } else { "Every group is left out of the total: tick Liquid, Investments or RESP in the list beside the chart." }.into());
    let n = nw.months.len();
    let last = n - 1;
    let sel = st.selected.filter(|&i| i < n).unwrap_or(last);
    let on = st.on;
    let c = Chart::new(nw, on, st.lines);
    let first = nw.months[0];
    let what = groups_text(on);
    ui.set_total_label(what.as_str().into());
    ui.set_subtitle(format!("Net worth: balances at the end of each month, {} to {}", first.label(), nw.months[last].label()).into());

    let change = c.total[last] - (c.total[0] - nw.total_flow(0, on));
    let is_net_worth = on[0] && on[1];
    ui.set_total_name(if is_net_worth { "Net worth" } else { "Total" }.into());
    let mut stats = vec![
        Stat {
            label: if is_net_worth { "NET WORTH".into() } else { "TOTAL".into() },
            value: balance(c.total[last]).into(),
            note: what.to_lowercase().into(),
            tone: if c.total[last] < 0 { 2 } else { 0 },
        },
        Stat { label: "CHANGE".into(), value: money(change).into(), note: format!("since the start of {}", first.label()).into(), tone: tone(change) },
    ];
    for g in WorthGroup::ALL {
        let v = c.groups[g.index()][last];
        let what = match g {
            WorthGroup::Liquid => "accounts, cards, credit lines, owed",
            WorthGroup::Investments => "RRSP, TFSA, funds",
            WorthGroup::Resp => "education savings",
        };
        stats.push(Stat {
            label: g.label().to_uppercase().into(),
            value: balance(v).into(),
            note: if on[g.index()] { what.into() } else { "not in the total".into() },
            tone: if v < 0 { 2 } else { 0 },
        });
    }
    ui.set_stats(ModelRc::new(VecModel::from(stats)));

    // ---- Chart ----
    ui.set_zero(if c.bottom < 0 && c.top > 0 { c.y(0) as f32 } else { -1.0 });
    let mut ticks = Vec::new();
    let mut v = c.bottom;
    while v <= c.top {
        ticks.push(Tick { pos: c.y(v) as f32, label: compact(v).into() });
        v += c.step;
    }
    ui.set_y_ticks(ModelRc::new(VecModel::from(ticks)));
    let years = n as f64 / 12.0;
    let x_ticks: Vec<Tick> = nw
        .months
        .iter()
        .enumerate()
        .filter(|(i, m)| if n <= 13 { i % 2 == last % 2 } else { m.month == 1 && (years <= 8.0 || m.year % 2 == 0) })
        .map(|(i, m)| Tick { pos: c.x(i) as f32, label: if n <= 13 { m.short().into() } else { m.year.to_string().into() } })
        .collect();
    ui.set_x_ticks(ModelRc::new(VecModel::from(x_ticks)));
    let points: Vec<NwPoint> = (0..n)
        .map(|i| {
            let flow = nw.total_flow(i, on);
            NwPoint {
                label: format!("End of {}", nw.months[i].label()).into(),
                x: c.x(i) as f32,
                net_y: c.y(c.total[i]) as f32,
                net: balance(c.total[i]).into(),
                liquid: balance(c.groups[0][i]).into(),
                investments: balance(c.groups[1][i]).into(),
                resp: balance(c.groups[2][i]).into(),
                change: format!("{} in the month", money(flow)).into(),
                change_tone: tone(flow),
            }
        })
        .collect();
    ui.set_points(ModelRc::new(VecModel::from(points)));
    ui.set_selected(sel as i32);
    push_paths(app, st);

    // ---- Month table, newest first ----
    let rows: Vec<NwMonthRow> = (0..n)
        .rev()
        .map(|i| {
            let flow = nw.total_flow(i, on);
            NwMonthRow {
                index: i as i32,
                month: nw.months[i].label().into(),
                liquid: balance(c.groups[0][i]).into(),
                investments: balance(c.groups[1][i]).into(),
                resp: balance(c.groups[2][i]).into(),
                net: balance(c.total[i]).into(),
                change: money(flow).into(),
                change_tone: tone(flow),
            }
        })
        .collect();
    ui.set_months(ModelRc::new(VecModel::from(rows)));

    // ---- Accounts at the selected month ----
    ui.set_accounts_title(format!("END OF {}", nw.months[sel].label().to_uppercase()).into());
    let mut accounts = Vec::new();
    for g in WorthGroup::ALL {
        let members: Vec<_> = nw
            .accounts
            .iter()
            .filter(|a| a.account.group == g && (!a.account.archived || a.eom[sel] != 0 || a.flow[sel] != 0))
            .collect();
        if members.is_empty() {
            continue;
        }
        let (eom, flow) = (nw.eom(g, sel), nw.flow(g, sel));
        accounts.push(NwAccountRow {
            kind: 1,
            name: g.label().into(),
            note: if on[g.index()] { "".into() } else { "not in the total".into() },
            group: g.index() as i32,
            counted: on[g.index()],
            balance: balance(eom).into(),
            negative: eom < 0,
            flow: if flow == 0 { "".into() } else { format!("{} in the month", money(flow)).into() },
            flow_tone: tone(flow),
        });
        for a in members {
            let note = match (a.account.counted, a.account.archived) {
                (false, _) => "left out",
                (true, true) => "archived",
                _ => "",
            };
            accounts.push(NwAccountRow {
                kind: 0,
                name: a.account.name.as_str().into(),
                note: note.into(),
                group: g.index() as i32,
                counted: a.account.counted,
                balance: balance(a.eom[sel]).into(),
                negative: a.eom[sel] < 0,
                flow: if a.flow[sel] == 0 { "".into() } else { money(a.flow[sel]).into() },
                flow_tone: tone(a.flow[sel]),
            });
        }
    }
    ui.set_accounts(ModelRc::new(VecModel::from(accounts)));
}
