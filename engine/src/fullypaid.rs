//! What a day's purchases require under Reg T at that day's close.
//!
//! Long options have no loan value, so Reg T requires each one bought to be paid in full; stock bought
//! (including shares delivered by an assigned put or an exercised call) needs its initial margin, 50%
//! of the cost (all of it for a stock that isn't marginable). At the close the requirement counts every
//! purchase that day, including the ones sold again before the close. This module adds up, per trading
//! day (New York date), what each day's buys opened, and how much of the option premium was still
//! held at that day's close.

use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDate;

use serde_json::Value;

use crate::analysis::OpenPos;
use crate::jv;
use crate::ledger::{Event, Kind, EPS};
use crate::orders::{parse_orders, PendingOrder};

/// One long option buy that opened (part of) a long position.
#[derive(Clone, Debug, PartialEq)]
pub struct LongBuy {
    pub symbol: String,
    /// contracts that opened a long position (a buy that first covers a short counts only the rest)
    pub qty: f64,
    /// price per share
    pub price: f64,
    /// premium paid for those contracts: qty × price × multiplier
    pub premium: f64,
}

/// One trading day's long option buys.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Day {
    pub date: Option<NaiveDate>,
    pub buys: Vec<LongBuy>,
    /// contracts bought that day
    pub contracts: f64,
    /// premium of every long contract opened that day
    pub premium: f64,
    /// of which still held at that day's close (each contract's long position at the close, up to what
    /// the day's buys opened, at the day's average buy price)
    pub held_contracts: f64,
    pub held_premium: f64,
    /// of which sold again the same day
    pub closed_contracts: f64,
    pub closed_premium: f64,
    /// stock bought that day (trades, and shares delivered by an assignment or exercise): its cost, and
    /// the initial margin it needs
    pub stock_cost: f64,
    pub stock_req: f64,
}

impl Day {
    /// What the day's purchases require at the close: long options in full, stock at its initial margin.
    pub fn required(&self) -> f64 {
        self.premium + self.stock_req
    }
}

/// Reg T initial margin rate for buying `sym`: 50%, or 100% when Alpaca lists it as not marginable
/// (as far as the open positions tell).
pub fn stock_rate(sym: &str, raw_positions: &[Value]) -> f64 {
    let not = raw_positions.iter().any(|p| jv::s(p, "symbol") == sym && p.get("asset_marginable").and_then(|v| v.as_bool()) == Some(false));
    if not {
        1.0
    } else {
        0.5
    }
}

/// Every trading day with long option buys, oldest first.
pub fn by_day(events: &[Event], raw_positions: &[Value]) -> Vec<Day> {
    let mut shares: HashMap<String, f64> = HashMap::new();
    let mut pos: HashMap<String, f64> = HashMap::new();
    let mut days: BTreeMap<NaiveDate, Day> = BTreeMap::new();
    // per day and contract: (contracts opened long, premium, position at the day's last event)
    let mut per: BTreeMap<NaiveDate, BTreeMap<String, (f64, f64, f64, f64)>> = BTreeMap::new();
    for e in events.iter().filter(|e| !e.is_option && matches!(e.kind, Kind::Trade | Kind::Delivery | Kind::Split | Kind::TransferIn)) {
        let before = shares.get(&e.symbol).copied().unwrap_or(0.0);
        shares.insert(e.symbol.clone(), before + e.qty);
        if matches!(e.kind, Kind::Trade | Kind::Delivery) && e.qty > EPS {
            // a buy first covers a short position, the rest is a purchase
            let bought = (e.qty - (-before).max(0.0)).max(0.0);
            if bought > EPS {
                let d = e.ny_date();
                let day = days.entry(d).or_default();
                day.date = Some(d);
                let cost = bought * e.price * e.multiplier;
                day.stock_cost += cost;
                day.stock_req += cost * stock_rate(&e.symbol, raw_positions);
            }
        }
    }
    for e in events.iter().filter(|e| e.is_option && (e.kind.is_position() || e.kind == Kind::OptAdjust)) {
        let before = pos.get(&e.symbol).copied().unwrap_or(0.0);
        let after = before + e.qty;
        pos.insert(e.symbol.clone(), after);
        let d = e.ny_date();
        if e.kind == Kind::Trade && e.qty > EPS {
            // a buy first covers a short position, the rest opens (or adds to) a long one
            let opened = (e.qty - (-before).max(0.0)).max(0.0);
            if opened > EPS {
                let premium = opened * e.price * e.multiplier;
                let day = days.entry(d).or_default();
                day.date = Some(d);
                day.buys.push(LongBuy { symbol: e.symbol.clone(), qty: opened, price: e.price, premium });
                let p = per.entry(d).or_default().entry(e.symbol.clone()).or_insert((0.0, 0.0, 0.0, 0.0));
                p.0 += opened;
                p.1 += premium;
                p.3 = e.multiplier;
            }
        }
        if let Some(p) = per.get_mut(&d).and_then(|m| m.get_mut(&e.symbol)) {
            p.2 = after;
        }
    }
    for (d, m) in per {
        let day = days.get_mut(&d).unwrap();
        for (_, (opened, premium, at_close, _)) in m {
            let held = at_close.max(0.0).min(opened);
            let avg = if opened > EPS { premium / opened } else { 0.0 };
            day.contracts += opened;
            day.premium += premium;
            day.held_contracts += held;
            day.held_premium += held * avg;
            day.closed_contracts += opened - held;
            day.closed_premium += (opened - held) * avg;
        }
    }
    days.into_values().collect()
}

/// What one open order would require at the close if it filled: bought option legs that open positions
/// in full, at the leg's ask (its last trade when it has no quote), and a stock buy at its limit × the
/// initial margin rate. Returns (requirement, legs counted, option legs with no price).
pub fn order_need(o: &PendingOrder, snapshots: &Value, held: &HashMap<&str, f64>, raw_positions: &[Value]) -> (f64, usize, usize) {
    let (mut need, mut n, mut unpriced) = (0.0, 0, 0);
    let short_of = |sym: &str| (-held.get(sym).copied().unwrap_or(0.0)).max(0.0);
    if !o.is_option {
        if let [l] = o.legs.as_slice() {
            let q = (o.units - short_of(&l.symbol)).max(0.0);
            if let (true, true, Some(p)) = (l.ratio > 0.0 && l.intent != "close", q > EPS, o.net.filter(|p| *p > 0.0)) {
                n += 1;
                need += q * p * stock_rate(&l.symbol, raw_positions);
            }
        }
        return (need, n, unpriced);
    }
    for l in o.legs.iter().filter(|l| l.ratio > 0.0 && l.is_option() && l.intent != "close") {
        let q = l.ratio * o.units;
        // a buy on a contract held short closes it first (when the leg doesn't say which it does)
        let q = if l.intent == "open" { q } else { (q - short_of(&l.symbol)).max(0.0) };
        if q <= EPS {
            continue;
        }
        n += 1;
        let snap = snapshots.get(&l.symbol);
        let ask = snap.and_then(|s| s.get("latestQuote")).and_then(|q| jv::ff(q, "ap")).filter(|v| *v > 0.0);
        let last = snap.and_then(|s| s.get("latestTrade")).and_then(|t| jv::ff(t, "p")).filter(|v| *v > 0.0);
        match ask.or(last) {
            Some(p) => need += q * p * 100.0,
            None => unpriced += 1,
        }
    }
    (need, n, unpriced)
}

/// `order_need` summed over every open order.
pub fn open_order_need(raw_orders: &[Value], snapshots: &Value, open_positions: &[OpenPos], raw_positions: &[Value]) -> (f64, usize, usize) {
    let held: HashMap<&str, f64> = open_positions.iter().map(|p| (p.symbol.as_str(), p.qty)).collect();
    parse_orders(raw_orders).iter().map(|o| order_need(o, snapshots, &held, raw_positions)).fold((0.0, 0, 0), |a, b| (a.0 + b.0, a.1 + b.1, a.2 + b.2))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::from_ny;

    fn ev(seq: usize, d: (i32, u32, u32), h: u32, kind: Kind, sym: &str, qty: f64, px: f64) -> Event {
        let mut e = blank();
        e.seq = seq;
        e.time = from_ny(NaiveDate::from_ymd_opt(d.0, d.1, d.2).unwrap(), h, 0, 0);
        e.kind = kind;
        e.symbol = sym.into();
        e.is_option = crate::occ::parse_occ(sym).is_some();
        e.qty = qty;
        e.price = px;
        e.multiplier = if e.is_option { 100.0 } else { 1.0 };
        e
    }
    fn blank() -> Event {
        let v = serde_json::json!([{"activity_type": "FILL", "transaction_time": "2020-01-02T15:00:00Z", "symbol": "XYZ", "side": "buy", "qty": "1", "price": "1"}]);
        crate::ledger::normalize(v.as_array().unwrap()).into_iter().next().unwrap()
    }

    const C: &str = "XYZ300117C00050000";
    const P: &str = "XYZ300117P00045000";

    #[test]
    fn open_orders_need_their_bought_legs_at_the_ask() {
        let orders = serde_json::json!([
            {"id": "a", "order_class": "mleg", "type": "limit", "qty": "2", "filled_qty": "0", "limit_price": "0.5", "status": "new",
             "legs": [{"symbol": C, "side": "buy", "position_intent": "buy_to_open", "ratio_qty": "1"},
                      {"symbol": "XYZ300117C00055000", "side": "sell", "position_intent": "sell_to_open", "ratio_qty": "1"}]},
            {"id": "c", "order_class": "simple", "type": "limit", "symbol": "XYZ", "side": "buy", "qty": "10", "filled_qty": "0", "limit_price": "20", "status": "new", "position_intent": "buy_to_open"},
            {"id": "b", "order_class": "simple", "type": "limit", "symbol": P, "side": "buy", "qty": "1", "filled_qty": "0", "limit_price": "0.4", "status": "new", "position_intent": "buy_to_close"}
        ]);
        let snaps = serde_json::json!({C: {"latestQuote": {"bp": 1.0, "ap": 1.2}}, P: {"latestQuote": {"bp": 0.3, "ap": 0.4}}});
        let (need, n, unpriced) = open_order_need(orders.as_array().unwrap(), &snaps, &[], &[]);
        assert_eq!((n, unpriced), (2, 0));
        assert!((need - 340.0).abs() < 1e-9);
    }

    #[test]
    fn assigned_put_shares_need_initial_margin() {
        let evs = vec![
            ev(0, (2030, 1, 2), 10, Kind::Trade, P, 1.0, 0.75),
            ev(1, (2030, 1, 2), 16, Kind::Delivery, "XYZ", 100.0, 45.0),
            ev(2, (2030, 1, 2), 18, Kind::Trade, "XYZ", -1.0, 44.0),
        ];
        let d = by_day(&evs, &[]);
        assert_eq!(d.len(), 1);
        assert!((d[0].stock_cost - 4500.0).abs() < 1e-9);
        assert!((d[0].required() - (75.0 + 2250.0)).abs() < 1e-9);
        let not_marginable = serde_json::json!([{"symbol": "XYZ", "asset_marginable": false}]);
        let d = by_day(&evs, not_marginable.as_array().unwrap());
        assert!((d[0].required() - (75.0 + 4500.0)).abs() < 1e-9);
    }

    #[test]
    fn same_day_round_trip_still_counts() {
        let evs = vec![
            ev(0, (2030, 1, 2), 10, Kind::Trade, C, 2.0, 1.50),
            ev(1, (2030, 1, 2), 14, Kind::Trade, C, -2.0, 1.80),
        ];
        let d = by_day(&evs, &[]);
        assert_eq!(d.len(), 1);
        assert!((d[0].premium - 300.0).abs() < 1e-9);
        assert!((d[0].closed_premium - 300.0).abs() < 1e-9);
        assert_eq!(d[0].held_contracts, 0.0);
    }

    #[test]
    fn spread_counts_only_the_long_leg_and_held_part() {
        let evs = vec![
            ev(0, (2030, 1, 2), 10, Kind::Trade, C, 1.0, 2.00),
            ev(1, (2030, 1, 2), 10, Kind::Trade, "XYZ300117C00055000", -1.0, 0.80),
            ev(2, (2030, 1, 2), 11, Kind::Trade, P, 3.0, 0.50),
            ev(3, (2030, 1, 2), 15, Kind::Trade, P, -1.0, 0.60),
        ];
        let d = by_day(&evs, &[]);
        assert!((d[0].premium - 350.0).abs() < 1e-9);
        assert!((d[0].contracts - 4.0).abs() < 1e-9);
        assert!((d[0].held_premium - 300.0).abs() < 1e-9);
        assert!((d[0].closed_premium - 50.0).abs() < 1e-9);
    }

    #[test]
    fn buying_back_a_short_is_not_a_long() {
        let evs = vec![
            ev(0, (2030, 1, 2), 10, Kind::Trade, C, -1.0, 2.00),
            ev(1, (2030, 1, 3), 10, Kind::Trade, C, 3.0, 1.00),
        ];
        let d = by_day(&evs, &[]);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].date, NaiveDate::from_ymd_opt(2030, 1, 3));
        assert!((d[0].contracts - 2.0).abs() < 1e-9);
        assert!((d[0].premium - 200.0).abs() < 1e-9);
    }

    #[test]
    fn selling_an_older_long_does_not_reduce_what_is_held_from_today() {
        let evs = vec![
            ev(0, (2030, 1, 2), 10, Kind::Trade, C, 1.0, 1.00),
            ev(1, (2030, 1, 3), 10, Kind::Trade, C, 1.0, 2.00),
            ev(2, (2030, 1, 3), 12, Kind::Trade, C, -1.0, 2.10),
        ];
        let d = by_day(&evs, &[]);
        assert_eq!(d.len(), 2);
        assert!((d[1].premium - 200.0).abs() < 1e-9);
        assert!((d[1].held_premium - 200.0).abs() < 1e-9);
    }
}
