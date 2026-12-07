//! Daily account equity rebuilt from the activity ledger, with open positions at a fair value instead of
//! Alpaca's marks (which can put option legs at the closing side of a wide quote).
//!
//! Each day's equity is the cash every activity up to that day's close adds up to, plus what was held at
//! that close: shares at the day's unadjusted close, option contracts at the day's closing trade when they
//! traded, otherwise at Black-Scholes on the underlying's close with the volatility implied by the
//! contract's most recent print (a daily close or one of the account's own fills). The last day uses the
//! live values of the open positions (option quote mids), the same as the Positions tab. Closed positions
//! need nothing: their fills are already in the cash.

use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDate;
use serde_json::Value;

use crate::analysis::{Bundle, OpenPos};
use crate::jv;
use crate::ledger::{Kind, Ledger};
use crate::occ::{parse_occ, Contract};
use crate::reprice::{bs, implied_vol, years};
use crate::util::{self, ny_date};

type Series = BTreeMap<NaiveDate, f64>;

fn series(v: &Value, sym: &str) -> Series {
    let mut m = Series::new();
    for b in jv::arr(v.get(sym)) {
        let (Some(t), Some(c)) = (util::parse_ts(&jv::s(b, "t")), jv::f(b, "c")) else { continue };
        if c.is_finite() && c > 0.0 {
            m.insert(ny_date(&t), c);
        }
    }
    m
}

fn at_or_before(s: &Series, d: NaiveDate) -> Option<f64> {
    s.range(..=d).next_back().map(|(_, v)| *v)
}

fn bounds(c: &Contract, s: f64) -> (f64, f64) {
    if c.is_call() {
        ((s - c.strike).max(0.0), s)
    } else {
        ((c.strike - s).max(0.0), c.strike)
    }
}

struct Opt {
    c: Contract,
    /// closing trade of each day it traded
    closes: Series,
    /// implied volatility of each print (daily closes and the account's own fills), by day
    ivs: Series,
}

pub struct Rebuilt {
    pub equity: Vec<f64>,
    /// rebuilt cash minus the cash Alpaca reports now (should be ~0)
    pub cash_gap: Option<f64>,
}

/// ``dates``: the equity curve's days, oldest first. Returns None when the bundle has no unadjusted
/// stock closes (data downloaded by an older version of the app): the curve then stays on Alpaca's equity.
pub fn rebuild(dates: &[NaiveDate], ledger: &Ledger, b: &Bundle, open_pos: &[OpenPos]) -> Option<Rebuilt> {
    if !b.raw_bars.is_object() || dates.is_empty() {
        return None;
    }
    // cash at the end of each day with activity
    let mut cash_by: Series = Series::new();
    let mut run = 0.0;
    for e in &ledger.events {
        run += e.cash;
        cash_by.insert(e.ny_date(), run);
    }

    let mut stocks: HashMap<String, Series> = HashMap::new();
    let mut stock = |sym: &str| -> Series {
        stocks
            .entry(sym.to_string())
            .or_insert_with(|| {
                let raw = series(&b.raw_bars, sym);
                if raw.is_empty() {
                    series(&b.bars, sym)
                } else {
                    raw
                }
            })
            .clone()
    };

    // every option contract ever held, with its prints
    let mut opts: HashMap<String, Opt> = HashMap::new();
    for e in &ledger.events {
        if !e.is_option || opts.contains_key(&e.symbol) {
            continue;
        }
        let Some(c) = parse_occ(&e.symbol) else { continue };
        let closes = series(&b.option_bars, &e.symbol);
        let und = stock(&c.underlying);
        let mut ivs = Series::new();
        let add = |d: NaiveDate, px: f64, ivs: &mut Series| {
            let Some(s) = at_or_before(&und, d) else { return };
            let t = years(&crate::hours::regular_close(d), c.expiry);
            if let Some(v) = implied_vol(px, s, c.strike, t, c.right) {
                ivs.insert(d, v);
            }
        };
        for f in ledger.events.iter().filter(|f| f.kind == Kind::Trade && f.symbol == e.symbol && f.price > 0.0) {
            add(f.ny_date(), f.price, &mut ivs);
        }
        for (d, px) in &closes {
            add(*d, *px, &mut ivs);
        }
        opts.insert(e.symbol.clone(), Opt { c, closes, ivs });
    }

    let option_value = |o: &Opt, d: NaiveDate, s: f64| -> f64 {
        let (lo, hi) = bounds(&o.c, s);
        if d >= o.c.expiry {
            return lo;
        }
        if let Some(px) = o.closes.get(&d) {
            return px.clamp(lo, hi);
        }
        let iv = o.ivs.range(..=d).next_back().or_else(|| o.ivs.iter().next()).map(|(_, v)| *v);
        match iv {
            Some(v) => bs(s, o.c.strike, years(&crate::hours::regular_close(d), o.c.expiry), v, o.c.right).clamp(lo, hi),
            // no print ever implied a volatility: the last price seen, kept within what the contract can be worth
            None => at_or_before(&o.closes, d).unwrap_or(lo).clamp(lo, hi),
        }
    };

    let last = dates.len() - 1;
    let live: f64 = open_pos.iter().map(|p| p.market_value).sum();
    let live_ok = !open_pos.is_empty() && live.is_finite() || b.positions.is_empty();
    let mut equity = Vec::with_capacity(dates.len());
    for (i, d) in dates.iter().enumerate() {
        let cash = at_or_before(&cash_by, *d).unwrap_or(0.0);
        let held = ledger.daily_qty.range(..=*d).next_back().map(|(_, v)| v.as_slice()).unwrap_or(&[]);
        if i == last && live_ok {
            equity.push(cash + if open_pos.is_empty() { 0.0 } else { live });
            continue;
        }
        let mut value = 0.0;
        for (sym, qty) in held {
            match opts.get(sym) {
                Some(o) => {
                    let s = at_or_before(&stock(&o.c.underlying), *d).unwrap_or(0.0);
                    value += qty * 100.0 * option_value(o, *d, s);
                }
                None => {
                    let px = at_or_before(&stock(sym), *d).or_else(|| ledger.events.iter().rev().find(|e| &e.symbol == sym && e.ny_date() <= *d && e.price > 0.0).map(|e| e.price));
                    value += qty * px.unwrap_or(0.0);
                }
            }
        }
        equity.push(cash + value);
    }
    let cash_gap = b.account.as_ref().and_then(|a| jv::f(a, "cash")).map(|c| run - c);
    Some(Rebuilt { equity, cash_gap })
}
