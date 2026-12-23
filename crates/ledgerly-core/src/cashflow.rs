//! Cash flow: where an account's balance goes over the coming weeks, from today's balance and
//! the bills that fall on it. A settle-up's amount is estimated from the shared account it pays
//! out (a Splitwise account such as "Casey"): its balance today, the fixed shared bills still to
//! come, and for each shared category what usually still comes in the rest of the period.
//!
//! Shared-account amounts are signed like its entries: positive means the other person owes
//! you, so a positive estimate is money coming in.

use crate::budget::{Bill, Month, Status, clamp_day, match_bills};
use crate::db::{Db, Tx};
use anyhow::Result;
use chrono::{Datelike, Days, Months, NaiveDate};
use rusqlite::params;
use std::collections::{HashMap, HashSet};

/// A category split through a shared account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedCategory {
    pub category_id: i64,
    pub category: String,
    /// What it usually adds up to per month; None: the average of the last three months.
    pub usual_cents: Option<i64>,
}

/// One shared category's part of a settle-up estimate, for the period it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedLine {
    pub category: String,
    pub so_far: i64,
    pub usual: i64,
    pub to_come: i64,
    /// `usual` was worked out from history, not set by hand.
    pub auto: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettleEstimate {
    /// The shared account's balance today (0 for a later settle-up: the one before clears it).
    pub balance: i64,
    /// Fixed shared bills not seen yet that fall before the settle-up.
    pub fixed_items: Vec<(String, NaiveDate, i64)>,
    pub shared: Vec<SharedLine>,
    pub total: i64,
}

impl SettleEstimate {
    pub fn fixed(&self) -> i64 {
        self.fixed_items.iter().map(|x| x.2).sum()
    }

    pub fn to_come(&self) -> i64 {
        self.shared.iter().map(|l| l.to_come).sum()
    }
}

const DAYS_PER_MONTH: f64 = 30.44;

fn is_split(t: &Tx) -> bool {
    t.category.eq_ignore_ascii_case(crate::db::SPLIT)
}

fn date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

/// A shared category's average per month over the three whole months before `today`'s month,
/// leaving out entries a fixed bill accounts for.
pub fn usual_per_month(txs: &[&Tx], category_id: i64, skip: &HashSet<&str>, today: NaiveDate) -> i64 {
    let this_month = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).expect("valid date");
    let from = this_month - Months::new(3);
    let sum: i64 = txs
        .iter()
        .filter(|t| t.category_id == Some(category_id) && !skip.contains(t.id.as_str()))
        .filter(|t| date(&t.date).is_some_and(|x| x >= from && x < this_month))
        .map(|t| t.amount_cents)
        .sum();
    sum / 3
}

/// The settle-up `bill` due on `due`, seen from `today`. For the next one: the shared balance
/// today, plus fixed shared bills not seen yet, plus for each shared category what is still to
/// come. That last part blends the usual amount with this period's pace, leaning on the pace as
/// the period goes on. A later settle-up starts from nothing.
pub fn estimate_settle(bill: &Bill, due: NaiveDate, bills: &[Bill], txs: &[Tx], shared: &[SharedCategory], today: NaiveDate) -> SettleEstimate {
    let account = bill.settles.as_str();
    let mine: Vec<&Tx> = txs.iter().filter(|t| t.account.eq_ignore_ascii_case(account) && !is_split(t)).collect();
    let prev = bill.occurrences(due - Days::new(70), due - Days::new(1)).last().copied().unwrap_or(due - Days::new(30));
    let current = today > prev;

    let fixed: Vec<Bill> = bills.iter().filter(|b| !b.is_settle_up() && b.account.eq_ignore_ascii_case(account)).cloned().collect();
    let owned: Vec<Tx> = mine.iter().map(|t| (*t).clone()).collect();
    let dues = match_bills(&fixed, &owned, today - Days::new(130), due.max(today), today);
    let matched: HashSet<&str> = dues
        .iter()
        .filter_map(|x| match &x.status {
            Status::Paid { tx_id, .. } => Some(tx_id.as_str()),
            _ => None,
        })
        .collect();
    let fixed_items: Vec<(String, NaiveDate, i64)> = dues
        .iter()
        .filter(|x| x.date > prev && x.date <= due && !matches!(x.status, Status::Paid { .. } | Status::NothingDue))
        .map(|x| (fixed[x.bill].name.clone(), x.date, fixed[x.bill].amount_on(x.date)))
        .collect();

    let balance: i64 = if current { mine.iter().map(|t| t.amount_cents).sum() } else { 0 };
    let days = (due - prev).num_days().max(1) as f64;
    let elapsed = if current { ((today.min(due) - prev).num_days() as f64).clamp(0.0, days) } else { 0.0 };
    let shared_lines: Vec<SharedLine> = shared
        .iter()
        .map(|c| {
            let per_month = c.usual_cents.unwrap_or_else(|| usual_per_month(&mine, c.category_id, &matched, today));
            let usual = (per_month as f64 * days / DAYS_PER_MONTH).round() as i64;
            let so_far: i64 = if current {
                mine.iter()
                    .filter(|t| t.category_id == Some(c.category_id) && !matched.contains(t.id.as_str()))
                    .filter(|t| date(&t.date).is_some_and(|x| x > prev && x <= today))
                    .map(|t| t.amount_cents)
                    .sum()
            } else {
                0
            };
            let w = elapsed / days;
            let pace = if elapsed > 0.0 { so_far as f64 * days / elapsed } else { usual as f64 };
            let projected = ((1.0 - w) * usual as f64 + w * pace).round() as i64;
            let mut to_come = projected - so_far;
            // Already past what was expected: nothing more is counted on.
            if usual != 0 && to_come.signum() != usual.signum() {
                to_come = 0;
            }
            SharedLine { category: c.category.clone(), so_far, usual, to_come, auto: c.usual_cents.is_none() }
        })
        .collect();
    let total = balance + fixed_items.iter().map(|x| x.2).sum::<i64>() + shared_lines.iter().map(|l| l.to_come).sum::<i64>();
    SettleEstimate { balance, fixed_items, shared: shared_lines, total }
}

/// A card statement paid by a card-payment bill, seen from today.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementEstimate {
    /// The day the statement closes (or closed).
    pub closing: NaiveDate,
    /// The statement has closed: its amount is known.
    pub closed: bool,
    /// Closed: the statement balance. Open: the charges so far this cycle.
    pub so_far: i64,
    /// Paid to the card since the statement closed.
    pub paid: i64,
    /// Bills on the card still to be charged before it closes (amounts owed, positive).
    pub bills: Vec<(String, NaiveDate, i64)>,
    /// Everyday spending still expected before it closes.
    pub to_come: i64,
    /// What the payment comes to (positive: money going to the card).
    pub total: i64,
}

/// The last statement closing before `d`: day `closing_day` of d's month if earlier, else of
/// the month before.
pub fn closing_before(closing_day: u32, d: NaiveDate) -> NaiveDate {
    let here = clamp_day(d.year(), d.month(), closing_day);
    if here < d {
        return here;
    }
    let prev = d - Months::new(1);
    clamp_day(prev.year(), prev.month(), closing_day)
}

/// What a card-payment `bill` paid on `pay` comes to: the statement that closed before `pay`.
/// Once closed, it is the card's balance on the closing day less what has been paid to the
/// card since. Before that, it is the cycle's charges so far, plus the card's bills still due
/// before it closes, plus everyday spending for the days left: the last three cycles' daily
/// average blended with this cycle's pace, leaning on the pace as the cycle goes on.
pub fn estimate_statement(bill: &Bill, pay: NaiveDate, bills: &[Bill], txs: &[Tx], today: NaiveDate) -> StatementEstimate {
    let day = bill.closing_day.unwrap_or(1);
    let closing = closing_before(day, pay);
    let opened = closing_before(day, closing);
    let card: Vec<&Tx> = txs
        .iter()
        .filter(|t| t.account.eq_ignore_ascii_case(&bill.card) && !t.category.eq_ignore_ascii_case(crate::db::SPLIT))
        .collect();
    let is_payment = |t: &Tx| t.amount_cents > 0 && t.category.eq_ignore_ascii_case(crate::db::TRANSFER);
    let on = |t: &Tx, after: NaiveDate, upto: NaiveDate| date(&t.date).is_some_and(|x| x > after && x <= upto);

    if closing < today {
        let owed = -card.iter().filter(|t| date(&t.date).is_some_and(|x| x <= closing)).map(|t| t.amount_cents).sum::<i64>();
        let paid: i64 = card.iter().filter(|t| is_payment(t) && on(t, closing, today)).map(|t| t.amount_cents).sum();
        return StatementEstimate { closing, closed: true, so_far: owed, paid, bills: Vec::new(), to_come: 0, total: (owed - paid).max(0) };
    }

    // The card's own bills: what they have charged is left out of the everyday averages.
    let fixed: Vec<Bill> = bills.iter().filter(|b| !b.is_settle_up() && !b.is_card() && b.account.eq_ignore_ascii_case(&bill.card)).cloned().collect();
    let owned: Vec<Tx> = card.iter().map(|t| (*t).clone()).collect();
    let dues = match_bills(&fixed, &owned, today - Days::new(130), closing, today);
    let matched: HashSet<&str> = dues
        .iter()
        .filter_map(|x| match &x.status {
            Status::Paid { tx_id, .. } => Some(tx_id.as_str()),
            _ => None,
        })
        .collect();
    let to_come_bills: Vec<(String, NaiveDate, i64)> = dues
        .iter()
        .filter(|x| x.date > opened && x.date <= closing && !matches!(x.status, Status::Paid { .. } | Status::NothingDue))
        .map(|x| (fixed[x.bill].name.clone(), x.date, -fixed[x.bill].amount_on(x.date)))
        .collect();
    let charges = |after: NaiveDate, upto: NaiveDate, everyday_only: bool| -> i64 {
        -card
            .iter()
            .filter(|t| !is_payment(t) && on(t, after, upto) && !(everyday_only && matched.contains(t.id.as_str())))
            .map(|t| t.amount_cents)
            .sum::<i64>()
    };

    // Everyday spending per day over the last three whole cycles.
    let mut end = closing_before(day, today + Days::new(1));
    let (mut spent, mut days_seen) = (0i64, 0i64);
    for _ in 0..3 {
        let start = closing_before(day, end);
        spent += charges(start, end, true);
        days_seen += (end - start).num_days();
        end = start;
    }
    let per_day = if days_seen > 0 { spent as f64 / days_seen as f64 } else { 0.0 };

    let current = today > opened;
    let days = (closing - opened).num_days().max(1) as f64;
    let elapsed = if current { (today - opened).num_days() as f64 } else { 0.0 };
    let so_far = if current { charges(opened, today, false) } else { 0 };
    let everyday = if current { charges(opened, today, true) } else { 0 };
    let usual = per_day * days;
    let pace = if elapsed > 0.0 { everyday as f64 * days / elapsed } else { usual };
    let w = elapsed / days;
    let to_come = (((1.0 - w) * usual + w * pace).round() as i64 - everyday).max(0);
    let total = so_far + to_come_bills.iter().map(|x| x.2).sum::<i64>() + to_come;
    StatementEstimate { closing, closed: false, so_far, paid: 0, bills: to_come_bills, to_come, total }
}

/// One expected movement in the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flow {
    /// When it is expected; a late one is moved to today.
    pub date: NaiveDate,
    /// The date the bill was due.
    pub due: NaiveDate,
    /// Index into the bills given.
    pub bill: usize,
    pub amount: i64,
    pub late: bool,
    /// The balance after it.
    pub balance: i64,
    pub settle: Option<SettleEstimate>,
    pub statement: Option<StatementEstimate>,
    /// Its amount for this date was set by hand (see Bill::amounts): no estimate is made.
    pub custom: bool,
}

impl Flow {
    /// The amount is a guess (a settle-up, or a statement not closed yet).
    pub fn estimated(&self) -> bool {
        self.settle.is_some() || self.statement.as_ref().is_some_and(|s| !s.closed)
    }
}

/// The account's balance from `today` to `until`: its balance now, then every bill on it not
/// paid yet (late ones first, today), in date order, money coming in first within a day. `shared` maps a shared account's id to its
/// shared categories.
pub fn cashflow(
    account: &str,
    bills: &[Bill],
    txs: &[Tx],
    shared: &HashMap<i64, Vec<SharedCategory>>,
    today: NaiveDate,
    until: NaiveDate,
) -> (i64, Vec<Flow>) {
    // Split parents are left out, as in account balances: their parts carry the money.
    let start: i64 = txs.iter().filter(|t| t.account.eq_ignore_ascii_case(account) && !is_split(t)).map(|t| t.amount_cents).sum();
    let picked: Vec<usize> = (0..bills.len()).filter(|&i| bills[i].account.eq_ignore_ascii_case(account)).collect();
    let mine: Vec<Bill> = picked.iter().map(|&i| bills[i].clone()).collect();
    let since = (today - Days::new(60)).format("%Y-%m-%d").to_string();
    let recent: Vec<Tx> = txs.iter().filter(|t| t.date >= since).cloned().collect();
    let dues = match_bills(&mine, &recent, today - Days::new(31), until, today);
    let mut flows: Vec<Flow> = dues
        .into_iter()
        .filter(|x| !matches!(x.status, Status::Paid { .. }))
        .map(|x| {
            let b = &mine[x.bill];
            if let Some(&amount) = b.amounts.get(&x.date) {
                let late = amount != 0 && x.date < today;
                return Flow { date: x.date.max(today), due: x.date, bill: picked[x.bill], amount, late, balance: 0, settle: None, statement: None, custom: true };
            }
            let settle = b.is_settle_up().then(|| {
                let cats = b.settles_id.and_then(|id| shared.get(&id)).map_or(&[][..], |v| v.as_slice());
                estimate_settle(b, x.date, bills, txs, cats, today)
            });
            let statement = b.is_card().then(|| estimate_statement(b, x.date, bills, txs, today));
            let amount = match (&settle, &statement) {
                (Some(e), _) => e.total,
                (_, Some(e)) => -e.total,
                _ => b.amount_cents,
            };
            Flow { date: x.date.max(today), due: x.date, bill: picked[x.bill], amount, late: x.date < today, balance: 0, settle, statement, custom: false }
        })
        .collect();
    // Within a day, money coming in first: a paycheque lands before the card payment it covers.
    flows.sort_by_key(|f| (f.date, f.amount < 0, f.due, f.bill));
    let mut balance = start;
    for f in &mut flows {
        balance += f.amount;
        f.balance = balance;
    }
    (start, flows)
}

/// The lowest balance of each month the flows reach, and the first day it is that low. A month
/// opens with the balance the one before ended on, unless something moves on its first day;
/// today's month opens with today's balance.
pub fn month_lows(start: i64, flows: &[Flow], today: NaiveDate) -> Vec<(Month, i64, NaiveDate)> {
    let last = flows.last().map_or(today, |f| f.date);
    let mut out = Vec::new();
    let (mut m, mut opening) = (Month::of(today), start);
    while m.first_day() <= last {
        let from = m.first_day().max(today);
        let mut low: Option<(i64, NaiveDate)> = None;
        let mut balance = opening;
        if from == today || !flows.iter().any(|f| f.date == from) {
            low = Some((opening, from));
        }
        for f in flows.iter().filter(|f| Month::of(f.date) == m) {
            balance = f.balance;
            if low.is_none_or(|(b, _)| f.balance < b) {
                low = Some((f.balance, f.date));
            }
        }
        if let Some((b, d)) = low {
            out.push((m, b, d));
        }
        opening = balance;
        m = m.add(1);
    }
    out
}

/// Categories that could be shared through `account`: those with entries there in the last six
/// months, apart from transfers and what fixed bills account for, with their usual amount per
/// month, biggest first.
pub fn shared_candidates(account: &str, bills: &[Bill], txs: &[Tx], today: NaiveDate) -> Vec<(i64, String, i64)> {
    let mine: Vec<&Tx> = txs.iter().filter(|t| t.account.eq_ignore_ascii_case(account)).collect();
    let fixed: Vec<Bill> = bills.iter().filter(|b| !b.is_settle_up() && b.account.eq_ignore_ascii_case(account)).cloned().collect();
    let owned: Vec<Tx> = mine.iter().map(|t| (*t).clone()).collect();
    let matched: HashSet<String> = match_bills(&fixed, &owned, today - Days::new(130), today, today)
        .into_iter()
        .filter_map(|x| match x.status {
            Status::Paid { tx_id, .. } => Some(tx_id),
            _ => None,
        })
        .collect();
    let skip: HashSet<&str> = matched.iter().map(String::as_str).collect();
    let since = (today - Months::new(6)).format("%Y-%m-%d").to_string();
    let mut seen: HashMap<i64, String> = HashMap::new();
    for t in &mine {
        if let Some(id) = t.category_id
            && t.date >= since
            && !t.category.eq_ignore_ascii_case(crate::db::TRANSFER)
            && !skip.contains(t.id.as_str())
        {
            seen.entry(id).or_insert_with(|| t.category.clone());
        }
    }
    let mut out: Vec<(i64, String, i64)> = seen.into_iter().map(|(id, name)| (id, name, usual_per_month(&mine, id, &skip, today))).collect();
    out.sort_by_key(|(_, name, usual)| (-usual.abs(), name.to_lowercase()));
    out
}

impl Db {
    pub fn shared_categories(&self, account_id: i64) -> Result<Vec<SharedCategory>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.category_id, c.name, s.usual_cents FROM shared_categories s JOIN categories c ON c.id = s.category_id
             WHERE s.account_id = ?1 ORDER BY c.name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map(params![account_id], |r| Ok(SharedCategory { category_id: r.get(0)?, category: r.get(1)?, usual_cents: r.get(2)? }))?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
    }

    /// Every shared account's categories, by account id.
    pub fn all_shared_categories(&self) -> Result<HashMap<i64, Vec<SharedCategory>>> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT account_id FROM shared_categories")?;
        let ids: Vec<i64> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        ids.into_iter().map(|id| Ok((id, self.shared_categories(id)?))).collect()
    }

    /// Replaces the categories shared through `account` with `list` (category id, usual per month).
    pub fn set_shared_categories(&mut self, account: &str, list: &[(i64, Option<i64>)]) -> Result<()> {
        let id = self.find_account(account)?;
        let t = self.conn.transaction()?;
        t.execute("DELETE FROM shared_categories WHERE account_id = ?1", params![id])?;
        for (category, usual) in list {
            t.execute("INSERT INTO shared_categories (account_id, category_id, usual_cents) VALUES (?1, ?2, ?3)", params![id, category, usual])?;
        }
        t.commit()?;
        Ok(())
    }

    pub fn min_balance(&self, account: &str) -> Result<Option<i64>> {
        let id = self.find_account(account)?;
        Ok(self.conn.query_row("SELECT min_balance_cents FROM accounts WHERE id = ?1", params![id], |r| r.get(0))?)
    }

    pub fn set_min_balance(&self, account: &str, cents: Option<i64>) -> Result<()> {
        let id = self.find_account(account)?;
        self.conn.execute("UPDATE accounts SET min_balance_cents = ?2 WHERE id = ?1", params![id, cents])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::Every;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn tx(id: &str, date: &str, account: &str, payee: &str, category: (i64, &str), cents: i64) -> Tx {
        Tx {
            id: id.into(),
            source: "s".into(),
            account: account.into(),
            date: date.into(),
            payee: payee.into(),
            category_id: Some(category.0),
            category: category.1.into(),
            memo: String::new(),
            amount_cents: cents,
            edited: false,
        }
    }

    fn bill(name: &str, account: &str, cents: i64, start: &str, matcher: &str) -> Bill {
        Bill {
            id: 0,
            name: name.into(),
            account: account.into(),
            category: String::new(),
            category_id: None,
            amount_cents: cents,
            every: Every::Month,
            interval: 1,
            start: d(start),
            until: None,
            matcher: matcher.into(),
            settles: String::new(),
            settles_id: None,
            window_days: None,
            card: String::new(),
            card_id: None,
            closing_day: None,
            amounts: Default::default(),
        }
    }

    const FOOD: (i64, &str) = (1, "Food:Groceries");
    const FEE: (i64, &str) = (2, "Housing:Maintenance Fee");
    const TRANSFER: (i64, &str) = (3, "Transfer");

    fn data() -> (Vec<Bill>, Vec<Tx>) {
        let settle = Bill { settles: "Casey".into(), settles_id: Some(9), window_days: Some(6), ..bill("Casey settle-up", "Chequing", 70_000, "2026-08-31", "") };
        let fee = Bill { window_days: Some(15), ..bill("Maintenance fee (Casey)", "Casey", 65_000, "2026-09-01", "Maintenance fee") };
        let mortgage = bill("Mortgage", "Chequing", -185_000, "2026-09-01", "MORTGAGE");
        let mut txs = vec![
            tx("s0", "2026-08-01", "Chequing", "Opening", TRANSFER, 500_000),
            tx("m1", "2026-11-05", "Chequing", "BANK MORTGAGE", (4, "Housing:Mortgage"), -185_000),
        ];
        // Three months of groceries through Splitwise: +300 a month.
        for (i, m) in ["2026-08", "2026-09", "2026-10"].iter().enumerate() {
            txs.push(tx(&format!("g{i}"), &format!("{m}-10"), "Casey", "Costco", FOOD, 30_000));
            txs.push(tx(&format!("f{i}"), &format!("{m}-01"), "Casey", "Maintenance fee", FEE, 65_000));
        }
        // October settled on 1 Nov (a Transfer in the shared account clears it).
        txs.push(tx("p1", "2026-11-01", "Casey", "Payment received", TRANSFER, -(3 * 30_000 + 3 * 65_000)));
        // November so far: the fee, and groceries at double the usual pace.
        txs.push(tx("f3", "2026-11-01", "Casey", "Maintenance fee", FEE, 65_000));
        txs.push(tx("g3", "2026-11-10", "Casey", "Costco", FOOD, 20_000));
        (vec![settle, fee, mortgage], txs)
    }

    #[test]
    fn settle_up_blends_usual_spending_with_this_months_pace() {
        let (bills, txs) = data();
        let shared = [SharedCategory { category_id: FOOD.0, category: FOOD.1.into(), usual_cents: None }];
        let e = estimate_settle(&bills[0], d("2026-11-30"), &bills, &txs, &shared, d("2026-11-15"));
        assert_eq!(e.balance, 65_000 + 20_000, "the fee and November's groceries are in the balance already");
        assert!(e.fixed_items.is_empty(), "November's fee has been entered");
        let food = &e.shared[0];
        assert_eq!((food.so_far, food.usual), (20_000, 29_566), "usual: 300 a month, prorated to 30 days");
        // Half-way: half usual (295.66), half pace (200 in 15 days -> 400) = 347.83; 200 entered.
        assert_eq!(food.to_come, 14_783);
        assert_eq!(e.total, 65_000 + 20_000 + 14_783);

        // December's settle-up starts from nothing: next fee plus a usual month of groceries.
        let next = estimate_settle(&bills[0], d("2026-12-31"), &bills, &txs, &shared, d("2026-11-15"));
        assert_eq!(next.balance, 0);
        assert_eq!(next.fixed_items, [("Maintenance fee (Casey)".to_string(), d("2026-12-01"), 65_000)]);
        assert_eq!(next.total, 65_000 + 30_552);

        let manual = [SharedCategory { usual_cents: Some(50_000), ..shared[0].clone() }];
        let e = estimate_settle(&bills[0], d("2026-11-30"), &bills, &txs, &manual, d("2026-11-15"));
        assert!(!e.shared[0].auto && e.shared[0].usual == 49_277, "a usual amount set by hand is used");
    }

    #[test]
    fn cashflow_runs_the_balance_through_unpaid_bills() {
        let (bills, txs) = data();
        let shared = HashMap::from([(9, vec![SharedCategory { category_id: FOOD.0, category: FOOD.1.into(), usual_cents: None }])]);
        let (start, flows) = cashflow("chequing", &bills, &txs, &shared, d("2026-11-15"), d("2027-01-15"));
        assert_eq!(start, 500_000 - 185_000);
        let names: Vec<(NaiveDate, &str)> = flows.iter().map(|f| (f.date, bills[f.bill].name.as_str())).collect();
        assert_eq!(
            names,
            [
                (d("2026-11-30"), "Casey settle-up"),
                (d("2026-12-01"), "Mortgage"),
                (d("2026-12-31"), "Casey settle-up"),
                (d("2027-01-01"), "Mortgage"),
            ],
            "November's mortgage is paid, October's settle-up was seen on 1 Nov"
        );
        assert_eq!(flows[0].amount, 65_000 + 20_000 + 14_783);
        assert!(flows[0].settle.is_some() && flows[1].settle.is_none());
        assert_eq!(flows[1].balance, start + flows[0].amount - 185_000);
    }

    #[test]
    fn each_month_has_its_lowest_balance() {
        let today = d("2026-11-20");
        let flow = |date: &str, amount: i64, balance: i64| Flow {
            date: d(date), due: d(date), bill: 0, amount, late: false, balance, settle: None, statement: None, custom: false,
        };
        let m = |s: &str| Month::parse(s).unwrap();
        // Nothing left to pay: today's balance is the month's lowest.
        assert_eq!(month_lows(50_000, &[], today), vec![(m("2026-11"), 50_000, today)]);
        let flows = [
            flow("2026-11-30", 100_000, 150_000),
            // On the 1st money moves at once: what November ended on is not December's.
            flow("2026-12-01", 20_000, 170_000),
            flow("2026-12-05", -130_000, 40_000),
            flow("2026-12-15", 100_000, 140_000),
            // January has nothing; February is lowest before its first movement.
            flow("2027-02-10", 5_000, 145_000),
        ];
        assert_eq!(
            month_lows(50_000, &flows, today),
            vec![
                (m("2026-11"), 50_000, today),
                (m("2026-12"), 40_000, d("2026-12-05")),
                (m("2027-01"), 140_000, d("2027-01-01")),
                (m("2027-02"), 140_000, d("2027-02-01")),
            ]
        );
    }

    #[test]
    fn card_statements_closed_and_open() {
        let card = Bill { card: "Visa".into(), closing_day: Some(12), ..bill("Visa payment", "Chequing", 0, "2026-09-01", "VISA") };
        let netflix = bill("Netflix", "Visa", -2_000, "2026-08-20", "NETFLIX");
        let mut txs = Vec::new();
        // Three whole cycles before 12 Nov of 30.00 a day in groceries, plus Netflix each 20th.
        let mut d0 = d("2026-08-13");
        let mut n = 0;
        while d0 <= d("2026-11-17") {
            txs.push(tx(&format!("g{n}"), &d0.format("%Y-%m-%d").to_string(), "Visa", "Shop", FOOD, -3_000));
            if d0.day() == 20 {
                txs.push(tx(&format!("n{n}"), &d0.format("%Y-%m-%d").to_string(), "Visa", "NETFLIX", (5, "Bills:Online"), -2_000));
            }
            d0 = d0 + Days::new(1);
            n += 1;
        }
        txs.push(tx("p", "2026-11-14", "Visa", "PAYMENT", TRANSFER, 10_000));
        let bills = vec![card.clone(), netflix];
        assert_eq!(closing_before(12, d("2026-12-01")), d("2026-11-12"));
        assert_eq!(closing_before(31, d("2026-12-15")), d("2026-11-30"));

        // Paid on 1 Dec: the statement that closed on 12 Nov, less what was paid since.
        let closed = estimate_statement(&card, d("2026-12-01"), &bills, &txs, d("2026-11-17"));
        let balance_12_nov: i64 = txs.iter().filter(|t| t.date.as_str() <= "2026-11-12").map(|t| t.amount_cents).sum();
        assert!(closed.closed && closed.so_far == -balance_12_nov && closed.paid == 10_000);
        assert_eq!(closed.total, -balance_12_nov - 10_000);

        // Paid on 1 Jan: the cycle 13 Nov - 12 Dec, five days in at the usual pace.
        let open = estimate_statement(&card, d("2027-01-01"), &bills, &txs, d("2026-11-17"));
        assert!(!open.closed && open.closing == d("2026-12-12"));
        assert_eq!(open.so_far, 5 * 3_000);
        assert_eq!(open.bills, [("Netflix".to_string(), d("2026-11-20"), 2_000)]);
        assert_eq!(open.to_come, 25 * 3_000, "30 a day for the 25 days left");
        assert_eq!(open.total, 15_000 + 2_000 + 75_000);
    }

    #[test]
    fn an_amount_set_by_hand_replaces_the_bill_or_the_estimate() {
        let (mut bills, txs) = data();
        // The settle-up's 30 Nov estimate replaced by what was agreed; 1 Dec's mortgage skipped.
        bills[0].amounts.insert(d("2026-11-30"), 50_000);
        bills[2].amounts.insert(d("2026-12-01"), 0);
        let (_, flows) = cashflow("Chequing", &bills, &txs, &HashMap::new(), d("2026-11-15"), d("2026-12-31"));
        let settle = flows.iter().find(|f| f.due == d("2026-11-30")).unwrap();
        assert!(settle.custom && settle.amount == 50_000 && settle.settle.is_none() && !settle.estimated());
        let skipped = flows.iter().find(|f| f.bill == 2 && f.due == d("2026-12-01")).unwrap();
        assert!(skipped.custom && skipped.amount == 0 && !skipped.late);
        let later = flows.iter().find(|f| f.due == d("2026-12-31")).unwrap();
        assert!(!later.custom && later.settle.is_some(), "the next settle-up is estimated as usual");
    }

    #[test]
    fn shared_categories_and_minimum_balance_are_stored() {
        let mut db = Db::open_in_memory().unwrap();
        let t = |id: &str, account: &str, category: &str| crate::db::NewTx {
            id: id.into(), source: "s".into(), account: account.into(), date: "2026-11-01".into(), payee: "P".into(),
            category: category.into(), memo: String::new(), amount_cents: -100, external_id: String::new(),
        };
        db.replace_source("s", &[t("1", "Casey", "Food:Groceries"), t("2", "Chequing", "Transfer")]).unwrap();
        let food = db.categories().unwrap().into_iter().find(|c| c.name == "Food:Groceries").unwrap().id;
        db.set_shared_categories("casey", &[(food, Some(40_000))]).unwrap();
        db.set_min_balance("Chequing", Some(50_000)).unwrap();
        let casey = db.accounts().unwrap().into_iter().find(|a| a.name == "Casey").unwrap().id;
        assert_eq!(db.shared_categories(casey).unwrap()[0].usual_cents, Some(40_000));
        assert_eq!(db.min_balance("chequing").unwrap(), Some(50_000));
        assert_eq!(db.all_shared_categories().unwrap().len(), 1);
    }
}
