//! Long options that must be fully paid for at each close.
//!
//! Long options have no loan value, so Reg T requires each one bought to be paid in full. At the
//! close the requirement counts every long option opened that day, including the ones sold again
//! before the close. This module adds up, per trading day (New York date), the premium of the long
//! option contracts each day's buys opened, and how much of it was still held at that day's close.

use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDate;

use serde_json::Value;

use crate::analysis::OpenPos;
use crate::jv;
use crate::ledger::{Event, Kind, EPS};
use crate::orders::parse_orders;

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
}

/// Every trading day with long option buys, oldest first.
pub fn by_day(events: &[Event]) -> Vec<Day> {
    let mut pos: HashMap<String, f64> = HashMap::new();
    let mut days: BTreeMap<NaiveDate, Day> = BTreeMap::new();
    // per day and contract: (contracts opened long, premium, position at the day's last event)
    let mut per: BTreeMap<NaiveDate, BTreeMap<String, (f64, f64, f64, f64)>> = BTreeMap::new();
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

/// What the bought legs of open orders that open positions would need if they filled: contracts ×
/// the leg's ask (its last trade when it has no quote) × 100. Returns (premium, legs, legs with no price).
pub fn open_order_need(raw_orders: &[Value], snapshots: &Value, open_positions: &[OpenPos]) -> (f64, usize, usize) {
    let held: HashMap<&str, f64> = open_positions.iter().map(|p| (p.symbol.as_str(), p.qty)).collect();
    let (mut need, mut n, mut unpriced) = (0.0, 0, 0);
    for o in parse_orders(raw_orders).iter().filter(|o| o.is_option) {
        for l in o.legs.iter().filter(|l| l.ratio > 0.0 && l.is_option() && l.intent != "close") {
            let q = l.ratio * o.units;
            // a buy on a contract held short closes it first (when the leg doesn't say which it does)
            let q = if l.intent == "open" { q } else { (q - (-held.get(l.symbol.as_str()).copied().unwrap_or(0.0)).max(0.0)).max(0.0) };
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
    }
    (need, n, unpriced)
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
            {"id": "b", "order_class": "simple", "type": "limit", "symbol": P, "side": "buy", "qty": "1", "filled_qty": "0", "limit_price": "0.4", "status": "new", "position_intent": "buy_to_close"}
        ]);
        let snaps = serde_json::json!({C: {"latestQuote": {"bp": 1.0, "ap": 1.2}}, P: {"latestQuote": {"bp": 0.3, "ap": 0.4}}});
        let (need, n, unpriced) = open_order_need(orders.as_array().unwrap(), &snaps, &[]);
        assert_eq!((n, unpriced), (1, 0));
        assert!((need - 240.0).abs() < 1e-9);
    }

    #[test]
    fn same_day_round_trip_still_counts() {
        let evs = vec![
            ev(0, (2030, 1, 2), 10, Kind::Trade, C, 2.0, 1.50),
            ev(1, (2030, 1, 2), 14, Kind::Trade, C, -2.0, 1.80),
        ];
        let d = by_day(&evs);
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
        let d = by_day(&evs);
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
        let d = by_day(&evs);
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
        let d = by_day(&evs);
        assert_eq!(d.len(), 2);
        assert!((d[1].premium - 200.0).abs() < 1e-9);
        assert!((d[1].held_premium - 200.0).abs() < 1e-9);
    }
}
