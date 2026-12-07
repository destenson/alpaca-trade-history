//! Open (unfilled) orders: what each opening option order would do if it filled.

use std::collections::HashMap;

use chrono::NaiveDate;
use serde_json::{json, Value};

use crate::interpret::{evaluate as eval_group, grid, name_group, Greeks, Unit, STOCK};
use crate::jv;
use crate::ledger::{classify, Combo, Ledger};
use crate::occ::{parse_occ, underlying_of};
use crate::optmath::{payoff_curves, LegIn};
use crate::reprice::{self as rp, LegModel, Market};
use crate::util::{self, linspace, round_dp, Ts};

use crate::analysis::OpenPos;

const DONE: [&str; 9] = ["filled", "canceled", "expired", "replaced", "rejected", "stopped", "suspended", "done_for_day", "pending_cancel"];

#[derive(Clone, Debug)]
pub struct OrderLeg {
    pub symbol: String,
    pub ratio: f64,
    pub intent: String,
    pub bid: Option<f64>,
    pub ask: Option<f64>,
    pub iv: Option<f64>,
    pub greeks: Greeks,
    pub model: Option<LegModel>,
    /// the error band of its model price (``rp::model_band``), per share; None at Last trade
    pub model_band: Option<f64>,
}

impl OrderLeg {
    pub fn is_option(&self) -> bool {
        parse_occ(&self.symbol).is_some()
    }
    pub fn mid(&self) -> Option<f64> {
        let t = |x: Option<f64>| x.filter(|v| *v != 0.0);
        match (t(self.bid), t(self.ask)) {
            (Some(b), Some(a)) => Some((b + a) / 2.0),
            (b, a) => a.or(b),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct OrderCurves {
    pub x: Vec<f64>,
    pub expiry: Vec<f64>,
    pub today: Vec<f64>,
    pub position: Option<Vec<f64>>,
    pub combined: Option<Vec<f64>>,
    pub combined_today: Option<Vec<f64>>,
    /// ``today``'s error band at each price (Model: Kalman filter; see ``band_open``)
    pub today_band: Option<Vec<f64>>,
    pub pos_max_loss: f64,
    pub pos_max_gain: f64,
    pub comb_max_loss: f64,
    pub comb_max_gain: f64,
    pub comb_breakevens: Vec<f64>,
    pub comb_zones: Vec<(f64, f64)>,
}

#[derive(Clone, Debug)]
pub struct ModelPayload {
    /// strike, call (1) or put (0), quantity ×100, years, volatility, the volatility's standard error
    pub legs: Vec<[f64; 6]>,
    pub shares: f64,
    pub cost: f64,
}

impl ModelPayload {
    pub fn to_json(&self) -> Value {
        json!({"legs": self.legs.iter().map(|l| json!([l[0], l[1] as i64, l[2], l[3], l[4], l[5]])).collect::<Vec<_>>(),
               "shares": self.shares, "cost": self.cost})
    }
}

#[derive(Clone, Debug)]
pub struct OrderModel {
    pub order: ModelPayload,
    pub pos: Option<ModelPayload>,
}

#[derive(Clone, Debug)]
pub struct PendingOrder {
    pub id: String,
    pub submitted: Option<Ts>,
    pub status: String,
    pub order_type: String,
    pub tif: String,
    pub units: f64,
    pub legs: Vec<OrderLeg>,
    pub net: Option<f64>,
    pub net_is_estimate: bool,
    pub stop: Option<f64>,
    pub attached: String,
    pub underlying: String,
    pub is_option: bool,
    pub effect: String,
    pub strategy: String,
    pub spot: Option<f64>,
    pub mid_now: Option<f64>,
    pub natural: Option<f64>,
    /// the legs at their model prices (``rp::model_value``), per unit like ``natural``
    pub model_px: Option<f64>,
    /// ``model_px``'s error band at Model: Kalman filter (the legs' ``model_band`` added up, see ``rp::add_bands``), per unit
    pub model_band: Option<f64>,
    /// the entry price now, as the Pricing setting says (``Market::use_model``): ``model_px`` when pricing at the
    /// model and every leg has one, else ``mid_now``
    pub entry_now: Option<f64>,
    pub entry_is_model: bool,
    pub max_gain: f64,
    pub max_loss: f64,
    pub breakevens: Vec<f64>,
    pub zones: Vec<(f64, f64)>,
    pub pop: Option<f64>,
    pub expiry: Option<NaiveDate>,
    pub curves: Option<OrderCurves>,
    pub est_open: Option<f64>,
    /// ``est_open``'s error band at Model: Kalman filter, per unit
    pub est_band: Option<f64>,
    /// ``pop``'s uncertainty (a standard deviation) at Model: Kalman filter
    pub pop_sd: Option<f64>,
    pub model: Option<OrderModel>,
    pub fill: Option<crate::fillodds::FillOdds>,
    /// none of the option legs has a quote, a trade or an implied volatility yet (e.g. newly listed
    /// contracts before their first session): nothing to estimate prices from
    pub no_market: bool,
    /// no quotes yet, but priced from the stock's own recent (realized) volatility
    pub rv_priced: bool,
}

impl PendingOrder {
    /// no quotes and nothing to estimate a volatility from: payoff only
    pub fn unpriced(&self) -> bool {
        self.no_market && !self.rv_priced
    }
}

impl PendingOrder {
    pub fn mult(&self) -> f64 {
        if self.is_option {
            100.0
        } else {
            1.0
        }
    }
    pub fn legs_label(&self) -> String {
        self.legs
            .iter()
            .map(|l| {
                let q = l.ratio * self.units;
                let what = match parse_occ(&l.symbol) {
                    Some(c) => format!("{} {}{}", c.expiry.format("%m/%d"), util::g(c.strike), c.right),
                    None => format!("{} sh", l.symbol),
                };
                format!("{}{} {}", if q > 0.0 { "+" } else { "−" }, util::g(q.abs()), what)
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn intent(pi: &str) -> String {
    if pi.ends_with("_to_open") {
        "open".into()
    } else if pi.ends_with("_to_close") {
        "close".into()
    } else {
        String::new()
    }
}

pub fn parse_orders(raw: &[Value]) -> Vec<PendingOrder> {
    let mut out = Vec::new();
    for o in raw {
        let status = jv::s(o, "status");
        if DONE.contains(&status.as_str()) {
            continue;
        }
        let qty = jv::ff(o, "qty").unwrap_or(0.0);
        let units = qty - jv::ff(o, "filled_qty").unwrap_or(0.0);
        if units <= 0.0 {
            continue;
        }
        let typ = jv::opt_s(o, "type").or_else(|| jv::opt_s(o, "order_type")).unwrap_or_default();
        let lim = jv::ff(o, "limit_price");
        let stop = jv::ff(o, "stop_price");
        let sub = jv::opt_s(o, "submitted_at").or_else(|| jv::opt_s(o, "created_at"));
        let mk = |legs: Vec<OrderLeg>, net: Option<f64>, attached: String| PendingOrder {
            id: jv::s(o, "id"),
            submitted: sub.as_deref().and_then(rp::ts),
            status: status.clone(),
            order_type: typ.clone(),
            tif: jv::s(o, "time_in_force"),
            units,
            legs,
            net,
            net_is_estimate: false,
            stop,
            attached,
            underlying: String::new(),
            is_option: false,
            effect: "open".into(),
            strategy: String::new(),
            spot: None,
            mid_now: None,
            natural: None,
            model_px: None,
            model_band: None,
            entry_now: None,
            entry_is_model: false,
            max_gain: f64::NAN,
            max_loss: f64::NAN,
            breakevens: vec![],
            zones: vec![],
            pop: None,
            expiry: None,
            curves: None,
            est_open: None,
            est_band: None,
            pop_sd: None,
            model: None,
            fill: None,
            no_market: false,
            rv_priced: false,
        };
        let leg = |sym: String, ratio: f64, it: String| OrderLeg { symbol: sym, ratio, intent: it, bid: None, ask: None, iv: None, greeks: Greeks::default(), model: None, model_band: None };
        if jv::s(o, "order_class") == "mleg" {
            let legs: Vec<OrderLeg> = jv::arr(o.get("legs"))
                .iter()
                .filter(|l| !jv::s(l, "symbol").is_empty())
                .map(|l| {
                    let r = jv::ff(l, "ratio_qty").filter(|v| *v != 0.0).unwrap_or(1.0);
                    leg(jv::s(l, "symbol"), r * if jv::s(l, "side") == "buy" { 1.0 } else { -1.0 }, intent(&jv::s(l, "position_intent")))
                })
                .collect();
            if legs.is_empty() {
                continue;
            }
            out.push(mk(legs, lim, String::new()));
            continue;
        }
        let sym = jv::s(o, "symbol");
        if sym.is_empty() {
            continue;
        }
        let sgn = if jv::s(o, "side") == "buy" { 1.0 } else { -1.0 };
        let price = lim.or(if typ == "stop" { stop } else { None });
        let mut children = Vec::new();
        for l in jv::arr(o.get("legs")) {
            let desc = jv::s(l, "type");
            let p = jv::ff(l, "limit_price").filter(|v| *v != 0.0).or_else(|| jv::ff(l, "stop_price"));
            if let Some(p) = p {
                children.push(format!("{} {} ${}", jv::s(l, "side"), desc, util::commas(p, 2)).trim().to_string());
            }
        }
        out.push(mk(vec![leg(sym, sgn, intent(&jv::s(o, "position_intent")))], price.map(|p| sgn * p), children.join("; ")));
    }
    for po in out.iter_mut() {
        po.underlying = underlying_of(&po.legs[0].symbol);
        po.is_option = po.legs.iter().any(|l| l.is_option());
    }
    out
}

// --------------------------------------------------------------------------------- evaluation
/// How many of the stock's fat-tailed moves the chance of profit counts over (at Model: Kalman filter).
pub const POP_DRAWS: usize = 4000;
/// The chance of profit at ``expiry`` from ``now``: under the distribution the expiration's volatility smile ``sm``
/// prices in (``pricing::smile_cdf``), or with ``pace`` (Model: Kalman filter), the share of the stock's fat-tailed
/// moves to then (``kalman::Pace::moves``) that end in profit. Either way centered where the stock's ``drift`` (the
/// velocity of its daily 72-day moving average, per trading day) takes it.
fn pop(legs: &[LegIn], spot: f64, now: &Ts, expiry: Option<NaiveDate>, sm: &[(f64, f64)], pace: Option<&crate::kalman::Pace>, drift: Option<f64>) -> Option<f64> {
    pop_at(legs, spot, now, expiry, sm, pace, drift, 1.0)
}

/// ``pop`` with the volatility (the smile's, or the fat-tailed moves') scaled by ``k``.
#[allow(clippy::too_many_arguments)]
fn pop_at(legs: &[LegIn], spot: f64, now: &Ts, expiry: Option<NaiveDate>, sm: &[(f64, f64)], pace: Option<&crate::kalman::Pace>, drift: Option<f64>, k: f64) -> Option<f64> {
    let expiry = expiry?;
    if spot == 0.0 {
        return None;
    }
    let t = crate::pricing::years(now, expiry);
    let days = t * rp::TRADING_DAYS;
    let mu = drift.unwrap_or(0.0) * days;
    if let Some(p) = pace {
        let xs: Vec<f64> = p.moves(days, POP_DRAWS, 1).iter().map(|m| spot * (k * m + mu).exp()).collect();
        let y = payoff_curves(legs, spot, now, 0.0, 0.0, &xs).expiry;
        return Some(y.iter().filter(|v| **v > 0.0).count() as f64 / xs.len() as f64);
    }
    let sm: Vec<(f64, f64)> = sm.iter().filter(|p| p.1 > 0.0 && p.1.is_finite()).map(|&(x, v)| (x, v * k)).collect();
    let atm = crate::pricing::vol_at(&sm, spot)?;
    let s = atm * t.sqrt();
    let xs: Vec<f64> = linspace(-6.0 * s, 6.0 * s, 2401).iter().map(|z| spot * (z + mu).exp()).collect();
    let y = payoff_curves(legs, spot, now, 0.0, 0.0, &xs).expiry;
    // kept in order, so no stretch counts below zero where the smile's slope bends the distribution
    let mut cdf: Vec<f64> = xs.iter().map(|x| crate::pricing::smile_cdf(&sm, spot, t, *x, mu)).collect();
    for i in 1..cdf.len() {
        cdf[i] = cdf[i].max(cdf[i - 1]);
    }
    let mut p = 0.0;
    for i in 0..xs.len() - 1 {
        if (y[i] + y[i + 1]) / 2.0 > 0.0 {
            p += cdf[i + 1] - cdf[i];
        }
    }
    Some(p.clamp(0.0, 1.0))
}

/// ``pop``'s uncertainty at Model: Kalman filter (a standard deviation): half the change in it when the volatility
/// is one standard error (``rel``, relative) higher and lower, together with the sampling error of the moves.
#[allow(clippy::too_many_arguments)]
fn pop_sd(p: f64, legs: &[LegIn], spot: f64, now: &Ts, expiry: Option<NaiveDate>, sm: &[(f64, f64)], pace: Option<&crate::kalman::Pace>, drift: Option<f64>, rel: f64) -> Option<f64> {
    let rel = rel.clamp(0.0, 0.9);
    let hi = pop_at(legs, spot, now, expiry, sm, pace, drift, 1.0 + rel)?;
    let lo = pop_at(legs, spot, now, expiry, sm, pace, drift, 1.0 - rel)?;
    let draws = if pace.is_some() { p * (1.0 - p) / POP_DRAWS as f64 } else { 0.0 };
    Some(((hi - lo) / 2.0).hypot(draws.sqrt()))
}

/// The error band of ``today`` (``curve_open``) at each price: the legs' bands (``LegModel::band``, each contract's
/// whole quantity) added up by ``rp::add_bands``. None when no leg has one (Model: Last trade).
pub fn band_open(units: &[&Unit], models: &HashMap<String, LegModel>, xs: &[f64], iv_shift: f64) -> Option<Vec<f64>> {
    let mut q: indexmap::IndexMap<&str, f64> = indexmap::IndexMap::new();
    for u in units {
        if u.symbol != STOCK {
            *q.entry(u.symbol.as_str()).or_insert(0.0) += u.qty;
        }
    }
    if !q.keys().any(|s| models.get(*s).map(|m| m.sd > 0.0).unwrap_or(false)) {
        return None;
    }
    Some(xs.iter().map(|&x| round_dp(rp::add_bands(q.iter().map(|(s, n)| (*s, 100.0 * n * models[*s].band(x, iv_shift)))), 2)).collect())
}

pub fn order_units(po: &PendingOrder) -> Vec<Unit> {
    let mult = po.mult();
    let mut us: Vec<Unit> = po
        .legs
        .iter()
        .map(|l| {
            let q = l.ratio * po.units;
            let m = l.mid().unwrap_or(0.0);
            Unit {
                symbol: if l.is_option() { l.symbol.clone() } else { STOCK.into() },
                qty: q,
                cost: q * mult * m,
                value: q * mult * m,
                greeks: l.greeks.clone(),
                iv: l.iv,
            }
        })
        .collect();
    if let Some(net) = po.net {
        let gap = net * po.units * mult - us.iter().map(|u| u.cost).sum::<f64>();
        let n = us.len() as f64;
        for u in us.iter_mut() {
            u.cost += gap / n;
        }
    }
    us
}

pub fn position_units(open_positions: &[OpenPos], und: &str, snapshots: &Value, today: NaiveDate, market: Option<&Market>) -> Vec<Unit> {
    let mut us = Vec::new();
    for r in open_positions {
        let mv = if r.market_value.is_nan() { 0.0 } else { r.market_value };
        if r.is_option && underlying_of(&r.symbol) == und && parse_occ(&r.symbol).map(|c| c.expiry >= today).unwrap_or(false) {
            let snap = snapshots.get(&r.symbol).unwrap_or(jv::empty_obj());
            us.push(Unit { symbol: r.symbol.clone(), qty: r.qty, cost: r.cost_basis, value: mv, greeks: Greeks::default(), iv: rp::pricing_iv(market, &r.symbol, snap) });
        } else if !r.is_option && r.symbol == und {
            let q = r.qty;
            let lot_q = (100.0 * (q.abs() / 100.0).floor()).copysign(q);
            if lot_q != 0.0 {
                let f = lot_q / q;
                us.push(Unit { symbol: STOCK.into(), qty: lot_q, cost: r.cost_basis * f, value: mv * f, greeks: Greeks::default(), iv: None });
            }
        }
    }
    us
}

fn order_name(units: &[&Unit]) -> String {
    let n = name_group(units);
    if !n.is_empty() {
        return n;
    }
    let mut legs: indexmap::IndexMap<String, f64> = indexmap::IndexMap::new();
    for u in units {
        if u.symbol != STOCK {
            *legs.entry(u.symbol.clone()).or_insert(0.0) += u.qty;
        }
    }
    legs.retain(|_, v| v.abs() > 1e-9);
    if legs.is_empty() {
        return "Stock".into();
    }
    classify(&Combo::bare(legs))
}

pub fn models_for(units: &[&Unit], snapshots: &Value, market: Option<&Market>, und: &str, ivs: &HashMap<String, f64>) -> HashMap<String, LegModel> {
    let mut out = HashMap::new();
    let Some(market) = market else { return out };
    let Some(u) = market.underlyings.get(und) else { return out };
    for un in units {
        if un.symbol != STOCK && !out.contains_key(&un.symbol) {
            let snap = snapshots.get(&un.symbol).unwrap_or(jv::empty_obj());
            if let Some(m) = rp::calibrate(&un.symbol, snap, u, market, ivs.get(und).copied()) {
                out.insert(un.symbol.clone(), m);
            }
        }
    }
    out
}

pub fn curve_open(units: &[&Unit], models: &HashMap<String, LegModel>, xs: &[f64], iv_shift: f64) -> Vec<f64> {
    let base = -units.iter().map(|u| u.cost).sum::<f64>();
    xs.iter()
        .map(|&x| {
            let mut y = base;
            for u in units {
                if u.symbol == STOCK {
                    y += u.qty * x;
                } else {
                    let m = &models[&u.symbol];
                    y += 100.0 * u.qty * rp::bs(x, m.strike, m.t, (m.iv * (1.0 + iv_shift)).max(1e-3), m.right);
                }
            }
            round_dp(y, 2)
        })
        .collect()
}

pub fn model_payload(units: &[&Unit], models: &HashMap<String, LegModel>) -> ModelPayload {
    let mut legs = Vec::new();
    let mut shares = 0.0;
    for u in units {
        if u.symbol == STOCK {
            shares += u.qty;
        } else {
            let m = &models[&u.symbol];
            legs.push([m.strike, if m.right == 'C' { 1.0 } else { 0.0 }, round_dp(100.0 * u.qty, 6), round_dp(m.t, 8), round_dp(m.iv, 6), round_dp(m.sd, 6)]);
        }
    }
    ModelPayload { legs, shares, cost: round_dp(units.iter().map(|u| u.cost).sum(), 4) }
}

fn legs_in(units: &[&Unit]) -> Vec<LegIn> {
    units.iter().filter(|u| u.symbol != STOCK).map(|u| LegIn { symbol: u.symbol.clone(), qty: u.qty, cost: u.cost, iv: u.iv }).collect()
}

pub fn evaluate(
    orders: &mut [PendingOrder],
    ledger: &Ledger,
    open_positions: &[OpenPos],
    snapshots: &Value,
    spot_of: &dyn Fn(&str) -> Option<f64>,
    now: &Ts,
    market: Option<&Market>,
) {
    let today = util::ny_date(now);
    let und_ivs = rp::underlying_ivs(snapshots);
    for po in orders.iter_mut() {
        let units_n = po.units;
        for l in po.legs.iter_mut() {
            let snap = snapshots.get(&l.symbol).unwrap_or(jv::empty_obj());
            let q = snap.get("latestQuote").unwrap_or(jv::empty_obj());
            l.bid = jv::ff(q, "bp").filter(|v| *v != 0.0);
            l.ask = jv::ff(q, "ap").filter(|v| *v != 0.0);
            if l.bid.is_none() && l.ask.is_none() {
                let t = snap.get("latestTrade").and_then(|t| jv::ff(t, "p"));
                l.bid = t;
                l.ask = t;
            }
            l.iv = jv::ff(snap, "impliedVolatility");
            let m = l.ratio * units_n * if l.is_option() { 100.0 } else { 1.0 };
            l.greeks = match jv::obj(snap.get("greeks")).filter(|o| !o.is_empty()) {
                Some(g) => {
                    let v = |k: &str| g.get(k).and_then(jv::float_of).filter(|x| x.is_finite() && *x != 0.0).unwrap_or(0.0) * m;
                    Greeks { delta: Some(v("delta")), theta: Some(v("theta")), vega: Some(v("vega")) }
                }
                None if !l.is_option() => Greeks { delta: Some(m), ..Default::default() },
                None => Greeks::default(),
            };
        }
        po.no_market = po.is_option && po.legs.iter().filter(|l| l.is_option()).all(|l| l.bid.is_none() && l.ask.is_none() && l.iv.is_none());
        let mu = market.and_then(|m| m.underlyings.get(&po.underlying));
        po.rv_priced = po.no_market && !und_ivs.contains_key(&po.underlying) && mu.and_then(|u| u.realized_vol).is_some();
        po.spot = mu.and_then(|u| u.spot).filter(|v| *v != 0.0).or_else(|| spot_of(&po.underlying));
        let mids: Vec<Option<f64>> = po.legs.iter().map(|l| l.mid()).collect();
        if mids.iter().all(|m| m.is_some()) {
            po.mid_now = Some(po.legs.iter().zip(&mids).map(|(l, m)| l.ratio * m.unwrap()).sum());
        }
        let nat = |l: &OrderLeg| if l.ratio > 0.0 { l.ask } else { l.bid };
        if po.legs.iter().all(|l| nat(l).map(|v| v != 0.0).unwrap_or(false)) {
            po.natural = Some(po.legs.iter().map(|l| l.ratio * nat(l).unwrap()).sum());
        }
        // each leg kept within its bid/ask, like the Strategy explorer's scan: no fill happens outside them
        let within = |l: &OrderLeg, v: f64| match (l.bid, l.ask) {
            (Some(b), Some(a)) if a >= b => v.clamp(b, a),
            _ => v,
        };
        po.model_px = market.filter(|_| po.is_option).and_then(|m| po.legs.iter().map(|l| if l.is_option() { rp::model_value(m, &l.symbol).map(|v| l.ratio * within(l, v)) } else { None }).sum());
        if let Some(m) = market.filter(|_| po.model_px.is_some()) {
            for l in po.legs.iter_mut() {
                l.model_band = rp::model_band(m, &l.symbol);
            }
            po.model_band = po.legs.iter().map(|l| l.model_band.map(|b| (l.symbol.as_str(), l.ratio * b))).collect::<Option<Vec<_>>>().map(rp::add_bands);
        }
        po.entry_is_model = po.model_px.is_some() && market.map(|m| m.use_model()).unwrap_or(false);
        po.entry_now = if po.entry_is_model { po.model_px } else { po.mid_now };
        if po.net.is_none() && po.entry_now.is_some() {
            po.net = po.entry_now;
            po.net_is_estimate = true;
        }
        let mut effects: Vec<String> = Vec::new();
        for l in &po.legs {
            let e = if !l.intent.is_empty() {
                l.intent.clone()
            } else {
                let pos: f64 = ledger.open_lots.get(&l.symbol).map(|v| v.iter().map(|x| x.qty).sum()).unwrap_or(0.0);
                if pos != 0.0 && (pos > 0.0) != (l.ratio > 0.0) { "close".into() } else { "open".into() }
            };
            if !effects.contains(&e) {
                effects.push(e);
            }
        }
        po.effect = if effects.len() == 1 { effects[0].clone() } else { "mixed".into() };
        if !po.is_option || po.effect == "close" {
            continue;
        }
        let units = order_units(po);
        let ur: Vec<&Unit> = units.iter().collect();
        po.strategy = order_name(&ur);
        po.expiry = po.legs.iter().filter_map(|l| parse_occ(&l.symbol).map(|c| c.expiry)).min();
        let (Some(spot), Some(_)) = (po.spot.filter(|s| *s != 0.0), po.net) else { continue };
        let pos = position_units(open_positions, &po.underlying, snapshots, today, market);
        let allu: Vec<&Unit> = units.iter().chain(pos.iter()).collect();
        let (xs, risk_xs) = grid(&allu, spot);
        let g = eval_group(&ur, &po.strategy, spot, now, &xs, &risk_xs);
        po.max_gain = g.max_gain;
        po.max_loss = g.max_loss;
        po.breakevens = g.breakevens.clone();
        po.zones = g.zones.clone();
        // the legs' IVs as the Pricing setting says (rp::pricing_iv): their last trades' at the model, else Alpaca's
        let piv = |sym: &str| rp::pricing_iv(market, sym, snapshots.get(sym).unwrap_or(jv::empty_obj())).filter(|v| *v != 0.0 && !v.is_nan());
        let mut ivs: Vec<f64> = po
            .legs
            .iter()
            .filter(|l| l.is_option() && parse_occ(&l.symbol).map(|c| Some(c.expiry) == po.expiry).unwrap_or(false))
            .filter_map(|l| piv(&l.symbol))
            .collect();
        if ivs.is_empty() {
            let mut near: Vec<(f64, NaiveDate)> = Vec::new();
            if let Some(o) = jv::obj(Some(snapshots)) {
                for k in o.keys() {
                    if let Some(c) = parse_occ(k) {
                        if c.underlying == po.underlying {
                            if let Some(iv) = piv(k) {
                                near.push((iv, c.expiry));
                            }
                        }
                    }
                }
            }
            ivs = near.iter().filter(|(_, e)| Some(*e) == po.expiry).map(|x| x.0).collect();
            if ivs.is_empty() {
                ivs = near.iter().map(|x| x.0).collect();
            }
        }
        let iv = if ivs.is_empty() { mu.and_then(|u| u.realized_vol) } else { Some(util::mean(&ivs)) };
        // the expiration's volatility smile: from every strike's last trade in the latest session (``Market::trade_smile``)
        // when at least 3 strikes traded, else from the IVs of the contracts held or ordered there (as the Pricing setting
        // says); with none, flat at the legs' average IV (or the underlying's, or its realized volatility)
        let traded = market.zip(po.expiry).and_then(|(m, e)| m.trade_smile.get(&(po.underlying.clone(), e))).filter(|v| v.len() >= 3).cloned();
        let sm = if let Some(v) = traded { v } else {
            let mut by: std::collections::BTreeMap<i64, (f64, Option<f64>, Option<f64>)> = std::collections::BTreeMap::new();
            if let (Some(o), Some(e)) = (jv::obj(Some(snapshots)), po.expiry) {
                for k in o.keys() {
                    let Some(c) = parse_occ(k).filter(|c| c.underlying == po.underlying && c.expiry == e) else { continue };
                    let Some(v) = piv(k) else { continue };
                    let x = by.entry((c.strike * 1000.0).round() as i64).or_insert((c.strike, None, None));
                    if c.is_call() { x.1 = Some(v) } else { x.2 = Some(v) }
                }
            }
            let sm = crate::pricing::smile(&by.into_values().collect::<Vec<_>>(), spot);
            if sm.is_empty() { iv.filter(|v| *v > 0.0).map(|v| vec![(spot, v)]).unwrap_or_default() } else { sm }
        };
        let pace = market.filter(|m| m.kalman).and(mu).and_then(|u| u.pace.clone());
        let drift = mu.and_then(|u| u.drift);
        po.pop = pop(&legs_in(&ur), spot, now, po.expiry, &sm, pace.as_deref(), drift);
        // at Model: Kalman filter, how uncertain it is: from the stock's filtered pace's error, or (without its bars)
        // the legs' filtered volatilities' errors
        if let (Some(p), Some(m)) = (po.pop, market.filter(|m| m.kalman)) {
            let leg_rel = || {
                let r: Vec<f64> = po.legs.iter().filter_map(|l| m.kf.get(&l.symbol).filter(|(v, _)| *v > 0.0).map(|(v, sd)| sd / v)).collect();
                (!r.is_empty()).then(|| util::mean(&r))
            };
            if let Some(rel) = pace.as_ref().map(|p| p.rel).or_else(leg_rel) {
                po.pop_sd = pop_sd(p, &legs_in(&ur), spot, now, po.expiry, &sm, pace.as_deref(), drift, rel);
            }
        }
        let mut curves = OrderCurves { x: g.curve_x.clone(), expiry: g.curve_expiry.clone(), today: g.curve_today.clone(), ..Default::default() };
        let mut models = HashMap::new();
        if let Some(m) = market.filter(|m| m.underlyings.contains_key(&po.underlying) && !po.unpriced()) {
            models = models_for(&allu, snapshots, Some(m), &po.underlying, &und_ivs);
            for l in po.legs.iter_mut() {
                l.model = models.get(&l.symbol).cloned();
            }
            curves.today = curve_open(&ur, &models, &g.curve_x, 0.0);
            curves.today_band = band_open(&ur, &models, &g.curve_x, 0.0);
            po.est_open = Some(po.legs.iter().filter_map(|l| l.model.as_ref().map(|m| l.ratio * m.value(spot, 0.0))).sum());
            if po.legs.iter().any(|l| l.model.as_ref().map(|m| m.sd > 0.0).unwrap_or(false)) {
                po.est_band = Some(rp::add_bands(po.legs.iter().filter_map(|l| l.model.as_ref().map(|m| (l.symbol.as_str(), l.ratio * m.band(spot, 0.0))))));
            }
            let pr: Vec<&Unit> = pos.iter().collect();
            po.model = Some(OrderModel { order: model_payload(&ur, &models), pos: if pos.is_empty() { None } else { Some(model_payload(&pr, &models)) } });
        }
        if !pos.is_empty() {
            let pr: Vec<&Unit> = pos.iter().collect();
            let cur = eval_group(&pr, "Position", spot, now, &xs, &risk_xs);
            let mut comb = eval_group(&allu, "Position + order", spot, now, &xs, &risk_xs);
            if po.model.is_some() {
                comb.curve_today = curve_open(&allu, &models, &g.curve_x, 0.0);
            }
            curves.position = Some(cur.curve_expiry);
            curves.combined = Some(comb.curve_expiry);
            curves.combined_today = Some(comb.curve_today);
            curves.pos_max_loss = cur.max_loss;
            curves.pos_max_gain = cur.max_gain;
            curves.comb_max_loss = comb.max_loss;
            curves.comb_max_gain = comb.max_gain;
            curves.comb_breakevens = comb.breakevens;
            curves.comb_zones = comb.zones;
        }
        po.curves = Some(curves);
    }
}

pub struct Combined {
    pub curves: OrderCurves,
    pub max_gain: f64,
    pub max_loss: f64,
    pub breakevens: Vec<f64>,
    pub zones: Vec<(f64, f64)>,
    pub net: f64,
    pub spot: f64,
    pub n: usize,
    pub est_open: Option<f64>,
    /// ``est_open``'s error band (whole orders, $) at Model: Kalman filter
    pub est_band: Option<f64>,
    /// the error band (whole orders, $) of the legs at their model prices, at Model: Kalman filter
    pub model_band: Option<f64>,
    pub model: Option<OrderModel>,
}

/// Every order on one underlying filling together (plus the current position).
pub fn combine(orders: &[&PendingOrder], open_positions: &[OpenPos], snapshots: &Value, now: &Ts, market: Option<&Market>) -> Option<Combined> {
    let today = util::ny_date(now);
    let os: Vec<&&PendingOrder> = orders.iter().filter(|o| o.is_option && o.net.is_some() && o.spot.map(|s| s != 0.0).unwrap_or(false)).collect();
    if os.len() < 2 {
        return None;
    }
    let spot = os[0].spot.unwrap();
    let units: Vec<Unit> = os.iter().flat_map(|o| order_units(o)).collect();
    let pos = position_units(open_positions, &os[0].underlying, snapshots, today, market);
    let ur: Vec<&Unit> = units.iter().collect();
    let allu: Vec<&Unit> = units.iter().chain(pos.iter()).collect();
    let (xs, risk_xs) = grid(&allu, spot);
    let g = eval_group(&ur, "All orders", spot, now, &xs, &risk_xs);
    let mut d = Combined {
        curves: OrderCurves { x: g.curve_x.clone(), expiry: g.curve_expiry.clone(), today: g.curve_today.clone(), ..Default::default() },
        max_gain: g.max_gain,
        max_loss: g.max_loss,
        breakevens: g.breakevens.clone(),
        zones: g.zones.clone(),
        net: os.iter().map(|o| o.net.unwrap() * o.units * o.mult()).sum(),
        spot,
        n: os.len(),
        est_open: None,
        est_band: None,
        model_band: None,
        model: None,
    };
    // each contract's whole quantity across the orders (the same contract in two orders moves as one)
    let mut q: indexmap::IndexMap<&str, (f64, Option<f64>)> = indexmap::IndexMap::new();
    for o in &os {
        for l in &o.legs {
            let e = q.entry(l.symbol.as_str()).or_insert((0.0, l.model_band));
            e.0 += l.ratio * o.units * o.mult();
        }
    }
    if os.iter().all(|o| o.model_band.is_some()) {
        d.model_band = Some(rp::add_bands(q.iter().map(|(s, (n, b))| (*s, n * b.unwrap_or(0.0)))));
    }
    let mut models = HashMap::new();
    if let Some(m) = market.filter(|m| m.underlyings.contains_key(&os[0].underlying) && !os.iter().any(|o| o.unpriced())) {
        models = models_for(&allu, snapshots, Some(m), &os[0].underlying, &rp::underlying_ivs(snapshots));
        d.curves.today = curve_open(&ur, &models, &g.curve_x, 0.0);
        d.curves.today_band = band_open(&ur, &models, &g.curve_x, 0.0);
        d.est_band = d.curves.today_band.as_ref().map(|_| {
            rp::add_bands(q.iter().filter_map(|(s, (n, _))| models.get(*s).map(|m| (*s, n * m.band(spot, 0.0)))))
        });
        d.est_open = Some(os.iter().filter_map(|o| o.est_open.map(|e| e * o.units * o.mult())).sum());
        let pr: Vec<&Unit> = pos.iter().collect();
        d.model = Some(OrderModel { order: model_payload(&ur, &models), pos: if pos.is_empty() { None } else { Some(model_payload(&pr, &models)) } });
    }
    if !pos.is_empty() {
        let pr: Vec<&Unit> = pos.iter().collect();
        let cur = eval_group(&pr, "Position", spot, now, &xs, &risk_xs);
        let mut comb = eval_group(&allu, "Position + orders", spot, now, &xs, &risk_xs);
        if !models.is_empty() {
            comb.curve_today = curve_open(&allu, &models, &g.curve_x, 0.0);
        }
        d.curves.position = Some(cur.curve_expiry);
        d.curves.combined = Some(comb.curve_expiry);
        d.curves.combined_today = Some(comb.curve_today);
        d.curves.comb_max_loss = comb.max_loss;
        d.curves.comb_max_gain = comb.max_gain;
        d.curves.comb_breakevens = comb.breakevens;
        d.curves.comb_zones = comb.zones;
    }
    Some(d)
}
