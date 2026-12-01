//! The Reg T tab: what today's purchases and open orders require at the close under Reg T, against the
//! Special Memorandum Account (SMA) Alpaca reported at the last close, and what each past close required
//! (see `crate::fullypaid`).

use std::collections::HashMap;

use super::orders::{limit_cell, px};
use super::{leg, spot_from, table, Cell, Report, Tbl};
use crate::fullypaid::{by_day, order_need_legs};
use crate::orders as O;
use crate::util::{self, money};

const SMA: &str = "Special Memorandum Account (SMA)";

impl<'a> Report<'a> {
    pub fn regt(&mut self) {
        let a = self.a;
        let today = self.today();
        let days = by_day(&a.ledger.events, &a.bundle.positions);
        let done = days.iter().find(|d| d.date == Some(today)).cloned().unwrap_or_default();
        let acct = a.bundle.account.as_ref();
        let sma = acct.and_then(|x| crate::jv::ff(x, "sma"));
        let (allo, needs) = self.regt_orders();

        let mut parts = vec![Self::tiles(&self.regt_tiles())];

        // ---- today's purchases
        let mut tp = Tbl::new(&["Time", "Symbol", "What", "Qty", "Price", "Cost", "Share required", "Required"])
            .f("Qty", super::fg())
            .f("Price", super::fnum(2))
            .f("Cost", super::fm(false, 2))
            .f("Share required", super::fp(false, 0))
            .f("Required", super::fm(false, 2))
            .tip("Share required", "Long options 100% (they have no loan value); stock 50% initial margin, or 100% when it isn't marginable.")
            .tip("Required", "Cost × share required: what this purchase needs at today's close, even if it was sold again before the close.");
        for p in &done.items {
            tp.push(vec![
                Cell::T(util::to_ny(&p.time).format("%H:%M").to_string(), p.time.timestamp() as f64),
                Cell::s(leg(&p.symbol)),
                Cell::s(p.what),
                Cell::F(p.qty),
                Cell::F(p.price),
                Cell::F(p.cost),
                Cell::F(p.rate),
                Cell::F(p.required),
            ]);
        }
        parts.push(format!(
            "<figure class=\"card wide\"><h3>Today's purchases</h3><p class=\"sub\">Total {} due at today's close: long options {} in full ({} of it sold again before the close, which still counts), stock {} at initial margin. Shares from an assigned put or an exercised call count as stock bought.</p>{}</figure>",
            money(done.required(), false, 2),
            money(done.premium, false, 2),
            money(done.closed_premium, false, 2),
            money(done.stock_req, false, 2),
            if tp.rows.is_empty() { "<p class=\"empty\">No purchases today.</p>".into() } else { table(&tp, "t_regt_today", &[]) }
        ));

        // ---- open orders
        let mut to = Tbl::new(&["#", "Underlying", "Legs", "Limit", "Bought legs at", "Margin required", "Running total", "SMA left"])
            .f("Margin required", super::fm(false, 2))
            .f("Running total", super::fm(false, 2))
            .f("SMA left", super::fm(true, 2))
            .tip("Bought legs at", "The price each bought leg that opens a position would fill at when the order fills at your limit: each leg starts at its quote mid, and the gap to your limit is shared out in proportion to each leg's bid/ask spread.")
            .tip("Margin required", "What the order requires at the close if it fills: its bought option legs in full, stock buys at 50%.")
            .tip("Running total", "Today's purchases plus this order and every order above it.")
            .tip("SMA left", "The SMA minus the running total: below zero, these orders filling this session would bring a Reg T call at the close.");
        let mut run = done.required();
        let mut k = 0;
        for (o, n) in allo.iter().zip(&needs) {
            if n.1 == 0 {
                continue;
            }
            k += 1;
            run += n.0;
            let at: Vec<String> = n.3.iter().map(|(sym, q, p, _)| format!("{}{} {}", if *q != 1.0 { format!("{}× ", util::g(*q)) } else { String::new() }, leg(sym), p.map(|v| format!("${:.2}", v)).unwrap_or_else(|| "no quote".into()))).collect();
            to.push(vec![
                Cell::I(k),
                Cell::s(&o.underlying),
                Cell::s(o.legs_label()),
                if o.is_option { limit_cell(o) } else { Cell::s(px(o.net, false)) },
                Cell::s(at.join(", ")),
                if n.2 > 0 { Cell::N } else { Cell::F(n.0) },
                Cell::F(run),
                sma.map(|s| Cell::F(s - run)).unwrap_or(Cell::N),
            ]);
            to.badge("Legs", self.order_badge(o));
        }
        parts.push(format!(
            "<figure class=\"card wide\"><h3>Open orders if they fill</h3><p class=\"sub\">Open orders that buy, in the order they were placed, each at your limit. The running total starts from today's purchases ({}); <b>SMA left</b> is the {} {} minus that total.</p>{}</figure>",
            money(done.required(), false, 2),
            SMA,
            sma.map(|v| money(v, false, 2)).unwrap_or_else(|| "–".into()),
            if to.rows.is_empty() { "<p class=\"empty\">No open orders that buy.</p>".into() } else { table(&to, "t_regt_orders", &["SMA left"]) }
        ));

        // ---- each past close
        let mut th = Tbl::new(&["Close", "Long options", "Sold same day", "Stock bought", "Stock initial margin", "Required at close"])
            .f("Long options", super::fm(false, 2))
            .f("Sold same day", super::fm(false, 2))
            .f("Stock bought", super::fm(false, 2))
            .f("Stock initial margin", super::fm(false, 2))
            .f("Required at close", super::fm(false, 2))
            .tip("Long options", "Premium of every long option bought that day, paid in full.")
            .tip("Sold same day", "The part of that premium sold again before the close. It still counts.")
            .tip("Stock initial margin", "50% of the stock bought that day (100% when it isn't marginable), including shares from an assigned put or an exercised call.");
        for d in days.iter().rev().filter(|d| d.date.map(|x| a.start.map(|s| x >= s).unwrap_or(true)).unwrap_or(false)) {
            let date = d.date.unwrap();
            let key = date.format("%Y-%m-%d").to_string();
            let sk = date.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp() as f64;
            th.push_grouped(
                vec![Cell::s(date.format("%a %b %d, %Y").to_string()), Cell::F(d.premium), Cell::F(d.closed_premium), Cell::F(d.stock_cost), Cell::F(d.stock_req), Cell::F(d.required())],
                &key,
                true,
            );
            th.sort_key("Close", sk);
            for p in &d.items {
                let opt = p.rate == 1.0 && crate::occ::parse_occ(&p.symbol).is_some();
                th.push_grouped(
                    vec![
                        Cell::s(format!("{} · {} {}× {} @ {}", util::to_ny(&p.time).format("%H:%M"), p.what, util::g(p.qty), leg(&p.symbol), util::g(p.price))),
                        if opt { Cell::F(p.cost) } else { Cell::N },
                        Cell::N,
                        if opt { Cell::N } else { Cell::F(p.cost) },
                        if opt { Cell::N } else { Cell::F(p.required) },
                        Cell::F(p.required),
                    ],
                    &key,
                    false,
                );
                th.sort_key("Close", sk);
            }
        }
        if !th.rows.is_empty() {
            parts.push(format!(
                "<figure class=\"card wide\"><h3>Reg T at each close</h3><p class=\"sub\">One row per trading day with purchases, newest first: ▸ shows that day's purchases. Alpaca reports only the current {}, so past days can't be compared with what the account could cover then.</p>{}</figure>",
                SMA,
                table(&th, "t_regt_days", &[])
            ));
        }
        self.section("regt", "Reg T", parts.concat());
    }

    /// The Reg T tab's tiles (the Overview tab shows the first two): what today's purchases and open
    /// orders require at the close, the SMA, and what they leave of it.
    pub fn regt_tiles(&mut self) -> Vec<(String, String, String)> {
        let a = self.a;
        let today = self.today();
        let done = by_day(&a.ledger.events, &a.bundle.positions).into_iter().find(|d| d.date == Some(today)).unwrap_or_default();
        let acct = a.bundle.account.as_ref();
        let sma = acct.and_then(|x| crate::jv::ff(x, "sma"));
        let asof = acct.map(|x| crate::jv::s(x, "balance_asof")).filter(|s| !s.is_empty());
        let (_, needs) = self.regt_orders();
        let open_need: f64 = needs.iter().map(|n| n.0).sum();
        let unpriced: usize = needs.iter().map(|n| n.2).sum();
        let stock = if done.stock_cost > 0.0 { format!(" · stock bought {} needs {}", money(done.stock_cost, false, 2), money(done.stock_req, false, 2)) } else { String::new() };
        let left = sma.map(|s| s - done.required() - open_need);
        vec![
            ("Reg T due at today's close".into(), money(done.required(), false, 2), format!("long options {} in full{}", money(done.premium, false, 2), stock)),
            ("Reg T for open orders".into(), money(open_need, false, 2),
                format!("{}{}", match needs.iter().filter(|n| n.1 > 0).count() { 1 => "if the 1 order that buys fills at its limit".to_string(), k => format!("if all {} orders that buy fill at their limits", k) },
                    if unpriced > 0 { format!(" · {} leg{} with no two-sided quote left out", unpriced, if unpriced == 1 { "" } else { "s" }) } else { String::new() })),
            (SMA.into(), sma.map(|v| money(v, false, 2)).unwrap_or_else(|| "–".into()),
                format!("Reg T excess Alpaca reported at the last close{}", asof.map(|d| format!(" (as of {})", d)).unwrap_or_default())),
            ("SMA left if all fill".into(), left.map(|v| money(v, true, 2)).unwrap_or_else(|| "–".into()),
                match left {
                    Some(v) if v < 0.0 => "below zero: expect a Reg T call at the close if it all fills this session".into(),
                    Some(_) => "what today's purchases and open orders leave of the SMA".into(),
                    None => String::new(),
                }),
        ]

    }

    /// Open orders as the Orders tab evaluates them, in the order they were placed, each with what it
    /// requires at the close if it fills (see `order_need_legs`).
    #[allow(clippy::type_complexity)]
    fn regt_orders(&mut self) -> (Vec<O::PendingOrder>, Vec<(f64, usize, usize, Vec<(String, f64, Option<f64>, f64)>)>) {
        let a = self.a;
        let today = self.today();
        let mut allo = O::parse_orders(&a.bundle.orders);
        if !allo.is_empty() {
            let market = self.market().cloned();
            O::evaluate(&mut allo, &a.ledger, &a.open_positions, &a.bundle.option_snapshots, &|u| spot_from(a, u), today, market.as_ref());
        }
        allo.sort_by_key(|o| o.submitted.map(|s| s.timestamp_micros()).unwrap_or(0));
        let held: HashMap<&str, f64> = a.open_positions.iter().map(|p| (p.symbol.as_str(), p.qty)).collect();
        let needs = allo.iter().map(|o| order_need_legs(o, &a.bundle.option_snapshots, &held, &a.bundle.positions)).collect();
        (allo, needs)
    }
}
