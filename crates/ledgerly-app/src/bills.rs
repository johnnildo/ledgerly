//! Bills page and the "coming up" line above the register: scheduled items, matched to the
//! transactions that paid them.

use crate::budget::amount;
use crate::register::money;
use crate::{BillRow, Stat};
use chrono::{Days, NaiveDate};
use ledgerly_core::{Bill, Due, Every, Month, Status, Tx, match_bills};
use std::collections::HashMap;

/// The choices of the editor's "Repeats" list, in order.
pub const REPEATS: &[(&str, Every, u32)] = &[
    ("Monthly", Every::Month, 1),
    ("Every 2 months", Every::Month, 2),
    ("Every 3 months", Every::Month, 3),
    ("Every 6 months", Every::Month, 6),
    ("Yearly", Every::Year, 1),
    ("Weekly", Every::Week, 1),
    ("Every 2 weeks", Every::Week, 2),
    ("Every 4 weeks", Every::Week, 4),
];

pub fn repeat_index(every: Every, interval: u32) -> i32 {
    REPEATS.iter().position(|&(_, e, n)| e == every && n == interval).unwrap_or(0) as i32
}

fn short_date(d: NaiveDate) -> String {
    d.format("%a %-d %b").to_string()
}

/// Matches bills against transactions dated around `from..=to`.
pub fn dues(bills: &[Bill], txs: &[Tx], from: NaiveDate, to: NaiveDate, today: NaiveDate) -> Vec<Due> {
    match_bills(bills, txs, from, to, today)
}

/// The transactions that can pay bills between `from` and `to` (with some slack each side).
pub fn nearby<'a>(txs: impl Iterator<Item = &'a Tx>, from: NaiveDate, to: NaiveDate) -> Vec<Tx> {
    let lo = (from - Days::new(15)).format("%Y-%m-%d").to_string();
    let hi = (to + Days::new(15)).format("%Y-%m-%d").to_string();
    txs.filter(|t| t.date >= lo && t.date <= hi).cloned().collect()
}

pub struct Page {
    pub rows: Vec<BillRow>,
    pub stats: Vec<Stat>,
    pub summary: String,
}

/// `estimates`: the next amount of each settle-up, by bill id.
pub fn page(bills: &[Bill], txs: &[Tx], today: NaiveDate, estimates: &HashMap<i64, i64>) -> Page {
    let amount_of = |b: &Bill| estimates.get(&b.id).copied().unwrap_or(b.amount_cents);
    let m = Month::of(today);
    let due = dues(bills, txs, m.first_day(), m.last_day(), today);
    let (mut out, mut paid, mut still, mut coming_in) = (0, 0, 0, 0);
    for d in &due {
        let b = &bills[d.bill];
        let amt = b.amounts.get(&d.date).copied().unwrap_or_else(|| amount_of(b));
        if amt < 0 {
            out += amt;
            match d.status {
                Status::Paid { .. } => paid += amt,
                _ => still += amt,
            }
        } else {
            coming_in += amt;
        }
    }
    let next_of = |b: &Bill| b.occurrences(today, today + Days::new(800)).into_iter().next();
    let mut order: Vec<usize> = (0..bills.len()).collect();
    order.sort_by_key(|&i| (next_of(&bills[i]).unwrap_or(NaiveDate::MAX), bills[i].name.to_lowercase()));
    let rows = order
        .into_iter()
        .map(|i| {
            let b = &bills[i];
            let mine: Vec<&Due> = due.iter().filter(|d| d.bill == i).collect();
            let late = mine.iter().find(|d| d.status == Status::Late);
            let upcoming = mine.iter().find(|d| d.status == Status::Upcoming);
            let last_paid = mine.iter().rev().find_map(|d| match &d.status {
                Status::Paid { date, .. } => Some(*date),
                _ => None,
            });
            // The date the right-click menu is for: the one the status is about, else the next.
            let target = late.or(upcoming).map(|d| d.date).or_else(|| next_of(b));
            let estimated = b.is_settle_up() || b.is_card();
            let set = target.and_then(|d| b.amounts.get(&d).copied());
            let sign = [b.amount_cents.signum(), amount_of(b).signum(), -1].into_iter().find(|s| *s != 0).unwrap_or(-1);
            let (status, state) = if let Some(d) = late {
                (format!("Not seen · due {}", d.date.format("%-d %b")), 2)
            } else if let Some(d) = upcoming {
                (format!("Due {}", d.date.format("%-d %b")), 0)
            } else if let Some(p) = last_paid {
                (format!("Paid {}", p.format("%-d %b")), 1)
            } else if let Some(d) = mine.iter().find(|d| d.status == Status::NothingDue) {
                (format!("{} · {}", if b.amount_cents > 0 { "Nothing coming" } else { "Nothing to pay" }, d.date.format("%-d %b")), 1)
            } else {
                ("Not this month".to_string(), 3)
            };
            BillRow {
                id: b.id as i32,
                name: b.name.as_str().into(),
                schedule: b.describe().into(),
                account: if b.account.is_empty() { "Any account".into() } else { b.account.as_str().into() },
                category: if b.is_settle_up() {
                    format!("settles {}", b.settles).into()
                } else if b.is_card() {
                    format!("{} statement, closes on the {}", b.card, b.closing_day.unwrap_or(1)).into()
                } else {
                    b.category.as_str().into()
                },
                amount: if b.is_settle_up() || b.is_card() { format!("≈ {}", money(amount_of(b))).into() } else { money(b.amount_cents).into() },
                positive: amount_of(b) > 0,
                next: next_of(b).map_or("—".to_string(), short_date).into(),
                status: status.into(),
                state,
                due: target.map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default().into(),
                due_label: target.map(|d| d.format("%-d %b").to_string()).unwrap_or_default().into(),
                custom: set.is_some(),
                usual: if estimated { "the estimate".into() } else { money(b.amount_cents).into() },
                sign: sign as i32,
                typed: match set {
                    Some(c) if c != 0 => ledgerly_core::money::format_cents(c.abs()).into(),
                    Some(_) => "".into(),
                    None if estimated => "".into(),
                    None => ledgerly_core::money::format_cents(b.amount_cents.abs()).into(),
                },
            }
        })
        .collect();
    let soon = due.iter().filter(|d| d.status == Status::Upcoming && d.date <= today + Days::new(7)).count();
    let stats = vec![
        Stat { label: format!("OUT IN {}", m.short().to_uppercase()).into(), value: amount(out).into(), note: "bills falling this month".into(), tone: 0 },
        Stat { label: "PAID".into(), value: amount(paid).into(), note: "matched to a transaction".into(), tone: 1 },
        Stat { label: "STILL TO PAY".into(), value: amount(still).into(), note: "due or not seen yet".into(), tone: if still != 0 { 2 } else { 0 } },
        Stat { label: "COMING IN".into(), value: amount(coming_in).into(), note: "paycheques and other deposits".into(), tone: 1 },
    ];
    let summary = format!(
        "{} · {} due in the next 7 days",
        if bills.len() == 1 { "1 bill".to_string() } else { format!("{} bills", bills.len()) },
        soon
    );
    Page { rows, stats, summary }
}

/// The rows whose name, account, category or schedule contain `filter` (any case); all of them
/// when it is blank.
pub fn filtered(rows: Vec<BillRow>, filter: &str) -> Vec<BillRow> {
    let f = filter.trim().to_lowercase();
    if f.is_empty() {
        return rows;
    }
    rows.into_iter()
        .filter(|r| [&r.name, &r.account, &r.category, &r.schedule].iter().any(|s| s.to_lowercase().contains(&f)))
        .collect()
}

/// "Coming up: Mortgage −$1,850.00 Tue 1 Dec · …" for the next ten days, late ones first.
pub fn upcoming_line(bills: &[Bill], txs: &[Tx], today: NaiveDate, estimates: &HashMap<i64, i64>) -> String {
    let shown = |d: &Due| {
        let b = &bills[d.bill];
        match (b.amounts.get(&d.date), estimates.get(&b.id)) {
            (Some(set), _) => money(*set),
            (None, Some(e)) => format!("≈ {}", money(*e)),
            (None, None) => money(b.amount_cents),
        }
    };
    let due = dues(bills, txs, today - Days::new(10), today + Days::new(10), today);
    let mut parts: Vec<String> = due
        .iter()
        .filter(|d| d.status == Status::Late)
        .map(|d| format!("{} {} not seen (due {})", bills[d.bill].name, shown(d), d.date.format("%-d %b")))
        .collect();
    parts.extend(
        due.iter()
            .filter(|d| d.status == Status::Upcoming && d.date >= today)
            .map(|d| format!("{} {} {}", bills[d.bill].name, shown(d), short_date(d.date))),
    );
    if parts.is_empty() {
        return String::new();
    }
    format!("Coming up: {}", parts.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_round_trip() {
        for (i, &(_, e, n)) in REPEATS.iter().enumerate() {
            assert_eq!(repeat_index(e, n), i as i32);
        }
        assert_eq!(repeat_index(Every::Week, 3), 0, "unknown falls back to monthly");
    }
}
