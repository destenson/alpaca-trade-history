//! Estimate option prices after the underlying has moved but the option quotes haven't (see the
//! Python original for the method): reference price -> per-leg IV from the quoted mid -> Black-Scholes
//! at the new price and the valuation time, with time counted in trading days.

use std::collections::{BTreeMap, HashMap};

use chrono::{Datelike, Duration, NaiveDate, NaiveTime, Weekday};
use serde_json::Value;

use crate::jv;
use crate::occ::parse_occ;
use crate::optmath::bs_price;
use crate::util::{self, from_ny, from_ny_naive, ny_date, to_ny, Ts};

pub const R: f64 = 0.04;
pub const TRADING_DAYS: f64 = 252.0;
pub const STALE_MOVE: f64 = 0.02;
pub const WIDE: f64 = 1.0;

pub fn ts(s: &str) -> Option<Ts> {
    util::parse_ts(s)
}

pub fn expiry_time(d: NaiveDate) -> Ts {
    from_ny(d, 16, 0, 0)
}

// ---------------------------------------------------------------------------------- calendar
fn easter(y: i32) -> NaiveDate {
    let (a, b, c) = (y % 19, y / 100, y % 100);
    let (d, e) = (b / 4, b % 4);
    let g = (8 * b + 13) / 25;
    let h = (19 * a + b - d - g + 15) % 30;
    let (i, k) = (c / 4, c % 4);
    let l = (32 + 2 * e + 2 * i - h - k) % 7;
    let m = (a + 11 * h + 22 * l) / 451;
    let month = (h + l - 7 * m + 114) / 31;
    NaiveDate::from_ymd_opt(y, month as u32, ((h + l - 7 * m + 114) % 31 + 1) as u32).unwrap()
}

fn nth_weekday(y: i32, month: u32, wd: u32, n: u32) -> NaiveDate {
    let d = NaiveDate::from_ymd_opt(y, month, 1).unwrap();
    let off = (wd + 7 - d.weekday().num_days_from_monday()) % 7;
    d + Duration::days((off + 7 * (n - 1)) as i64)
}

fn last_weekday(y: i32, month: u32, wd: u32) -> NaiveDate {
    let next = if month == 12 { NaiveDate::from_ymd_opt(y + 1, 1, 1) } else { NaiveDate::from_ymd_opt(y, month + 1, 1) }.unwrap();
    let d = next - Duration::days(1);
    d - Duration::days(((d.weekday().num_days_from_monday() + 7 - wd) % 7) as i64)
}

fn observed(d: NaiveDate) -> NaiveDate {
    match d.weekday() {
        Weekday::Sat => d - Duration::days(1),
        Weekday::Sun => d + Duration::days(1),
        _ => d,
    }
}

pub fn nyse_holidays(y: i32) -> Vec<NaiveDate> {
    let ymd = |m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
    let mut hs = vec![
        nth_weekday(y, 1, 0, 3),
        nth_weekday(y, 2, 0, 3),
        easter(y) - Duration::days(2),
        last_weekday(y, 5, 0),
        observed(ymd(7, 4)),
        nth_weekday(y, 9, 0, 1),
        nth_weekday(y, 11, 3, 4),
        observed(ymd(12, 25)),
    ];
    if ymd(1, 1).weekday() != Weekday::Sat {
        hs.push(observed(ymd(1, 1)));
    }
    if y >= 2022 {
        hs.push(observed(ymd(6, 19)));
    }
    hs
}

thread_local! {
    static HOL: std::cell::RefCell<HashMap<i32, Vec<NaiveDate>>> = std::cell::RefCell::new(HashMap::new());
}

pub fn is_trading_day(d: NaiveDate) -> bool {
    if d.weekday().num_days_from_monday() >= 5 {
        return false;
    }
    HOL.with(|h| {
        let mut h = h.borrow_mut();
        let v = h.entry(d.year()).or_insert_with(|| nyse_holidays(d.year()));
        !v.contains(&d)
    })
}

/// Trading days between two instants: each non-holiday weekday counts its 24 hours.
pub fn trading_days(t0: &Ts, t1: &Ts) -> f64 {
    if t1 <= t0 {
        return 0.0;
    }
    let (a, b) = (to_ny(t0), to_ny(t1));
    let mut total = 0.0;
    let mut d = a.date();
    while d <= b.date() {
        if is_trading_day(d) {
            let s = a.max(d.and_hms_opt(0, 0, 0).unwrap());
            let e = b.min((d + Duration::days(1)).and_hms_opt(0, 0, 0).unwrap());
            let secs = (e - s).num_microseconds().unwrap_or(0) as f64 / 1e6;
            total += secs.max(0.0) / 86400.0;
        }
        d += Duration::days(1);
    }
    total
}

pub fn years(t0: &Ts, expiry: NaiveDate) -> f64 {
    trading_days(t0, &expiry_time(expiry)).max(60.0 / 86400.0) / TRADING_DAYS
}

pub fn bs(s: f64, k: f64, t: f64, iv: f64, right: char) -> f64 {
    bs_price(s, k, t, iv, right, R)
}

pub fn implied_vol(price: f64, s: f64, k: f64, t: f64, right: char) -> Option<f64> {
    let disc = k * (-R * t).exp();
    let lo_b = if right == 'C' { (s - disc).max(0.0) } else { (disc - s).max(0.0) };
    let hi_b = if right == 'C' { s } else { disc };
    if !(lo_b + 1e-4 < price && price < hi_b) {
        return None;
    }
    let (mut lo, mut hi) = (1e-3, 10.0);
    for _ in 0..100 {
        let m = (lo + hi) / 2.0;
        if bs(s, k, t, m, right) > price {
            hi = m;
        } else {
            lo = m;
        }
    }
    let v = (lo + hi) / 2.0;
    if 1e-3 < v && v < 9.9 {
        Some(v)
    } else {
        None
    }
}

// ------------------------------------------------------------------------------ market state
#[derive(Clone, Debug, Default)]
pub struct Underlying {
    pub symbol: String,
    pub close: Option<f64>,
    pub close_time: Option<Ts>,
    pub last: Option<f64>,
    pub last_time: Option<Ts>,
    pub last_size: Option<f64>,
    pub last_feed: String,
    pub last_ext: bool,
    pub refp: Option<f64>,
    pub spot: Option<f64>,
    pub quote_time: Option<Ts>,
    /// annualized volatility the stock has shown on recent intraday bars (used only when its options
    /// have no quotes or implied volatility yet)
    pub realized_vol: Option<f64>,
    /// the stock's volatility from its bars through a Kalman filter (volatility, relative standard error)
    pub kf_vol: Option<(f64, f64)>,
    /// the same filter's whole answer: its particles, for the fat-tailed moves (see ``kalman::Pace``)
    pub pace: Option<std::rc::Rc<crate::kalman::Pace>>,
    /// at Model: Kalman filter, the stock's drift: the velocity of its daily 72-day moving average (see
    /// ``kalman::ma_drift``), a log move per trading day
    pub drift: Option<f64>,
}

impl Underlying {
    pub fn mv(&self) -> f64 {
        match (self.spot, self.refp) {
            (Some(s), Some(r)) if s != 0.0 && r != 0.0 => s / r - 1.0,
            _ => 0.0,
        }
    }
    pub fn stale(&self) -> bool {
        self.mv().abs() >= STALE_MOVE
    }
}

/// The web app's Pricing setting: what a strategy not traded yet is priced at, for every figure computed from
/// that price. Auto: the model value while the market is closed, the mid while it's open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pricing {
    #[default]
    Auto,
    Mid,
    Model,
}

impl Pricing {
    pub fn parse(s: &str) -> Pricing {
        match s {
            "mid" => Pricing::Mid,
            "model" => Pricing::Model,
            _ => Pricing::Auto,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Market {
    pub is_open: bool,
    /// the Pricing setting (see ``use_model``)
    pub pricing: Pricing,
    pub asof: Ts,
    pub valuation: Ts,
    pub underlyings: BTreeMap<String, Underlying>,
    /// IVs from the contracts' last trades in the latest session (see ``trade_ivs``): the model prices, and
    /// the re-pricing legs while the market is closed
    pub trade_iv: HashMap<String, (f64, &'static str)>,
    /// the header's Model setting at Kalman filter: the model prices use each contract's filtered volatility
    /// (``kf``) in place of its last trade's; the chance of filling simulates the stock at its filtered pace
    /// (``Underlying::pace``), its fat-tailed moves, and fills when the order's natural price, as its quotes move
    /// (``kf_quote``), reaches the limit; and the chance of profit takes the same fat-tailed moves
    pub kalman: bool,
    /// each contract's volatility from the Kalman filters (see ``kalman``) and its standard error
    pub kf: HashMap<String, (f64, f64)>,
    /// how each contract's quotes move (see ``kalman::Track``): its half spread (dollars) and how far a quote's mid
    /// strays from the filter (standard deviation, in volatility)
    pub kf_quote: HashMap<String, (f64, f64)>,
}

impl Market {
    /// Whether entry prices are model values (``model_value``, kept within the bid/ask) rather than mids.
    pub fn use_model(&self) -> bool {
        match self.pricing {
            Pricing::Model => true,
            Pricing::Mid => false,
            Pricing::Auto => !self.is_open,
        }
    }
}

pub fn next_open(now: &Ts) -> Ts {
    let d = to_ny(now);
    let mut cand = d.date().and_time(NaiveTime::from_hms_opt(9, 30, 0).unwrap());
    if d >= cand {
        cand += Duration::days(1);
    }
    while !is_trading_day(cand.date()) {
        cand += Duration::days(1);
    }
    from_ny_naive(cand)
}

pub fn market_state(
    clock: Option<&Value>,
    stock_snapshots: Option<&Value>,
    symbols: &[String],
    quote_times: &HashMap<String, Ts>,
    fallback: &HashMap<String, Option<f64>>,
    now: &Ts,
) -> Market {
    let empty = Value::Null;
    let clock = clock.unwrap_or(&empty);
    let now = jv::opt_s(clock, "timestamp").and_then(|s| ts(&s)).unwrap_or(*now);
    let is_open = if clock.get("is_open").is_some() {
        jv::truthy(clock.get("is_open"))
    } else {
        let d = to_ny(&now);
        let t = d.time();
        d.weekday().num_days_from_monday() < 5 && t >= NaiveTime::from_hms_opt(9, 30, 0).unwrap() && t < NaiveTime::from_hms_opt(16, 0, 0).unwrap()
    };
    let valuation = if is_open { now } else { jv::opt_s(clock, "next_open").and_then(|s| ts(&s)).unwrap_or_else(|| next_open(&now)) };
    let snaps = jv::obj(stock_snapshots);
    let mut out = BTreeMap::new();
    let mut syms: Vec<String> = symbols.to_vec();
    syms.sort();
    syms.dedup();
    for sym in syms {
        let mut u = Underlying { symbol: sym.clone(), quote_time: quote_times.get(&sym).copied(), ..Default::default() };
        if let Some(snaps) = snaps {
            let base = snaps.get("default").filter(|v| jv::truthy(Some(v))).or_else(|| snaps.get("")).and_then(|b| b.get(&sym));
            if let Some(base) = base {
                let bar = base.get("dailyBar").unwrap_or(&empty);
                u.close = jv::fpos(bar, "c");
                if u.close.is_some() {
                    if let Some(t) = ts(&jv::s(bar, "t")) {
                        u.close_time = Some(from_ny(ny_date(&t), 16, 0, 0));
                    }
                }
            }
            for (feed, book) in snaps {
                let tr = book.get(&sym).and_then(|s| s.get("latestTrade")).unwrap_or(&empty);
                let t = ts(&jv::s(tr, "t"));
                let p = jv::fpos(tr, "p");
                if let (Some(p), Some(t)) = (p, t) {
                    if u.last_time.map(|lt| t > lt).unwrap_or(true) {
                        let conds: Vec<String> = jv::arr(tr.get("c")).iter().filter_map(|c| c.as_str().map(String::from)).collect();
                        u.last = Some(p);
                        u.last_time = Some(t);
                        u.last_size = jv::fpos(tr, "s");
                        u.last_feed = if feed.is_empty() || feed == "default" { "primary".into() } else { feed.clone() };
                        u.last_ext = feed == "overnight"
                            || conds.iter().any(|c| c == "T" || c == "U")
                            || u.close_time.map(|ct| t > ct + Duration::minutes(1)).unwrap_or(false);
                    }
                }
            }
        }
        let fb = fallback.get(&sym).copied().flatten();
        if is_open {
            u.refp = u.last.or(u.close).or(fb);
            u.spot = u.refp;
        } else {
            u.refp = u.close.or(fb).or(u.last);
            let after = match (u.last, u.close_time, u.last_time) {
                (Some(l), Some(ct), Some(lt)) if lt > ct + Duration::minutes(1) => Some(l),
                _ => None,
            };
            u.spot = after.or(u.refp);
            if u.close_time.is_none() && u.last.is_some() {
                u.spot = u.last;
            }
        }
        out.insert(sym, u);
    }
    Market { is_open, pricing: Pricing::Auto, asof: now, valuation, underlyings: out, trade_iv: HashMap::new(), kalman: false, kf: HashMap::new(), kf_quote: HashMap::new() }
}

// --------------------------------------------------------------------------------------- legs
#[derive(Clone, Debug)]
pub struct LegModel {
    pub symbol: String,
    pub strike: f64,
    pub right: char,
    pub expiry: NaiveDate,
    pub iv: f64,
    pub iv_source: &'static str,
    pub t: f64,
    /// the volatility's standard error when it comes from the Kalman filters (Model: Kalman filter), else 0
    pub sd: f64,
}

impl LegModel {
    pub fn value(&self, s: f64, iv_shift: f64) -> f64 {
        bs(s, self.strike, self.t, (self.iv * (1.0 + iv_shift)).max(1e-3), self.right)
    }
    /// The value's error band at stock price ``s``: vega times the volatility's standard error (0 without one).
    pub fn band(&self, s: f64, iv_shift: f64) -> f64 {
        if self.sd > 0.0 { vega(s, self.strike, self.t, (self.iv * (1.0 + iv_shift)).max(1e-3), self.right) * self.sd } else { 0.0 }
    }
}

/// Black-Scholes vega (per 1.00 of volatility), by central difference.
pub fn vega(s: f64, k: f64, t: f64, iv: f64, right: char) -> f64 {
    let h = 1e-3;
    (bs(s, k, t, iv + h, right) - bs(s, k, t, (iv - h).max(1e-4), right)) / (iv + h - (iv - h).max(1e-4))
}

/// The error band of a contract's model value (``model_value``) at Model: Kalman filter: vega times its filtered
/// volatility's standard error. None at Last trade, or without a filter for it.
pub fn model_band(market: &Market, sym: &str) -> Option<f64> {
    let c = parse_occ(sym)?;
    let s = market.underlyings.get(&c.underlying)?.spot.filter(|s| *s > 0.0)?;
    let (iv, src) = market.trade_iv.get(sym)?;
    if *src != "Kalman filter" {
        return None;
    }
    let (_, sd) = market.kf.get(sym)?;
    Some(vega(s, c.strike, years(&market.asof, c.expiry), *iv, c.right) * sd).filter(|v| v.is_finite())
}

/// The error band of several contracts together: ``items`` are each contract's symbol and its band times its
/// signed quantity. The contracts of one expiration (on one underlying) move together, their volatilities coming
/// from the same smoothed smile, so their bands add up with their signs (a spread's legs largely offset); different
/// expirations count as independent errors (the square root of the sum of their squares).
pub fn add_bands<S: AsRef<str>>(items: impl IntoIterator<Item = (S, f64)>) -> f64 {
    let mut by: Vec<(Option<(String, NaiveDate)>, f64)> = Vec::new();
    for (sym, b) in items {
        let k = parse_occ(sym.as_ref()).map(|c| (c.underlying, c.expiry));
        match by.iter_mut().find(|x| x.0.is_some() && x.0 == k) {
            Some(x) => x.1 += b,
            None => by.push((k, b)),
        }
    }
    by.iter().map(|x| x.1 * x.1).sum::<f64>().sqrt()
}

pub fn calibrate(symbol: &str, snap: &Value, und: &Underlying, market: &Market, fallback_iv: Option<f64>) -> Option<LegModel> {
    let c = parse_occ(symbol)?;
    let empty = Value::Null;
    let q = snap.get("latestQuote").unwrap_or(&empty);
    let (bid, ask) = (jv::fpos(q, "bp"), jv::fpos(q, "ap"));
    let qt = ts(&jv::s(q, "t")).unwrap_or(market.asof);
    let mut iv = None;
    let mut src = "";
    if let Some((v, s)) = market.trade_iv.get(symbol).filter(|_| market.use_model()) {
        iv = Some(*v);
        src = s;
    }
    if let (Some(b), Some(a), Some(r)) = (bid.filter(|_| iv.is_none()), ask, und.refp) {
        let mid = (b + a) / 2.0;
        if (a - b) / mid <= WIDE {
            let t0 = qt.min(expiry_time(c.expiry));
            iv = implied_vol(mid, r, c.strike, years(&t0, c.expiry), c.right);
            if iv.is_some() {
                src = "quote mid";
            }
        }
    }
    if iv.is_none() {
        if let Some(v) = jv::fpos(snap, "impliedVolatility") {
            iv = Some(v);
            src = "Alpaca IV";
        }
    }
    if iv.is_none() {
        if let Some(v) = fallback_iv.filter(|v| *v != 0.0) {
            iv = Some(v);
            src = "underlying avg";
        }
    }
    if iv.is_none() {
        if let Some(v) = und.realized_vol {
            iv = Some(v);
            src = "realized vol";
        }
    }
    let iv = iv.unwrap_or_else(|| {
        src = "default";
        0.5
    });
    let sd = if src == "Kalman filter" { market.kf.get(symbol).map(|x| x.1).filter(|v| v.is_finite()).unwrap_or(0.0) } else { 0.0 };
    Some(LegModel { symbol: symbol.to_string(), strike: c.strike, right: c.right, expiry: c.expiry, iv, iv_source: src, t: years(&market.valuation, c.expiry), sd })
}

/// Each contract's last trade in the latest session with the stock's price in that trade's minute: (symbol, contract,
/// Some((time, price, stock price)), or None for a contract whose trade is older, or with no stock price for it).
/// ``bars`` and ``trades`` as for ``trade_ivs``.
pub fn trade_prices(market: &Market, bars: &Value, trades: &Value) -> Vec<(String, crate::occ::Contract, Option<(Ts, f64, f64)>)> {
    let mut out = vec![];
    let Some(tr) = jv::obj(Some(trades)) else { return out };
    let mut sess: HashMap<String, Option<(NaiveDate, Vec<(Ts, f64)>)>> = HashMap::new();
    for (sym, t) in tr {
        let Some(c) = parse_occ(sym) else { continue };
        let Some(u) = market.underlyings.get(&c.underlying) else { continue };
        let ses = sess.entry(c.underlying.clone()).or_insert_with(|| {
            let mut b: Vec<(Ts, f64)> = jv::arr(bars.get(&c.underlying)).iter().filter_map(|b| Some((ts(&jv::s(b, "t"))?, jv::fpos(b, "c")?))).collect();
            b.sort_by_key(|x| x.0);
            let d = ny_date(&b.last()?.0);
            b.retain(|x| ny_date(&x.0) == d);
            Some((d, b))
        });
        let (Some((d, b)), Some(p), Some(tt)) = (ses.as_ref(), jv::fpos(t, "p"), ts(&jv::s(t, "t"))) else {
            out.push((sym.clone(), c, None));
            continue;
        };
        if ny_date(&tt) != *d || tt >= expiry_time(c.expiry) {
            out.push((sym.clone(), c, None));
            continue;
        }
        // the stock's close in that trade's minute
        let i = b.partition_point(|x| x.0 <= tt);
        let s0 = if i == 0 {
            None
        } else if tt > b[i - 1].0 + Duration::seconds(60) {
            // a trade after the last bar (recent bars can be missing on free plans): the price now while the
            // market is open, the session close once it has closed
            if market.is_open { u.spot } else { u.close }.or(Some(b[i - 1].1))
        } else {
            Some(b[i - 1].1)
        };
        out.push((sym.clone(), c, s0.map(|s0| (tt, p, s0))));
    }
    out
}

/// Each contract's IV from its last trade in the latest session, solved at the
/// stock's price in that trade's minute (``bars``: underlying -> regular-hours 1-minute closes of the latest
/// session, [{t, c}]; ``trades``: contract -> {p, t}, every strike of the held and ordered expirations).
/// A contract that didn't trade then takes an IV fitted through up to 3 strikes that did on either side (out-of-
/// the-money side, ``fit_iv``); with no traded strike in its expiration it gets nothing and keeps the usual rule.
pub fn trade_ivs(market: &Market, bars: &Value, trades: &Value, want: &[String]) -> HashMap<String, (f64, &'static str)> {
    let mut out = HashMap::new();
    // (underlying, expiry) -> strike -> (call IV, put IV) from trades
    let mut chains: HashMap<(String, NaiveDate), BTreeMap<i64, (f64, Option<f64>, Option<f64>)>> = HashMap::new();
    let mut own: HashMap<String, f64> = HashMap::new();
    for (sym, c, tp) in trade_prices(market, bars, trades) {
        let e = chains.entry((c.underlying.clone(), c.expiry)).or_default().entry((c.strike * 1000.0).round() as i64).or_insert((c.strike, None, None));
        let Some((tt, p, s0)) = tp else { continue };
        if let Some(v) = implied_vol(p, s0, c.strike, years(&tt, c.expiry), c.right) {
            own.insert(sym.clone(), v);
            if c.right == 'C' { e.1 = Some(v) } else { e.2 = Some(v) }
        }
    }
    for sym in want {
        let Some(c) = parse_occ(sym) else { continue };
        if let Some(v) = own.get(sym) {
            out.insert(sym.clone(), (*v, "last trade"));
            continue;
        }
        let (Some(ch), Some(spot)) = (chains.get(&(c.underlying.clone(), c.expiry)), market.underlyings.get(&c.underlying).and_then(|u| u.spot)) else { continue };
        let sm: Vec<(f64, f64)> = ch
            .values()
            .filter_map(|&(k, cv, pv)| {
                let v = if k < spot { pv.or(cv) } else if k > spot { cv.or(pv) } else { match (cv, pv) { (Some(a), Some(b)) => Some((a + b) / 2.0), (a, b) => a.or(b) } };
                v.map(|v| (k, v))
            })
            .collect();
        if let Some(v) = fit_iv(&sm, spot, c.strike) {
            out.insert(sym.clone(), (v, "neighbor strikes' last trades"));
        }
    }
    out
}

/// IV at strike ``k`` for a contract with none of its own, from a smile ``sm`` ((strike, iv) in strike order):
/// the smile's own value at ``k`` when it has one, else a least-squares parabola in ln(strike / spot) through
/// up to 3 strikes below and 3 above (a line through 2, the one IV of 1). With neighbors on one side only, the
/// value is held within their lowest and highest IVs. Same rule as the web app's ``fitIv``.
pub fn fit_iv(sm: &[(f64, f64)], spot: f64, k: f64) -> Option<f64> {
    if let Some(p) = sm.iter().find(|p| (p.0 - k).abs() < 1e-6) {
        return Some(p.1);
    }
    let below: Vec<(f64, f64)> = sm.iter().filter(|p| p.0 < k).copied().collect();
    let above: Vec<(f64, f64)> = sm.iter().filter(|p| p.0 > k).take(3).copied().collect();
    let below = &below[below.len().saturating_sub(3)..];
    let pts: Vec<(f64, f64)> = below.iter().chain(above.iter()).copied().collect();
    if pts.is_empty() || !(spot > 0.0) {
        return None;
    }
    let xs: Vec<f64> = pts.iter().map(|p| (p.0 / spot).ln()).collect();
    let ys: Vec<f64> = pts.iter().map(|p| p.1).collect();
    let x0 = (k / spot).ln();
    let mut iv = if pts.len() == 1 {
        ys[0]
    } else {
        let n = if pts.len() >= 3 { 3 } else { 2 };
        let mut a = vec![vec![0.0; n + 1]; n];
        for (x, y) in xs.iter().zip(&ys) {
            let pw = [1.0, *x, x * x];
            for r in 0..n {
                for c in 0..n {
                    a[r][c] += pw[r] * pw[c];
                }
                a[r][n] += pw[r] * y;
            }
        }
        let mut singular = false;
        for c in 0..n {
            let p = (c..n).max_by(|&i, &j| crate::util::fcmp(a[i][c].abs(), a[j][c].abs())).unwrap_or(c);
            a.swap(c, p);
            if a[c][c].abs() < 1e-14 {
                singular = true;
                break;
            }
            for r in 0..n {
                if r != c {
                    let f = a[r][c] / a[c][c];
                    for j in c..=n {
                        a[r][j] -= f * a[c][j];
                    }
                }
            }
        }
        if singular {
            ys.iter().sum::<f64>() / ys.len() as f64
        } else {
            let co: Vec<f64> = (0..n).map(|i| a[i][n] / a[i][i]).collect();
            co[0] + co[1] * x0 + if n == 3 { co[2] * x0 * x0 } else { 0.0 }
        }
    };
    if below.is_empty() || above.is_empty() {
        let (lo, hi) = ys.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), v| (l.min(*v), h.max(*v)));
        iv = iv.clamp(lo, hi);
    }
    (iv > 0.0 && iv.is_finite()).then_some(iv)
}

/// A contract's model price: Black-Scholes at the stock's latest price, now, with the IV of its last trade in
/// the latest session (``Market::trade_iv``). None without one.
pub fn model_value(market: &Market, sym: &str) -> Option<f64> {
    let c = parse_occ(sym)?;
    let s = market.underlyings.get(&c.underlying)?.spot.filter(|s| *s > 0.0)?;
    let (iv, _) = market.trade_iv.get(sym)?;
    Some(bs(s, c.strike, years(&market.asof, c.expiry), *iv, c.right)).filter(|v| v.is_finite())
}

/// A contract's implied volatility as the Pricing setting says: its last trade's (``Market::trade_iv``, the one its
/// model price uses) when pricing at the model and it has one, else Alpaca's (from the quote).
pub fn pricing_iv(market: Option<&Market>, sym: &str, snap: &Value) -> Option<f64> {
    market.filter(|m| m.use_model()).and_then(|m| m.trade_iv.get(sym)).map(|x| x.0).or_else(|| jv::f(snap, "impliedVolatility"))
}

pub fn underlying_ivs(snapshots: &Value) -> HashMap<String, f64> {
    let mut acc: HashMap<String, Vec<f64>> = HashMap::new();
    if let Some(o) = jv::obj(Some(snapshots)) {
        for (sym, s) in o {
            if let (Some(c), Some(iv)) = (parse_occ(sym), jv::fpos(s, "impliedVolatility")) {
                acc.entry(c.underlying).or_default().push(iv);
            }
        }
    }
    acc.into_iter().map(|(k, v)| (k, v.iter().sum::<f64>() / v.len() as f64)).collect()
}

pub fn quote_times(snapshots: &Value) -> HashMap<String, Ts> {
    let mut out: HashMap<String, Ts> = HashMap::new();
    if let Some(o) = jv::obj(Some(snapshots)) {
        for (sym, s) in o {
            let t = s.get("latestQuote").and_then(|q| ts(&jv::s(q, "t")));
            if let (Some(c), Some(t)) = (parse_occ(sym), t) {
                let e = out.entry(c.underlying).or_insert(t);
                if t > *e {
                    *e = t;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn calendar() {
        assert!(!is_trading_day(util::date_ymd(2026, 11, 26))); // Thanksgiving
        assert!(!is_trading_day(util::date_ymd(2026, 4, 3))); // Good Friday
        assert!(is_trading_day(util::date_ymd(2026, 11, 23)));
        let fri = from_ny(util::date_ymd(2026, 11, 20), 16, 0, 0);
        let mon = from_ny(util::date_ymd(2026, 11, 23), 9, 30, 0);
        let td = trading_days(&fri, &mon);
        assert!((td - (8.0 / 24.0 + 9.5 / 24.0)).abs() < 1e-9, "{}", td);
    }
    #[test]
    fn neighbor_fit() {
        let sm = [(95.0, 0.36), (97.5, 0.34), (100.0, 0.33), (102.5, 0.335), (105.0, 0.345)];
        let mid = fit_iv(&sm, 100.0, 98.75).unwrap();
        assert!(mid > 0.33 && mid < 0.34, "{}", mid);
        assert_eq!(fit_iv(&sm, 100.0, 100.0), Some(0.33));
        // past the last strike: held within the neighbors' range
        let lo = fit_iv(&sm, 100.0, 90.0).unwrap();
        assert!(lo <= 0.36 + 1e-12 && lo >= 0.33, "{}", lo);
        assert_eq!(fit_iv(&[(100.0, 0.3)], 100.0, 90.0), Some(0.3));
        assert_eq!(fit_iv(&[], 100.0, 90.0), None);
    }
    #[test]
    fn pricing_setting() {
        let now = from_ny(util::date_ymd(2026, 11, 23), 12, 0, 0);
        let mut m = market_state(Some(&serde_json::json!({"is_open": true})), None, &[], &HashMap::new(), &HashMap::new(), &now);
        assert_eq!(Pricing::parse("auto"), Pricing::Auto);
        assert_eq!(Pricing::parse(""), Pricing::Auto);
        assert!(!m.use_model());
        m.is_open = false;
        assert!(m.use_model());
        m.pricing = Pricing::parse("mid");
        assert!(!m.use_model());
        m.pricing = Pricing::parse("model");
        m.is_open = true;
        assert!(m.use_model());
    }
    #[test]
    fn iv_follows_pricing() {
        let now = from_ny(util::date_ymd(2026, 11, 23), 12, 0, 0);
        let mut m = market_state(Some(&serde_json::json!({"is_open": true})), None, &[], &HashMap::new(), &HashMap::new(), &now);
        m.trade_iv.insert("XYZ261218P00095000".into(), (0.42, "last trade"));
        let snap = serde_json::json!({"impliedVolatility": 0.30});
        m.pricing = Pricing::Mid;
        assert_eq!(pricing_iv(Some(&m), "XYZ261218P00095000", &snap), Some(0.30));
        m.pricing = Pricing::Model;
        assert_eq!(pricing_iv(Some(&m), "XYZ261218P00095000", &snap), Some(0.42));
        // no last trade: the quote's IV either way
        assert_eq!(pricing_iv(Some(&m), "XYZ261218P00090000", &snap), Some(0.30));
        assert_eq!(pricing_iv(None, "XYZ261218P00095000", &snap), Some(0.30));
    }
}

/// Annualized volatility from a series of intraday closes ([{t, c}, ...], oldest first): the squared log
/// returns between consecutive regular-session bars (overnight gaps included) summed per trading day,
/// times 252.
/// None with fewer than 20 returns.
pub fn realized_vol(bars: &Value) -> Option<f64> {
    // regular-session bars only: thin pre/after-hours prints add noise, and the overnight move still
    // shows up as the return from one session's last bar to the next session's first
    let open = NaiveTime::from_hms_opt(9, 30, 0).unwrap();
    let close = NaiveTime::from_hms_opt(16, 0, 0).unwrap();
    let mut pts: Vec<(Ts, f64)> = jv::arr(Some(bars))
        .iter()
        .filter_map(|b| Some((ts(&jv::s(b, "t"))?, jv::fpos(b, "c")?)))
        .filter(|(t, _)| {
            let n = to_ny(t).time();
            n >= open && n < close
        })
        .collect();
    pts.sort_by_key(|p| p.0);
    if pts.len() < 21 {
        return None;
    }
    let ss: f64 = pts.windows(2).map(|w| (w[1].1 / w[0].1).ln().powi(2)).sum();
    let mut days: Vec<NaiveDate> = pts.iter().map(|p| ny_date(&p.0)).collect();
    days.dedup();
    let v = (ss / days.len() as f64 * 252.0).sqrt();
    (v.is_finite() && v > 0.0).then_some(v)
}
