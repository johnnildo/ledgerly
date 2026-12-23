//! Cashflow page: the chosen account's balance from today through its unpaid bills.

use crate::accounts::balance;
use crate::register::money;
use crate::{FlowRow, MonthLow, Stat};
use chrono::NaiveDate;
use ledgerly_core::Bill;
use ledgerly_core::cashflow::{Flow, SettleEstimate, StatementEstimate, month_lows};

/// The choices of the page's period switch: label and months ahead.
pub const HORIZONS: [(&str, u32); 3] = [("1 month", 1), ("3 months", 3), ("6 months", 6)];

fn day(d: NaiveDate) -> String {
    d.format("%a %-d %b").to_string()
}

/// "Casey balance +$80.00 · fixed +$650.00 (Maintenance fee) · Groceries ≈ +$120.00 · …"
pub fn settle_detail(bill: &Bill, e: &SettleEstimate) -> String {
    let mut parts = Vec::new();
    if e.balance != 0 {
        parts.push(format!("{} balance {}", bill.settles, money(e.balance)));
    }
    if !e.fixed_items.is_empty() {
        let names: Vec<&str> = e.fixed_items.iter().map(|x| x.0.as_str()).collect();
        parts.push(format!("bills {} ({})", money(e.fixed()), names.join(", ")));
    }
    let leaf = |c: &str| c.rsplit(':').next().unwrap_or(c).to_string();
    for l in e.shared.iter().filter(|l| l.to_come != 0) {
        // "Family" alone is ambiguous when two groups have one.
        let clash = e.shared.iter().filter(|o| leaf(&o.category) == leaf(&l.category)).count() > 1;
        let name = if clash { l.category.replace(':', " › ") } else { leaf(&l.category) };
        parts.push(format!("{name} ≈ {}", money(l.to_come)));
    }
    if parts.is_empty() { "Nothing owed either way so far".into() } else { parts.join(" · ") }
}

/// "Statement closed 12 Nov: $388.40 · paid $0 since" or
/// "Cycle to 12 Dec: $150.00 so far · bills $20.00 (Netflix) · usual spending ≈ $750.00".
pub fn statement_detail(e: &StatementEstimate) -> String {
    let close = e.closing.format("%-d %b");
    if e.closed {
        return if e.paid != 0 {
            format!("Statement closed {close}: {} · {} paid since", crate::accounts::balance(e.so_far), crate::accounts::balance(e.paid))
        } else {
            format!("Statement closed {close}: {}", crate::accounts::balance(e.so_far))
        };
    }
    let mut parts = vec![format!("Cycle to {close}: {} so far", crate::accounts::balance(e.so_far))];
    if !e.bills.is_empty() {
        let total: i64 = e.bills.iter().map(|x| x.2).sum();
        let names: Vec<&str> = e.bills.iter().map(|x| x.0.as_str()).collect();
        parts.push(format!("bills {} ({})", crate::accounts::balance(total), names.join(", ")));
    }
    if e.to_come != 0 {
        parts.push(format!("usual spending ≈ {}", crate::accounts::balance(e.to_come)));
    }
    parts.join(" · ")
}

pub fn rows(start: i64, flows: &[Flow], bills: &[Bill], min: Option<i64>, today: NaiveDate) -> Vec<FlowRow> {
    let below = |b: i64| min.is_some_and(|m| b < m) || b < 0;
    let mut out = vec![FlowRow {
        kind: 2,
        bill_id: -1,
        date: day(today).into(),
        name: "Balance today".into(),
        detail: "as of the last import".into(),
        balance: balance(start).into(),
        below: below(start),
        ..Default::default()
    }];
    let mut month = None;
    for f in flows {
        let m = (f.date.format("%Y-%m").to_string(), f.date.format("%B %Y").to_string());
        if month.as_ref() != Some(&m.0) {
            out.push(FlowRow { kind: 1, bill_id: -1, name: m.1.as_str().into(), ..Default::default() });
            month = Some(m.0);
        }
        let b = &bills[f.bill];
        let usual = if b.is_settle_up() || b.is_card() { "the estimate".to_string() } else { money(b.amount_cents) };
        let detail = match (&f.settle, &f.statement) {
            (Some(e), _) => settle_detail(b, e),
            (_, Some(e)) => statement_detail(e),
            _ if f.custom && f.amount == 0 => format!("Nothing to pay this time · usually {usual}"),
            _ if f.custom => format!("Amount set for {} · usually {usual}", f.due.format("%-d %b")),
            _ => {
                let what = if b.category.is_empty() { b.describe() } else { format!("{} · {}", b.describe(), b.category) };
                what
            }
        };
        // Which way the money goes, for an amount typed without a sign.
        let sign = [f.amount.signum(), b.amount_cents.signum(), -1].into_iter().find(|s| *s != 0).unwrap_or(-1);
        out.push(FlowRow {
            kind: 0,
            bill_id: b.id as i32,
            date: day(f.date).into(),
            name: b.name.as_str().into(),
            detail: detail.into(),
            amount: if f.estimated() { format!("≈ {}", money(f.amount)).into() } else { money(f.amount).into() },
            positive: f.amount > 0,
            estimated: f.estimated(),
            late: if f.late { format!("not seen · due {}", f.due.format("%-d %b")).into() } else { "".into() },
            due: f.due.format("%Y-%m-%d").to_string().into(),
            due_label: f.due.format("%-d %b").to_string().into(),
            custom: f.custom,
            usual: usual.into(),
            sign: sign as i32,
            typed: if f.estimated() || f.amount == 0 { "".into() } else { ledgerly_core::money::format_cents(f.amount.abs()).into() },
            balance: balance(f.balance).into(),
            below: below(f.balance),
        });
    }
    out
}

/// The lowest balance of each month, for the line above the list.
pub fn lows(start: i64, flows: &[Flow], min: Option<i64>, today: NaiveDate) -> Vec<MonthLow> {
    month_lows(start, flows, today)
        .into_iter()
        .map(|(m, low, d)| MonthLow {
            month: m.short().into(),
            value: balance(low).into(),
            day: d.format("%-d %b").to_string().into(),
            below: low < 0 || min.is_some_and(|m| low < m),
        })
        .collect()
}

pub fn stats(start: i64, flows: &[Flow], min: Option<i64>, today: NaiveDate, until: NaiveDate) -> Vec<Stat> {
    let (low, low_day) = flows.iter().fold((start, today), |(b, d), f| if f.balance < b { (f.balance, f.date) } else { (b, d) });
    let end = flows.last().map_or(start, |f| f.balance);
    let ins: i64 = flows.iter().filter(|f| f.amount > 0).map(|f| f.amount).sum();
    let outs: i64 = flows.iter().filter(|f| f.amount < 0).map(|f| f.amount).sum();
    let bad = |b: i64| b < 0 || min.is_some_and(|m| b < m);
    vec![
        Stat { label: "TODAY".into(), value: balance(start).into(), note: "balance as of the last import".into(), tone: if bad(start) { 2 } else { 0 } },
        Stat {
            label: "LOWEST".into(),
            value: balance(low).into(),
            note: match min {
                Some(m) if low < m => format!("on {} · below your minimum of {}", day(low_day), balance(m)).into(),
                Some(m) => format!("on {} · minimum {}", day(low_day), balance(m)).into(),
                None => format!("on {}", day(low_day)).into(),
            },
            tone: if bad(low) { 2 } else { 1 },
        },
        Stat { label: "AT THE END".into(), value: balance(end).into(), note: format!("on {}", day(until)).into(), tone: if bad(end) { 2 } else { 0 } },
        Stat { label: "COMING IN · GOING OUT".into(), value: format!("{} · {}", money(ins), money(outs)).into(), note: format!("{} items", flows.len()).into(), tone: 0 },
    ]
}
