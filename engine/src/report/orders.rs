//! Orders, Positions and Notes tabs, and the re-pricing input card.

use std::collections::HashMap;

use chrono::NaiveDate;
use serde_json::{json, Value};

use super::{iso, jf, jr, jraw, jvec, leg, lim, pn, slug, spot_from, table, when, Cell, Report, Tbl, GAIN, LOSS, S};
use crate::analysis::Recon;
use crate::ledger::Kind;
use crate::orders::{self as O, PendingOrder};
use crate::reprice as rp;
use crate::util::{self, commas, esc, interp, linspace, money, pct, pyfmt_pct};

pub(super) fn px(v: Option<f64>, est: bool) -> String {
    match v {
        None => "–".into(),
        Some(v) if v.is_nan() => "–".into(),
        Some(v) => format!(
            "${} {}{}",
            commas(v.abs(), 2),
            if v > 0.0 { "debit" } else if v < 0.0 { "credit" } else { "even" },
            if est { " (mkt est.)" } else { "" }
        ),
    }
}

fn rr(o: &PendingOrder) -> f64 {
    if o.max_gain.is_infinite() || o.max_loss.is_infinite() || o.max_loss.is_nan() {
        return f64::NAN;
    }
    // nothing to lose (a $0.00 limit leaves only float dust): unlimited when there's something to gain
    if o.max_loss.abs() < 0.005 {
        return if o.max_gain > 0.005 { f64::INFINITY } else { f64::NAN };
    }
    o.max_gain / -o.max_loss
}
fn rr_text(v: f64, dp: usize) -> String {
    if v.is_infinite() { "unlimited".into() } else { util::num(v, dp) }
}

/// Strategy; orders on contracts with no quotes yet carry a hover note saying how they are priced.
fn strat(o: &PendingOrder) -> Cell {
    if !o.no_market {
        return Cell::s(&o.strategy);
    }
    let how = match o.legs.iter().find_map(|l| l.model.as_ref()).filter(|_| o.rv_priced) {
        Some(m) => format!("Estimates use {}'s own {} realized volatility from its recent 5-minute prices, in place of option-implied volatility.", o.underlying, pyfmt_pct(m.iv, 0, false)),
        None => "Nothing to estimate a value from, so only the payoff at your limit is shown.".into(),
    };
    Cell::Tip(o.strategy.clone(), format!("No quotes yet: these contracts haven't traded. {}", how))
}

/// Rough expected profit: chance of filling × chance of profit × max profit (NaN when any is unknown
/// or the profit is unlimited).
fn exp_profit(o: &PendingOrder) -> f64 {
    match (o.fill.as_ref(), o.pop) {
        (Some(f), Some(p)) if o.max_gain.is_finite() => f.p_fill * p * o.max_gain,
        _ => f64::NAN,
    }
}

/// ``exp_profit``'s uncertainty at Model: Kalman filter, from its chances' (first order).
fn exp_profit_sd(o: &PendingOrder) -> Option<f64> {
    match (o.fill.as_ref(), o.pop, o.pop_sd) {
        (Some(f), Some(p), Some(sp)) if o.max_gain.is_finite() => Some(o.max_gain * (p * f.sd.as_ref()?.p_fill).hypot(f.p_fill * sp)),
        _ => None,
    }
}

/// The limit price, clickable in the app to change it: carries the order id and the reference prices
/// (per spread, debit positive) the change-price popup shows next to the input.
pub(super) fn limit_cell(o: &PendingOrder) -> Cell {
    order_cell(o, px(o.net, o.net_is_estimate), None)
}

/// A reference price (natural, estimate): clicking it opens the change-price popup prefilled with it.
fn price_cell(o: &PendingOrder, v: Option<f64>) -> Cell {
    order_cell(o, px(v, false), v)
}

/// The same clickable price as `order_cell`, for use in running text (the payoff cards' stats line).
fn order_btn(o: &PendingOrder, v: Option<f64>, prefill: Option<f64>, est: bool) -> String {
    match order_cell(o, px(v, est), prefill) {
        Cell::Order(text, id, refs) => format!(
            "<button type=\"button\" class=\"ord-edit\" data-oid=\"{}\" data-ref=\"{}\" title=\"Change this order's limit price\">{}</button>",
            esc(&id), esc(&refs), esc(&text)),
        _ => esc(&px(v, est)),
    }
}

/// Edit, Explore and Cancel buttons for one order: Edit opens the change popup, Explore
/// switches to the Strategy explorer with the order loaded to change it (opening option orders in
/// one expiration, what the explorer can show), Cancel goes to the change popup's cancel confirmation.
/// Shown only inside the web app.
fn order_actions(o: &PendingOrder) -> String {
    let Cell::Order(_, id, refs) = order_cell(o, px(o.net, o.net_is_estimate), None) else { return String::new() };
    let exps: std::collections::BTreeSet<_> = o.legs.iter().filter_map(|l| crate::occ::parse_occ(&l.symbol).map(|c| c.expiry)).collect();
    let explore = if o.is_option && o.legs.iter().all(|l| l.intent == "open") && o.order_type == "limit" && exps.len() == 1 && o.legs.iter().all(|l| crate::occ::parse_occ(&l.symbol).is_some()) {
        format!("<button type=\"button\" class=\"ord-act\" data-act=\"explore\" data-oid=\"{}\" title=\"Open this order in the Strategy explorer to change it\">Explore</button>", esc(&id))
    } else {
        String::new()
    };
    format!(
        "<span class=\"ord-acts\"><button type=\"button\" class=\"ord-act\" data-act=\"edit\" data-oid=\"{0}\" data-ref=\"{1}\" title=\"Change this order's limit price\">Edit</button>{2}<button type=\"button\" class=\"ord-act\" data-act=\"kill\" data-oid=\"{0}\" data-ref=\"{1}\" title=\"Cancel this order at Alpaca\">Cancel</button></span>",
        esc(&id), esc(&refs), explore)
}

pub(super) fn order_cell(o: &PendingOrder, text: String, prefill: Option<f64>) -> Cell {
    if o.id.is_empty() || o.net_is_estimate || o.net.is_none() || text == "–" {
        return Cell::s(text);
    }
    // max loss at the current limit (whole order, negative = a loss; null when undefined), for the
    // popup's buying-power check at a new price
    let ml = if o.max_loss.is_finite() { jr(o.max_loss, 2) } else { Value::Null };
    let refs = json!({"prefill": prefill.map(|v| jr(v, 2)), "maxloss": ml, "label": format!("{} {} · {}", o.underlying, if o.strategy.is_empty() { if o.effect == "close" { "closing order" } else { "order" } } else { o.strategy.as_str() }, o.legs_label()), "mid": o.mid_now.map(jf), "natural": o.natural.map(jf), "est": o.est_open.map(jf)});
    Cell::Order(text, o.id.clone(), refs.to_string())
}

/// A position's unrealized P&L, clickable to close it at a chosen profit: the open single-leg limit order
/// that closes exactly this position (to change it), or a new closing order ("new:p") for it.
fn position_close_cell(a: &crate::analysis::Analysis, p: &crate::analysis::OpenPos, basis: f64, orders: &[PendingOrder]) -> Cell {
    let upl = p.market_value - basis;
    if upl.is_nan() || p.qty == 0.0 || p.qty.fract() != 0.0 {
        return Cell::F(upl);
    }
    let mult = if p.is_option { 100.0 } else { 1.0 };
    let what = if p.is_option { leg(&p.symbol) } else { format!("{} sh", p.symbol) };
    let mut refs = json!({"basis": jr(basis, 2), "target": jr(upl, 2),
        "label": format!("{} close · {}{} {}", p.underlying, if p.qty > 0.0 { "+" } else { "" }, util::g(p.qty), what)});
    if let Some(b) = super::options::partial_bases(a, &[(p.symbol.clone(), p.qty)], basis, p.qty.abs()) {
        refs["bases"] = b;
    }
    let id = match closing_order_of(p, orders) {
        Some(o) => {
            refs["scale"] = jf(o.units * mult);
            o.id.clone()
        }
        None => {
            refs["scale"] = jf(p.qty.abs() * mult);
            let sell = p.qty > 0.0;
            refs["new"] = json!({"qty": p.qty.abs(), "legs": [{"symbol": p.symbol, "side": if sell { "sell" } else { "buy" },
                "position_intent": if sell { "sell_to_close" } else { "buy_to_close" }, "ratio_qty": 1}]});
            if orders.iter().any(|o| o.legs.iter().any(|l| l.symbol == p.symbol && (l.ratio > 0.0) != (p.qty > 0.0))) {
                refs["overlap"] = json!(orders.iter().filter(|o| o.legs.iter().any(|l| l.symbol == p.symbol && (l.ratio > 0.0) != (p.qty > 0.0)))
                    .map(|o| format!("{} at {}", o.legs_label(), px(o.net, false))).collect::<Vec<_>>().join("; "));
            }
            "new:0".to_string()
        }
    };
    Cell::OrderF(upl, id, refs.to_string())
}

/// A position's P&L if filled cell: the P&L if the open limit order that closes exactly this position fills at
/// its limit, clicking it opens the popup on that profit; – without such an order.
fn position_fill_cell(a: &crate::analysis::Analysis, p: &crate::analysis::OpenPos, basis: f64, orders: &[PendingOrder]) -> Cell {
    let Some((o, net)) = closing_order_of(p, orders).and_then(|o| o.net.map(|n| (o, n))) else { return Cell::N };
    let pnl = -net * o.units * p.multiplier - basis;
    match position_close_cell(a, p, basis, orders) {
        Cell::OrderF(_, id, refs) => {
            let mut v: Value = serde_json::from_str(&refs).unwrap_or(json!({}));
            v["target"] = Value::Null;
            v["profit"] = json!(true);
            Cell::OrderF(pnl, id, v.to_string())
        }
        _ => Cell::F(pnl),
    }
}

/// The open limit order that closes exactly this position, if there is one.
fn closing_order_of<'o>(p: &crate::analysis::OpenPos, orders: &'o [PendingOrder]) -> Option<&'o PendingOrder> {
    orders.iter().find(|o| o.order_type == "limit" && o.legs.len() == 1 && o.legs[0].symbol == p.symbol && (o.legs[0].ratio * o.units + p.qty).abs() < 1e-9)
}

/// For an order that only closes positions: the cost basis of what it closes and the dollars per point of
/// price (units × multiplier), with the basis of closing less of it (`bases`), so the popup can work from a target profit; `profit` opens it on that input.
fn with_basis(c: Cell, basis: f64, bases: &Option<Value>, scale: f64, profit: bool) -> Cell {
    match c {
        Cell::Order(t, id, refs) => {
            let mut v: Value = serde_json::from_str(&refs).unwrap_or(json!({}));
            v["basis"] = jr(basis, 2);
            if let Some(b) = bases {
                v["bases"] = b.clone();
            }
            v["scale"] = jf(scale);
            if profit {
                v["profit"] = json!(true);
            }
            Cell::Order(t, id, v.to_string())
        }
        c => c,
    }
}

/// The Mid and Natural columns' headers: marked "(ind)" when the quotes are from Alpaca's indicative feed.
fn quote_cols(a: &crate::analysis::Analysis) -> (&'static str, &'static str) {
    if a.bundle.option_indicative { ("Mid (ind)", "Natural (ind)") } else { ("Mid (quoted)", "Natural") }
}

fn name(o: &PendingOrder) -> String {
    match o.expiry {
        Some(e) => format!("{} {} {}", o.underlying, o.strategy, e.format("%m/%d")),
        None => format!("{} {}", o.underlying, o.strategy),
    }
}

fn edge_est(o: &PendingOrder) -> f64 {
    match (o.est_open, o.net) {
        (Some(e), Some(n)) if !o.net_is_estimate => (e - n) * o.units * o.mult(),
        _ => f64::NAN,
    }
}

fn fill_text(est_unit: Option<f64>, net: f64) -> String {
    let Some(e) = est_unit else { return String::new() };
    let d = e - net;
    if d <= 0.005 {
        "at or through your limit: likely to fill near the open".into()
    } else {
        format!("your limit is ${} better than the estimate: fills only if prices move your way", commas(d, 2))
    }
}

/// Python round() to an integer (half to even).
fn pyround(x: f64) -> f64 {
    x.round_ties_even()
}

impl<'a> Report<'a> {
    pub fn orders(&mut self) {
        let a = self.a;
        let mut allo = O::parse_orders(&a.bundle.orders);
        if allo.is_empty() {
            return;
        }
        let today = self.today();
        let snaps = &a.bundle.option_snapshots;
        let market = self.market().cloned().unwrap();
        O::evaluate(&mut allo, &a.ledger, &a.open_positions, snaps, &|u| spot_from(a, u), &self.now, Some(&market));
        let skipped_close = allo.iter().filter(|o| o.is_option && o.effect == "close").count();
        let skip_note = if skipped_close > 0 {
            format!("<p class=\"note\">Not projected here: {} closing option order{} (take-profits and exits on positions you already hold).</p>", skipped_close, if skipped_close != 1 { "s" } else { "" })
        } else {
            String::new()
        };
        let stock_card = self.stock_orders(&allo);
        let mut opening: Vec<PendingOrder> = allo.into_iter().filter(|o| o.is_option && o.effect != "close").collect();
        if opening.is_empty() {
            self.section("orders", "Orders", format!("{}<p class=\"empty\">No open option strategy orders.</p>{}", stock_card, skip_note));
            return;
        }
        crate::util::sort_by(&mut opening, |x, y| {
            (x.expiry.unwrap_or(NaiveDate::MAX), x.underlying.clone(), x.submitted.map(|s| s.timestamp_micros()).unwrap_or(0))
                .cmp(&(y.expiry.unwrap_or(NaiveDate::MAX), y.underlying.clone(), y.submitted.map(|s| s.timestamp_micros()).unwrap_or(0)))
        });
        for o in opening.iter_mut() {
            o.fill = if o.model.is_some() { crate::fillodds::fill_odds_sd(o, &market) } else { None };
        }
        let priced: Vec<usize> = (0..opening.len()).filter(|&i| opening[i].curves.is_some()).collect();
        let w = when(&market);
        // at Model: Kalman filter, how the chance of profit and of filling are worked out (see ``rp::Market::kalman``)
        let kf_pop = if market.kalman { " At Model: Kalman filter, for an underlying with recent 5-minute prices, the chance of profit is instead the share of its simulated moves that end in profit: fat-tailed, from its filtered pace, which can drift and jump, with moves that lean against rises in volatility, and drifting as its daily 72-day moving average is moving." } else { "" };
        let kf_fill = if market.kalman { " At Model: Kalman filter the stock follows its filtered pace instead (each path its own, drifting and jumping, so moves are fat-tailed), and an order counts as filled when its natural price reaches your limit: the estimated value plus the legs' half spreads, with each check's quote surprise drawn from how far the legs' quotes have strayed from their filters. The stock drifts as its daily 72-day moving average is moving." } else { "" };

        // ---- tiles
        let net: f64 = opening.iter().filter_map(|o| o.net.map(|n| n * o.units * o.mult())).sum();
        // a worst case that is still a gain (e.g. an inverted strangle bought at $0) counts as no loss
        let fin_loss: Vec<f64> = priced.iter().map(|&i| opening[i].max_loss.min(0.0)).filter(|v| !v.is_infinite()).collect();
        let fin_gain: Vec<f64> = priced.iter().map(|&i| opening[i].max_gain).filter(|v| !v.is_infinite()).collect();
        let n_unl = priced.iter().filter(|&&i| opening[i].max_loss.is_infinite()).count();
        let pops: Vec<f64> = priced.iter().filter_map(|&i| opening[i].pop).collect();
        // against the entry price now (the mid, or the model value as the Pricing setting says)
        let ep = if market.use_model() { "model" } else { "mid" };
        let edge: Vec<f64> = opening.iter().filter(|o| o.entry_now.is_some() && o.net.is_some() && !o.net_is_estimate).map(|o| o.entry_now.unwrap() - o.net.unwrap()).collect();
        let nearest = opening.iter().filter_map(|o| o.expiry).min();
        let und_set: Vec<&str> = {
            let mut v: Vec<&str> = opening.iter().map(|o| o.underlying.as_str()).collect();
            v.sort();
            v.dedup();
            v
        };
        let mut stale: Vec<&rp::Underlying> = market.underlyings.values().filter(|u| u.stale() && und_set.contains(&u.symbol.as_str())).collect();
        crate::util::sort_by(&mut stale, |x, y| util::fcmp_desc(x.mv().abs(), y.mv().abs()));
        let sfl: f64 = fin_loss.iter().sum();
        let sfg: f64 = fin_gain.iter().sum();
        let any_fill = opening.iter().any(|o| o.fill.is_some());
        let mut tiles: Vec<(String, String, String)> = vec![
            ("Open strategy orders".into(), opening.len().to_string(),
                format!("{} underlyings{}{}", und_set.len(), nearest.map(|n| format!(" · first expiry {} ({} d)", n.format("%b %d"), (n - today).num_days())).unwrap_or_default(),
                    match opening.iter().filter(|o| o.no_market).count() {
                        0 => String::new(),
                        n => format!(" · {} on contracts with no quotes yet", n),
                    })),
            ("If all fill".into(), px(Some(pyround(net)), false).replace(".00", ""), "net premium at your limit prices, before fees".into()),
            ("Combined max loss".into(), if fin_loss.is_empty() { "–".into() } else { money(sfl, false, 0) },
                format!("{} · each order's own worst case", if n_unl > 0 { format!("+ {} undefined-risk", n_unl) } else { "every order is defined-risk".into() })),
            ("Combined max profit".into(), if fin_gain.is_empty() { "–".into() } else { money(sfg, false, 0) },
                if !fin_loss.is_empty() && sfl != 0.0 { format!("reward/risk {:.2}", sfg / -sfl) } else { String::new() }),
            ("Median prob. of profit".into(), if pops.is_empty() { "–".into() } else { pct(util::median(&pops), false, 0) }, "at first expiry, from implied vol".into()),
            (format!("Limits vs {}", ep), if edge.is_empty() { "–".into() } else { format!("{}/{}", edge.iter().filter(|e| **e >= -0.005).count(), edge.len()) },
                format!("priced at or better than the {} (less likely to fill)", if ep == "mid" { "quoted mid" } else { "model value" })),
            ("Likely to fill".into(),
                if any_fill { format!("{}/{}", opening.iter().filter(|o| o.fill.as_ref().and_then(|f| f.h[0]).unwrap_or(0.0) >= 0.5).count(), opening.iter().filter(|o| o.fill.is_some()).count()) } else { "–".into() },
                "<a href=\"#fillodds\" class=\"tilelink\">50%+ chance in the next session: see which</a>".into()),
            ("Expected fills".into(),
                if any_fill { format!("{:.1}", opening.iter().filter_map(|o| o.fill.as_ref()).map(|f| f.p_fill).sum::<f64>()) } else { "–".into() },
                if any_fill { format!("of {} · expected profit {}", opening.iter().filter(|o| o.fill.is_some()).count(),
                    money(opening.iter().map(exp_profit).filter(|v| !v.is_nan()).sum::<f64>(), false, 0)) } else { String::new() }),
        ];
        if !stale.is_empty() {
            tiles.insert(1, ("Moved since quotes".into(), stale.len().to_string(),
                stale.iter().map(|u| format!("{} {}", u.symbol, pyfmt_pct(u.mv(), 1, true))).collect::<Vec<_>>().join(", ")));
        }
        let mut parts = vec![stock_card, Self::tiles(&tiles)];

        let pu: Vec<String> = {
            let mut v: Vec<String> = priced.iter().map(|&i| opening[i].underlying.clone()).collect();
            v.sort();
            v.dedup();
            v
        };
        parts.push(self.rp_card(&pu, "Edit a price or apply an IV change (e.g. −30 for an earnings vol crush) and every estimate, table cell and chart for that underlying updates, here and on the Options tab."));

        // ---- risk / reward overview
        if !priced.is_empty() {
            let ys: Vec<String> = priced.iter().enumerate().map(|(k, &i)| format!("{} · #{}", name(&opening[i]), k + 1)).collect();
            let gain: Vec<Value> = priced.iter().map(|&i| if opening[i].max_gain.is_infinite() { Value::Null } else { jr(opening[i].max_gain, 2) }).collect();
            let loss: Vec<Value> = priced.iter().map(|&i| if opening[i].max_loss.is_infinite() { Value::Null } else { jr(opening[i].max_loss.min(0.0), 2) }).collect();
            let cd: Vec<Value> = priced
                .iter()
                .map(|&i| {
                    let o = &opening[i];
                    let fp = |v: Option<f64>| v.map(|p| pyfmt_pct(p, 0, false)).unwrap_or_else(|| "–".into());
                    let fill = o.fill.as_ref();
                    json!([o.legs_label(), px(o.net, o.net_is_estimate), fp(o.pop), lim(o.max_gain), super::lim_loss(o.max_loss),
                           fp(fill.map(|f| f.p_fill)), lim(exp_profit(o))])
                })
                .collect();
            let ht = "<b>%{y}</b><br>%{customdata[0]}<br>limit %{customdata[1]}<br>max profit %{customdata[3]} · max loss %{customdata[4]}<br>prob. of profit %{customdata[2]} · chance of filling %{customdata[5]}<br>expected profit %{customdata[6]}<extra></extra>";
            let mut data = vec![
                json!({"type": "bar", "orientation": "h", "y": ys, "x": gain, "name": "Max profit", "marker": {"color": GAIN}, "customdata": cd, "hovertemplate": ht}),
                json!({"type": "bar", "orientation": "h", "y": ys, "x": loss, "name": "Max loss", "marker": {"color": LOSS}, "customdata": cd, "hovertemplate": ht}),
            ];
            if !pops.is_empty() {
                data.push(json!({"type": "scatter", "mode": "markers", "y": ys, "xaxis": "x2", "name": "Prob. of profit",
                    "x": priced.iter().map(|&i| opening[i].pop.map(jf).unwrap_or(Value::Null)).collect::<Vec<_>>(),
                    "marker": {"color": "var:series-4", "symbol": "diamond", "size": 10}, "customdata": cd, "hovertemplate": ht}));
            }
            if any_fill {
                let pf = |g: &dyn Fn(&crate::fillodds::FillOdds) -> f64| priced.iter().map(|&i| opening[i].fill.as_ref().map(|f| jf(g(f))).unwrap_or(Value::Null)).collect::<Vec<_>>();
                data.push(json!({"type": "scatter", "mode": "markers", "y": ys, "xaxis": "x2", "name": "Chance of filling", "x": pf(&|f| f.p_fill),
                    "marker": {"color": "var:series-3", "symbol": "circle-open", "size": 11, "line": {"width": 2.5, "color": "var:series-3"}}, "customdata": cd, "hovertemplate": ht}));
                data.push(json!({"type": "scatter", "mode": "markers", "y": ys, "name": "Expected profit",
                    "x": priced.iter().map(|&i| exp_profit(&opening[i])).map(|v| if v.is_nan() { Value::Null } else { jr(v, 2) }).collect::<Vec<_>>(),
                    "marker": {"color": "var:series-7", "symbol": "star", "size": 12, "line": {"width": 1, "color": "var:surface"}}, "customdata": cd, "hovertemplate": ht}));
            }
            parts.push(self.fig("f_ord_rr", data, json!({"barmode": "relative", "margin": {"l": 230, "t": 36}, "yaxis": {"autorange": "reversed"},
                "xaxis": {"tickprefix": "$", "title": {"text": "max loss ← at expiration → max profit"}},
                "xaxis2": {"overlaying": "x", "side": "top", "range": [0, 1], "tickformat": ".0%", "showgrid": false, "title": {"text": "chance"}},
                "legend": {"orientation": "h", "y": -0.12, "yanchor": "top"}, "showlegend": true}),
                (34 * priced.len() as i64 + 120).max(280), "", "Risk and reward if each order fills",
                &format!("At your limit price, held to expiration, fees excluded. Undefined-risk sides are left off the bars (see the table). Top axis, market-implied estimates rather than forecasts: ◆ chance of profit at expiration (from the expiration's volatility smile, centered where the stock drifts as its daily 72-day moving average is moving; at the model, from the IVs of the contracts' last trades); ○ chance the order fills (before it expires; this session for DAY orders). ★ on the dollar axis: expected profit, a rough guide = chance of filling × chance of profit × max profit.{}", kf_pop), true));
        }

        // ---- tables: what you pay (entry) and what you can make (if filled); a few columns in both
        let est_col = if market.is_open { "Est. now" } else { "Est. at open" };
        let exp_cell = |o: &PendingOrder| match o.expiry {
            Some(e) => {
                let d = (e - today).num_days();
                let date = if chrono::Datelike::year(&e) == chrono::Datelike::year(&today) { e.format("%m/%d").to_string() } else { e.format("%m/%d/%y").to_string() };
                Cell::T(format!("{} · {}d", date, d), d as f64)
            }
            None => Cell::s("–"),
        };
        let edge_col = format!("Edge vs {}", ep);
        let (mid_col, nat_col) = quote_cols(a);
        let mut entry = Tbl::new(&["#", "Underlying", "Strategy", "Legs", "DTE", "Limit", mid_col, nat_col, &edge_col, est_col, "Edge vs est.", "Margin required", "TIF", "Placed"])
            .f("Margin required", super::fm(false, 2))
            .tip("Margin required", "What this order would require under Reg T at the close of the session it fills in: its bought legs that open positions in full (long options have no loan value), at the price each would fill at when the order fills at your limit (each leg starts at its mid, and the gap to your limit is shared out in proportion to each leg's bid/ask spread). These add up to the Overview tab's Reg T for open orders.")
            .f(&edge_col, super::fm(true, 2))
            .f("Edge vs est.", super::fm(true, 2))
            .priced(self.priced_cols(&[&edge_col, est_col, "Edge vs est."]));
        let mut payoff = Tbl::new(&["#", "Underlying", "Strategy", "Legs", "Expires", "Limit", nat_col, "Max profit", "Max loss", "Reward/risk", "Profit zone", "Prob. profit", "Fill", "Exp. profit"])
            .f("Max profit", super::flim())
            .f("Max loss", super::flim_loss())
            .f("Reward/risk", |c: &Cell| rr_text(c.f(), 2))
            .f("Prob. profit", super::fp(false, 0))
            .f("Fill", super::fp(false, 0))
            .f("Exp. profit", super::flim())
            .priced(self.priced_cols(&["Prob. profit", "Fill", "Exp. profit"]));
        let held: HashMap<&str, f64> = a.open_positions.iter().map(|p| (p.symbol.as_str(), p.qty)).collect();
        for (k, o) in opening.iter().enumerate() {
            let em = match (o.entry_now, o.net) {
                (Some(m), Some(n)) if !o.net_is_estimate => (m - n) * o.units * o.mult(),
                _ => f64::NAN,
            };
            let head = |exp: Cell| vec![Cell::I(k as i64 + 1), Cell::s(&o.underlying), strat(o), Cell::s(o.legs_label()), exp, limit_cell(o)];
            let dte = match o.expiry {
                Some(e) => {
                    let d = (e - today).num_days();
                    Cell::T(format!("{}d", d), d as f64)
                }
                None => Cell::s("–"),
            };
            let placed = match o.submitted {
                Some(s) => Cell::T(util::to_ny(&s).format("%m/%d %H:%M").to_string(), s.timestamp() as f64),
                None => Cell::s("–"),
            };
            let mut r = head(dte);
            r.extend([
                Cell::s(px(o.mid_now, false)),
                price_cell(o, o.natural),
                Cell::F(em),
                price_cell(o, o.est_open),
                Cell::F(edge_est(o)),
                match crate::fullypaid::order_need(o, snaps, &held, &a.bundle.positions) {
                    (_, _, u) if u > 0 => Cell::N,
                    (v, _, _) => Cell::F(v),
                },
                Cell::s(o.tif.to_uppercase()),
                placed,
            ]);
            entry.push(r);
            // at Model: Kalman filter, each model figure's error band
            let whole = o.units * o.mult();
            if o.entry_is_model && !em.is_nan() {
                entry.pm(&edge_col, super::pm_usd(o.model_band.map(|b| b * whole), 2));
            }
            entry.pm(est_col, super::pm_usd(o.est_band, 2));
            if !edge_est(o).is_nan() {
                entry.pm("Edge vs est.", super::pm_usd(o.est_band.map(|b| b * whole), 2));
            }
            let ob = self.order_badge(o);
            entry.badge("Legs", ob.clone());
            let mut r = head(exp_cell(o));
            r.extend([
                price_cell(o, o.natural),
                Cell::F(o.max_gain),
                Cell::F(o.max_loss),
                Cell::F(rr(o)),
                super::zone_cell(&o.zones, &o.breakevens),
                Cell::F(o.pop.unwrap_or(f64::NAN)),
                Cell::F(o.fill.as_ref().map(|f| f.p_fill).unwrap_or(f64::NAN)),
                Cell::F(exp_profit(o)),
            ]);
            payoff.push(r);
            payoff.pm("Prob. profit", super::pm_pct(o.pop_sd, 0));
            payoff.pm("Fill", super::pm_pct(o.fill.as_ref().and_then(|f| f.sd.as_ref()).map(|s| s.p_fill), 0));
            payoff.pm("Exp. profit", super::pm_usd(exp_profit_sd(o), 2));
            payoff.badge("Legs", ob);
        }
        let legs_note = "<b>Legs</b>: blue = buy, red = sell, a quantity only when it isn't 1, each expiry written once.";
        parts.push(format!(
            "<figure class=\"card wide\"><h3>Entry: prices and estimates</h3><p class=\"sub\">Net price per spread: debit you pay or credit you receive. Mid/natural are the last quotes (stale while the market is closed); <b>Est.</b> is the model value at {} from the re-pricing inputs above. <b>Edge</b> = dollars your limit is better than the {} / estimate (blue: a better price, but less likely to fill; red: you are paying up). {}</p>{}</figure>",
            w,
            if ep == "mid" { "mid" } else { "model value (the header's Pricing)" },
            legs_note,
            table(&entry, "t_orders", &[edge_col.as_str(), "Edge vs est."])
        ));
        parts.push(format!(
            "<figure class=\"card wide\"><h3>If filled: payoff and odds</h3><p class=\"sub\">Each order held to expiration after filling at your limit, fees excluded. <b>Prob. profit</b> is the market-implied chance the underlying finishes past breakeven at the first expiry (from the expiration's volatility smile, centered where the stock drifts as its daily 72-day moving average is moving; at the model, from the IVs of the contracts' last trades, as the header's Pricing says). <b>Fill</b> is the chance it fills, from the Chance of filling simulation (before the order expires; this session for DAY orders); <b>Exp. profit</b> = Fill × Prob. profit × Max profit, a rough guide.{} {}{}</p>{}</figure>",
            kf_pop,
            if opening.iter().any(|o| o.no_market) { "A dotted underline on a strategy means a note: hover it. " } else { "" },
            legs_note,
            table(&payoff, "t_payoff", &[])
        ));

        // ---- chance of filling
        let hz = ["<1d", "<2d", "<3d", "<5d", "<8d"];
        let mut cols: Vec<&str> = vec!["#", "Underlying", "Strategy", "Legs", "DTE", "TIF", "Limit", est_col];
        let dte_cell = |o: &PendingOrder| match o.expiry {
            Some(e) => {
                let d = (e - today).num_days();
                Cell::T(format!("{}d", d), d as f64)
            }
            None => Cell::s("–"),
        };
        cols.extend(hz.iter());
        cols.extend(["Before expiry", "Exp. profit", "Good until"]);
        let pf = |c: &Cell| {
            if let Cell::S(t) = c {
                return t.clone();
            }
            let v = c.f();
            if v.is_nan() {
                "–".to_string()
            } else if v > 0.0 && v < 0.005 {
                "<1%".into()
            } else if v > 0.995 && v < 1.0 {
                ">99%".into()
            } else {
                pyfmt_pct(v, 0, false)
            }
        };
        let mut ft = Tbl::new(&cols);
        for h in hz.iter().chain(["Before expiry"].iter()) {
            ft = ft.f(h, pf);
        }
        ft = ft.f("Exp. profit", super::flim()).priced(self.priced_cols(&[est_col, "Before expiry", "Exp. profit"])).priced(self.priced_cols(&hz));
        for (k, o) in opening.iter().enumerate() {
            if o.unpriced() {
                let mut row = vec![Cell::I(k as i64 + 1), Cell::s(&o.underlying), strat(o), Cell::s(o.legs_label()), dte_cell(o), Cell::s(o.tif.to_uppercase()),
                                   limit_cell(o), Cell::s("–")];
                row.push(Cell::s("no quotes yet"));
                row.extend((0..5).map(|_| Cell::N));
                let good_until = if o.tif.eq_ignore_ascii_case("gtc") {
                    let cap = o.submitted.map(|s| util::ny_date(&(s + chrono::Duration::days(crate::fillodds::GTC_DAYS))));
                    match (o.expiry, cap) {
                        (Some(e), Some(c)) => super::isod(e.min(c)),
                        (Some(e), None) => super::isod(e),
                        _ => "GTC".into(),
                    }
                } else {
                    "end of session".into()
                };
                row.push(Cell::F(exp_profit(o)));
                row.push(Cell::s(good_until));
                ft.push(row);
                ft.badge("Legs", self.order_badge(o));
                continue;
            }
            let Some(f) = &o.fill else { continue };
            let mut row = vec![
                Cell::I(k as i64 + 1),
                Cell::s(&o.underlying),
                strat(o),
                Cell::s(o.legs_label()),
                dte_cell(o),
                Cell::s(o.tif.to_uppercase()),
                limit_cell(o),
                price_cell(o, o.est_open),
            ];
            for h in f.h.iter() {
                row.push(Cell::F(h.unwrap_or(f64::NAN)));
            }
            row.push(Cell::F(f.expiry.unwrap_or(f64::NAN)));
            row.push(Cell::F(exp_profit(o)));
            row.push(Cell::s(if f.gtc { super::isod(f.last_day) } else { "end of session".into() }));
            ft.push(row);
            ft.pm(est_col, super::pm_usd(o.est_band, 2));
            if let Some(sd) = &f.sd {
                for (h, v) in hz.iter().zip(sd.h.iter()) {
                    ft.pm(h, super::pm_pct(*v, 0));
                }
                ft.pm("Before expiry", super::pm_pct(sd.expiry, 0));
            }
            ft.pm("Exp. profit", super::pm_usd(exp_profit_sd(o), 2));
            ft.badge("Legs", self.order_badge(o));
        }
        if !ft.rows.is_empty() {
            parts.push(format!(
                "<figure class=\"card wide\" id=\"fillodds\"><h3>Chance of filling</h3><p class=\"sub\">Chance the estimated value of each order reaches your limit within the next 1, 2, 3, 5 and 8 trading sessions (DAY orders only have the session they live for). GTC orders also show the chance before they expire: the first option expiration, or Alpaca's 90-day GTC limit. Simulated from the re-pricing price at the legs' implied volatility, re-pricing the spread every half hour of trading; it measures the fair value touching your limit, so treat it as a guide: actual fills also depend on the bid/ask and market makers.{}</p>{}</figure>",
                kf_fill,
                table(&ft, "t_fill", &[])
            ));
        }

        // ---- payoff explorer
        let mut opts = Vec::new();
        let mut views = Vec::new();
        let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
        for &i in &priced {
            let u = &opening[i].underlying;
            match groups.iter_mut().find(|g| &g.0 == u) {
                Some(g) => g.1.push(i),
                None => groups.push((u.clone(), vec![i])),
            }
        }
        // same order as the # column
        groups.sort_by_key(|g| *g.1.iter().min().unwrap());
        let mut items: Vec<(bool, String, Vec<usize>)> = Vec::new();
        for (und, os) in &groups {
            if os.len() > 1 {
                items.push((true, und.clone(), os.clone()));
            }
            for &i in os {
                items.push((false, und.clone(), vec![i]));
            }
        }
        let mut group_open: Option<String> = None;
        for (j, (all, und, os)) in items.iter().enumerate() {
            let vid = format!("ov_{}", j);
            let Some((label, view)) = self.order_view("f_ord", &vid, *all, und, os, &opening, &market) else { continue };
            if group_open.as_deref() != Some(und.as_str()) {
                opts.push(format!("{}<optgroup label=\"{}\">", if group_open.is_some() { "</optgroup>" } else { "" }, esc(und)));
                group_open = Some(und.clone());
            }
            opts.push(format!("<option value=\"{}\">{}</option>", vid, esc(&label)));
            views.push(format!("<div class=\"interp-view\" id=\"{}\"{}>{}</div>", vid, if views.is_empty() { "" } else { " hidden" }, view));
        }
        if group_open.is_some() {
            opts.push("</optgroup>".into());
        }
        // every order together, each underlying's prices in its own standard moves: first in the list, the first
        // order still the one shown
        if let Some(view) = self.combined_view(&groups, &opening, &market) {
            if let Some(o) = opts.iter_mut().find(|o| o.contains("<option ")) {
                *o = o.replacen("<option ", "<option selected ", 1);
            }
            opts.insert(0, "<option value=\"ov_comb\">All orders combined, each underlying in its own σ moves</option>".into());
            views.push(format!("<div class=\"interp-view\" id=\"ov_comb\" hidden>{}</div>", view));
        }
        if !views.is_empty() {
            parts.push(format!(
                "<figure class=\"card wide\"><h3>Payoff if filled</h3><label class=\"pick\">Order <select class=\"interp\" data-box=\"ob\">{}</select></label><div id=\"ob\">{}</div><p class=\"note\">P&amp;L at your limit price, fees excluded. Expiration curves value every leg at intrinsic (later-dated legs of calendars/diagonals are approximated). The dotted curve is the estimated value at {} from the re-pricing inputs. The chart shows only the selected order; where you already hold the underlying or options on it, click “Current position” or “Position + order” in the legend to add your position and the combined result after the fill.</p></figure>",
                opts.concat(),
                views.concat(),
                w
            ));
        }
        // ---- one card per underlying, alphabetical: every order on it together or one at a time
        let mut by_sym: Vec<&(String, Vec<usize>)> = groups.iter().collect();
        crate::util::sort_by(&mut by_sym, |x, y| x.0.cmp(&y.0));
        for (gi, (und, os)) in by_sym.into_iter().enumerate() {
            parts.push(self.underlying_card(gi, und, os, &opening, &market));
        }
        parts.push(skip_note);
        self.section("orders", "Orders", parts.concat());
    }

    /// Every opening option order's payoff together, with each underlying normalized by its price and volatility:
    /// the x axis is a move of z standard deviations, each underlying at spot·e^(zσ√T) (σ its volatility as the
    /// header's Model has it, T the time to its orders' first expiration), so a 1σ move lines up across symbols.
    /// The total at expiration and at the next open (est.), and each underlying's own in the legend.
    fn combined_view(&mut self, groups: &[(String, Vec<usize>)], opening: &[PendingOrder], market: &rp::Market) -> Option<String> {
        let a = self.a;
        let snaps = &a.bundle.option_snapshots;
        let zs = linspace(-3.0, 3.0, 241);
        // per underlying: its name, the price at each z, and its P&L at expiration and at the next open
        let mut parts: Vec<(String, Vec<f64>, Vec<f64>, Option<Vec<f64>>)> = Vec::new();
        for (und, os) in groups {
            let cur = if os.len() > 1 {
                let refs: Vec<&PendingOrder> = os.iter().map(|&i| &opening[i]).collect();
                O::combine(&refs, &a.open_positions, snaps, &self.now, Some(market)).map(|d| (d.curves, d.spot))
            } else {
                let o = &opening[os[0]];
                o.curves.clone().zip(o.spot)
            };
            let Some((cur, spot)) = cur else { continue };
            let mu = market.underlyings.get(und);
            let Some(vol) = crate::forecast::model_vol(Some(market), und).or(mu.and_then(|u| u.realized_vol)).filter(|v| *v > 0.0) else { continue };
            let Some(exp) = os.iter().filter_map(|&i| opening[i].expiry).min() else { continue };
            let sd = vol * rp::years(&market.asof, exp).sqrt();
            if cur.x.is_empty() || !(spot > 0.0 && sd > 0.0) {
                continue;
            }
            let pxs: Vec<f64> = zs.iter().map(|z| spot * (z * sd).exp()).collect();
            let at = |ys: &[f64]| pxs.iter().map(|p| interp(*p, &cur.x, ys)).collect::<Vec<f64>>();
            let open = (cur.today.len() == cur.x.len() && os.iter().all(|&i| !opening[i].unpriced())).then(|| at(&cur.today));
            parts.push((und.clone(), pxs.clone(), at(&cur.expiry), open));
        }
        if parts.is_empty() {
            return None;
        }
        let total = |f: &dyn Fn(&(String, Vec<f64>, Vec<f64>, Option<Vec<f64>>)) -> Option<Vec<f64>>| -> Option<Vec<f64>> {
            let mut t = vec![0.0; zs.len()];
            for p in &parts {
                for (a, b) in t.iter_mut().zip(f(p)?) {
                    *a += b;
                }
            }
            Some(t)
        };
        let exp_tot = total(&|p| Some(p.2.clone())).unwrap();
        let open_name = if market.is_open { "All orders now (est.)" } else { "All orders at next open (est.)" };
        let mut data = vec![json!({"type": "scatter", "mode": "lines", "name": "All orders at expiration", "x": jraw(&zs), "y": jvec(&exp_tot, 2), "line": {"color": S[0], "width": 2.5},
            "hovertemplate": "%{y:$,.2f}<extra>all at expiration</extra>"})];
        if let Some(t) = total(&|p| p.3.clone()) {
            data.push(json!({"type": "scatter", "mode": "lines", "name": open_name, "x": jraw(&zs), "y": jvec(&t, 2), "line": {"color": S[0], "width": 1.5, "dash": "dot"},
                "hovertemplate": "%{y:$,.2f}<extra>all at next open</extra>"}));
        }
        for (i, (und, pxs, ys, _)) in parts.iter().enumerate() {
            data.push(json!({"type": "scatter", "mode": "lines", "name": format!("{} at expiration", und), "x": jraw(&zs), "y": jvec(ys, 2),
                "customdata": jvec(pxs, 2), "line": {"color": S[1 + i % 7], "width": 1.2}, "visible": "legendonly",
                "hovertemplate": format!("{} $%{{customdata:,.2f}}: %{{y:$,.2f}}<extra></extra>", esc(und))}));
        }
        let shapes = json!([{"type": "line", "x0": 0, "x1": 0, "yref": "paper", "y0": 0, "y1": 1, "line": {"color": "var:muted", "width": 1, "dash": "dot"}},
                            {"type": "line", "xref": "paper", "x0": 0, "x1": 1, "y0": 0, "y1": 0, "line": {"color": "var:axis", "width": 1}}]);
        let fig = self.fig("f_ord_comb", data, json!({"shapes": shapes, "hovermode": "x unified", "showlegend": true,
            "legend": {"orientation": "h", "y": -0.22, "yanchor": "top"},
            "xaxis": {"ticksuffix": "σ", "tickformat": "+.1f", "hoverformat": "+.2f", "dtick": 0.5, "title": {"text": "Move of each underlying by its orders' first expiration, in its own standard deviations"}}, "yaxis": {"tickprefix": "$"}}),
            380, "", "", "", false);
        let vols: Vec<String> = parts.iter().map(|(u, p, _, _)| format!("{} 1σ ${}–${}", esc(u), commas(p[zs.len() / 2 - 40], 2), commas(p[zs.len() / 2 + 40], 2))).collect();
        let lo = exp_tot.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = exp_tot.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let stats = format!("{} underlyings · at expiration from {} to {} within ±3σ · {}", parts.len(), money(lo, true, 2), money(hi, true, 2), vols.join(" · "));
        Some(format!("<p class=\"sub\">{}</p>{}", stats, fig))
    }

    /// Every open stock order (buys and sells, closing ones included) in one table.
    fn stock_orders(&mut self, allo: &[PendingOrder]) -> String {
        let a = self.a;
        let held: HashMap<&str, f64> = a.open_positions.iter().map(|p| (p.symbol.as_str(), p.qty)).collect();
        let mut tb = Tbl::new(&["#", "Symbol", "Legs", "Order", "Limit", "Price now", "Margin required", "Placed"])
            .f("Price now", super::fm(false, 2))
            .f("Margin required", super::fm(false, 2))
            .tip("Margin required", "What a buy would require under Reg T at the close of the session it fills in, at your limit: 50% initial margin, or 100% when the stock isn't marginable. Sells require none.");
        let mut stocks: Vec<&PendingOrder> = allo.iter().filter(|o| !o.is_option).collect();
        crate::util::sort_by(&mut stocks, |x, y| (x.underlying.clone(), x.submitted.map(|s| s.timestamp_micros()).unwrap_or(0)).cmp(&(y.underlying.clone(), y.submitted.map(|s| s.timestamp_micros()).unwrap_or(0))));
        for (k, o) in stocks.iter().enumerate() {
            let kind = match (o.order_type.as_str(), o.stop) {
                (t, Some(sp)) if t.contains("stop") => format!("{} · stop ${} · {}", t.replace('_', " "), commas(sp, 2), o.tif.to_uppercase()),
                (t, _) => format!("{} · {}", t.replace('_', " "), o.tif.to_uppercase()),
            };
            let placed = match o.submitted {
                Some(s) => Cell::T(util::to_ny(&s).format("%m/%d %H:%M").to_string(), s.timestamp() as f64),
                None => Cell::s("–"),
            };
            tb.push(vec![
                Cell::I(k as i64 + 1),
                Cell::s(&o.underlying),
                Cell::s(o.legs_label()),
                Cell::s(kind),
                limit_cell(o),
                Cell::F(o.spot.unwrap_or(f64::NAN)),
                match crate::fullypaid::order_need(o, &a.bundle.option_snapshots, &held, &a.bundle.positions) {
                    (_, 0, _) => Cell::N,
                    (v, _, _) => Cell::F(v),
                },
                placed,
            ]);
            tb.badge("Legs", self.order_badge(o));
        }
        if tb.rows.is_empty() {
            return String::new();
        }
        format!(
            "<figure class=\"card wide\"><h3>Stock orders</h3><p class=\"sub\">Every open order to buy or sell shares; the ones that close shares you hold also show on the Positions tab. Click a limit price to change the order.</p>{}</figure>",
            table(&tb, "t_stock_orders", &[])
        )
    }

    /// One card per underlying, like the Options tab's position cards: a picker of all its orders
    /// together and each order on its own.
    fn underlying_card(&mut self, gi: usize, und: &String, os: &Vec<usize>, opening: &[PendingOrder], market: &rp::Market) -> String {
        let mut items: Vec<(bool, Vec<usize>)> = Vec::new();
        if os.len() > 1 {
            items.push((true, os.clone()));
        }
        for &i in os {
            items.push((false, vec![i]));
        }
        let mut opts = Vec::new();
        let mut views = Vec::new();
        for (j, (all, ids)) in items.iter().enumerate() {
            let vid = format!("ouv_{}_{}", gi, j);
            let Some((label, view)) = self.order_view("f_ordu", &vid, *all, und, ids, opening, market) else { continue };
            // an order's own entry carries its # (the tables' first column), so a table row can pick it
            let num = if *all { String::new() } else { format!(" data-o=\"{}\"", ids[0] + 1) };
            opts.push(format!("<option value=\"{}\"{}>{}</option>", vid, num, esc(&label)));
            views.push(format!("<div class=\"interp-view\" id=\"{}\"{}>{}</div>", vid, if views.is_empty() { "" } else { " hidden" }, view));
        }
        if views.is_empty() {
            return String::new();
        }
        let n = os.len();
        format!(
            "<figure class=\"card wide\"><h3>{}: {} open order{}</h3><label class=\"pick\">Order <select class=\"interp\" data-box=\"oub_{}\">{}</select></label><div id=\"oub_{}\">{}</div><p class=\"note\">P&amp;L at your limit price, fees excluded. Expiration curves value every leg at intrinsic (later-dated legs of calendars/diagonals are approximated). The dotted curve is the estimated value at {} from the re-pricing inputs. Where you already hold the underlying or options on it, click “Current position” or “Position + order” in the legend to add your position and the combined result after the fill.</p></figure>",
            super::ticker(und),
            n,
            if n != 1 { "s" } else { "" },
            gi,
            opts.concat(),
            gi,
            views.concat(),
            when(market)
        )
    }

    /// One order (or all orders on an underlying together): the stats line and payoff chart that the order
    /// pickers show. `prefix` keeps chart ids unique between cards.
    #[allow(clippy::too_many_arguments)]
    fn order_view(&mut self, prefix: &str, vid: &str, all: bool, und: &String, os: &Vec<usize>, opening: &[PendingOrder], market: &rp::Market) -> Option<(String, String)> {
        let a = self.a;
        let snaps = &a.bundle.option_snapshots;
        let w = when(market);
        let all = &all;
        let mut acts = String::new();
        let (label, cur, mut stats, comb_ml, comb_mg, sp, exp_lbl, model, net_total, um, rows_k, est_total, model_band);
        let no_market = os.iter().all(|&i| opening[i].unpriced());
        if *all {
            let refs: Vec<&PendingOrder> = os.iter().map(|&i| &opening[i]).collect();
            let Some(d) = O::combine(&refs, &a.open_positions, snaps, &self.now, Some(&market)) else { return None };
            label = format!("{}: all {} orders together", und, os.len());
            stats = format!("{} orders · net {} · max profit {} · max loss {} · profit zone {}", os.len(), px(Some(d.net), false), lim(d.max_gain), super::lim_loss(d.max_loss), super::zones_text(&d.zones));
            comb_ml = d.curves.comb_max_loss;
            comb_mg = d.curves.comb_max_gain;
            sp = d.spot;
            exp_lbl = os.iter().filter_map(|&i| opening[i].expiry).min();
            model = d.model.clone();
            net_total = d.net;
            um = None;
            rows_k = vec![];
            est_total = d.est_open;
            model_band = d.model_band;
            cur = d.curves;
        } else {
            let o = &opening[os[0]];
            let k = os[0] + 1;
            label = format!("#{} {} @ {}", k, name(o), px(o.net, o.net_is_estimate));
            cur = o.curves.clone().unwrap();
            stats = format!(
                "{} · limit {} ({} {}, {} {}) · max profit {} · max loss {} · reward/risk {} · profit zone {}{}",
                o.legs_label(),
                order_btn(o, o.net, None, o.net_is_estimate),
                if a.bundle.option_indicative { "mid (ind)" } else { "quoted mid" },
                order_btn(o, o.mid_now, o.mid_now, false),
                if a.bundle.option_indicative { "natural (ind)" } else { "natural" },
                order_btn(o, o.natural, o.natural, false),
                lim(o.max_gain),
                super::lim_loss(o.max_loss),
                rr_text(rr(o), 2),
                super::zones_text(&o.zones),
                o.pop.map(|p| format!(" · prob. of profit ~{}", pyfmt_pct(p, 0, false))).unwrap_or_default()
            );
            acts = order_actions(o);
            comb_ml = cur.comb_max_loss;
            comb_mg = cur.comb_max_gain;
            sp = o.spot.unwrap();
            exp_lbl = o.expiry;
            model = o.model.clone();
            let u = o.units * o.mult();
            um = Some(u);
            rows_k = vec![k];
            net_total = o.net.unwrap() * u;
            est_total = o.est_open.map(|e| e * u);
            model_band = o.model_band.map(|b| b * u);
        }
        if model.is_some() {
            let eu = match (um, est_total) {
                (Some(u), Some(e)) => Some(e / u),
                _ => None,
            };
            let est_txt = match um {
                Some(u) => format!("Estimated value at {}: <b>{}</b> vs your limit {} · {}", w, px(eu, false), px(Some(net_total / u), false), fill_text(eu, net_total / u)),
                None => format!("Estimated value at {}: <b>{}</b> vs {} at your limits", w, px(est_total, false), px(Some(net_total), false)),
            };
            stats.push_str(&format!("<br><span class=\"rp-est\" id=\"est_{}\">{}</span>", vid, est_txt));
        }
        if no_market {
            stats.push_str("<br>No quotes yet on these contracts: the payoff at expiration is shown; the estimated value curve appears once they trade.");
        }
        if cur.combined.is_some() {
            stats.push_str(&format!(
                "<br>With your current {} position: max loss after fill {} · max profit {} · profit zone {}",
                esc(und),
                super::lim_loss(comb_ml),
                lim(comb_mg),
                super::zones_text(&cur.comb_zones)
            ));
        }
        let open_name = if model.is_some() { if market.is_open { "Order now (est.)" } else { "Order at next open (est.)" } } else { "Order today (at IV)" };
        let open_tag = if model.is_some() { if market.is_open { "now (est.)" } else { "next open (est.)" } } else { "today" };
        // the payoff chart (payoff.js, as the Strategy explorer draws it)
        let mut lines = vec![json!({"kind": "main", "name": "Order at expiration", "y": jraw(&cur.expiry), "tag": "at expiration"})];
        if !no_market {      // with no quotes, a value before expiration would rest on a guessed volatility
            // at Model: Kalman filter, in a cloud of its uncertainty (the legs' error bands at each price)
            match &cur.today_band {
                Some(sd) => lines.push(json!({"kind": "open", "name": format!("{}, ±2σ shaded)", open_name.trim_end_matches(')')), "y": jraw(&cur.today), "group": "open",
                    "sd": sd.iter().map(|v| jr(*v, 2)).collect::<Vec<_>>(), "tag": open_tag})),
                None => lines.push(json!({"kind": "open", "name": open_name, "y": jraw(&cur.today), "group": "open", "tag": open_tag})),
            }
            // and at each later trading day's close until expiration, fading out
            if let Some(m) = &model {
                let days = self.day_lines(&m.order, &cur.x);
                lines.extend(days);
            }
        }
        let mark = match &model {
            Some(_) => json!({"x": jf(sp), "y": jr(interp(sp, &cur.x, &cur.today), 2)}),
            None => Value::Null,
        };
        let mut has_comb_open = false;
        if let (Some(pos), Some(comb)) = (&cur.position, &cur.combined) {
            lines.push(json!({"kind": "pos", "name": "Current position at expiration", "y": jraw(pos), "visible": "legendonly", "group": "pos", "tag": "position"}));
            lines.push(json!({"kind": "comb", "name": "Position + order at expiration", "y": jraw(comb), "visible": "legendonly", "group": "pos", "tag": "combined"}));
            if let (Some(m), Some(ct)) = (&model, &cur.combined_today) {
                if m.pos.is_some() {
                    has_comb_open = true;
                    lines.push(json!({"kind": "combOpen", "name": "Position + order at next open (est.)", "y": jraw(ct), "visible": "legendonly", "group": "pos", "tag": "combined, next open"}));
                }
            }
        }
        // the same legs filled at the quoted mid, at the natural and at the model price instead of your limit, like
        // the Strategy explorer's "Filled at mid" / "Filled at natural" / "Filled at model" (a fill at a different
        // price shifts the curve)
        for (name, kind, get) in [
            ("Filled at mid", "mid", (|o: &PendingOrder| o.mid_now) as fn(&PendingOrder) -> Option<f64>),
            ("Filled at natural", "nat", (|o: &PendingOrder| o.natural) as fn(&PendingOrder) -> Option<f64>),
            ("Filled at model", "model", (|o: &PendingOrder| o.model_px) as fn(&PendingOrder) -> Option<f64>),
        ] {
            let shift: Option<f64> = os.iter().map(|&i| {
                let o = &opening[i];
                match (o.net, get(o)) {
                    (Some(n), Some(p)) if !o.net_is_estimate => Some((n - p) * o.units * o.mult()),
                    _ => None,
                }
            }).sum();
            let Some(d) = shift else { continue };
            let ys: Vec<f64> = cur.expiry.iter().map(|v| util::round_dp(v + d, 2)).collect();
            let tag = &name["Filled at ".len()..];
            // at Model: Kalman filter, the fill at the model price in a cloud of its uncertainty (the model
            // price's error band, which shifts the whole curve), like the Strategy explorer's
            match model_band.filter(|b| *b > 0.0 && kind == "model") {
                Some(b) => lines.push(json!({"kind": kind, "name": "Filled at model (±2σ shaded)", "y": jraw(&ys), "sd": jr(b, 2), "group": "model", "tag": tag})),
                None => lines.push(json!({"kind": kind, "name": name, "y": jraw(&ys), "tag": tag})),
            }
        }
        // its legs (one order: per spread; all orders together: every contract)
        let legs: Vec<(String, f64)> = os.iter().flat_map(|&i| {
            let o = &opening[i];
            let q = if *all { o.units } else { 1.0 };
            o.legs.iter().map(move |l| (l.symbol.clone(), l.ratio * q)).collect::<Vec<_>>()
        }).collect();
        let mu = market.underlyings.get(und);
        let spot_lbl = if mu.map(|u| u.stale()).unwrap_or(false) { "latest" } else { "spot" };
        let fid = if *all {
            format!("{}_{}", prefix, slug(&[und, "all"]))
        } else {
            let o = &opening[os[0]];
            let key = if o.id.is_empty() { o.legs_label() } else { o.id.clone() };
            format!("{}_{}", prefix, slug(&[und, &key]))
        };
        let xt = format!("{} price at expiration{}", und, exp_lbl.map(|e| format!(" ({})", e.format("%b %d"))).unwrap_or_default());
        let yt = match um {
            Some(_) => format!("Profit / loss ($, quantity {})", util::g(opening[os[0]].units)),
            None => "Profit / loss ($)".to_string(),
        };
        let spec = json!({"x": jraw(&cur.x), "lines": lines, "mark": mark, "spot": jf(sp), "spotText": format!("{} ${}", spot_lbl, commas(sp, 2)),
            "dayRange": super::day_range(a, und), "xc": super::price_shading(market, und, exp_lbl, !market.is_open && !no_market),
            "strikes": super::strikes_of(&legs), "xTitle": xt, "yTitle": yt});
        let fig = self.payoff(&fid, spec);
        if let Some(m) = &model {
            self.rp_views.push(json!({"kind": "order", "fid": fid, "und": und, "x": jraw(&cur.x), "order": m.order.to_json(),
                "pos": if has_comb_open { m.pos.as_ref().map(|p| p.to_json()).unwrap_or(Value::Null) } else { Value::Null },
                "net": jf(net_total), "um": um.map(jf).unwrap_or(Value::Null), "est": format!("est_{}", vid), "rows": rows_k}));
        }
        // one order: its Edit / Cancel buttons at the right, like the Strategy explorer's open-order rows
        Some((label, if acts.is_empty() { format!("<p class=\"sub\">{}</p>{}", stats, fig) } else { format!("<div class=\"ord-row\"><p class=\"sub\">{}</p>{}</div>{}", stats, acts, fig) }))
    }

    /// Per-underlying re-pricing inputs. Rows for the same underlying stay in sync across tabs.
    pub fn rp_card(&mut self, unds: &[String], how: &str) -> String {
        let Some(market) = self.market().cloned() else { return String::new() };
        let mut unds: Vec<&String> = unds.iter().collect();
        crate::util::sort_by(&mut unds, |x, y| {
            let k = |u: &String| market.underlyings.get(u).map(|m| -m.mv().abs()).unwrap_or(0.0);
            util::fcmp(k(x), k(y)).then(x.cmp(y))
        });
        let mut rows = Vec::new();
        for und in unds {
            let Some(u) = market.underlyings.get(und) else { continue };
            let Some(spot) = u.spot.filter(|s| *s != 0.0) else { continue };
            let lt = match (u.last, u.last_time) {
                (Some(l), Some(t)) => {
                    let n = util::to_ny(&t);
                    format!(
                        "${} · {} sh · {} {}{}{}",
                        commas(l, 2),
                        u.last_size.map(|s| commas(s, 0)).unwrap_or_else(|| "nan".into()),
                        n.format("%a"),
                        util::clock(&n),
                        if u.last_feed.is_empty() || u.last_feed == "primary" { String::new() } else { format!(" ({})", u.last_feed) },
                        if u.last_ext { " · after hours" } else { "" }
                    )
                }
                _ => "–".into(),
            };
            let qt = u.quote_time.map(|t| {
                let n = util::to_ny(&t);
                format!("{} {}", n.format("%a"), util::clock(&n))
            });
            let sp4 = util::g(util::round_dp(spot, 4));
            rows.push(format!(
                "<tr class=\"{}\" data-und=\"{}\"><td><b>{}</b></td><td>{}</td><td>{}</td><td class=\"rp-move\">{}</td><td>{}</td><td><input class=\"rp-spot\" type=\"number\" inputmode=\"decimal\" min=\"0\" step=\"any\" value=\"{}\" data-default=\"{}\" data-ref=\"{:.6}\" aria-label=\"{} price for estimates\"></td><td><input class=\"rp-iv\" type=\"number\" inputmode=\"decimal\" step=\"5\" min=\"-90\" max=\"300\" value=\"0\" aria-label=\"{} IV change in percent\"> %</td><td><button type=\"button\" class=\"rp-reset\">Reset</button></td></tr>",
                if u.stale() { "stale" } else { "" },
                esc(und),
                super::ticker(und),
                super::cur(&money(u.refp.unwrap_or(f64::NAN), false, 2)),
                super::cur(&lt),
                pct(u.mv(), true, 1),
                qt.unwrap_or_else(|| "–".into()),
                sp4,
                sp4,
                u.refp.filter(|r| *r != 0.0).unwrap_or(spot),
                esc(und),
                esc(und)
            ));
        }
        if rows.is_empty() {
            return String::new();
        }
        let w = when(&market);
        let status = if market.is_open {
            "The market is open: option quotes are live, so the inputs are what-ifs.".to_string()
        } else {
            format!("The market is closed. Option quotes are from the last session; the underlying keeps trading after hours and overnight. Estimates are for {}.", w)
        };
        let heads: String = ["Underlying", "Quotes reflect", "Latest trade", "Move", "Options quoted", "Price for estimates", "IV change", ""]
            .iter()
            .map(|h| format!("<th{}>{}</th>", super::tip_attr(h), h))
            .collect();
        format!(
            "<figure class=\"card wide\"><h3>Re-pricing: underlying moves since the option quotes</h3><p class=\"sub\">{} Rows with a move of {} or more are highlighted. {}</p><div class=\"tablewrap\"><table class=\"rp-table\"><thead><tr>{}</tr></thead><tbody>{}</tbody></table></div><p class=\"note\">How the estimate works: when the header's Pricing is at the model (Auto: while the market is closed), each leg's implied vol comes from its last trade in the latest session, solved at the stock's price in that trade's minute (a leg that didn't trade then takes an IV fitted through up to 3 strikes that did on either side: a parabola in the strike, held within their range past the last traded strike). Otherwise it is backed out of the leg's own quoted mid at the price the quotes reflect (one-sided or very wide quotes fall back to Alpaca's IV). Then the leg is re-priced with Black-Scholes at the new price and the time left at {}, counted in trading days (weekends and market holidays don't decay). Each strike keeps its own IV (sticky strike) unless you change it. Single after-hours prints can be far from where the stock opens: check the size and time. European pricing, r = 4%, no dividends.</p></figure>",
            status,
            pyfmt_pct(rp::STALE_MOVE, 0, false),
            how,
            heads,
            rows.concat(),
            w
        )
    }

    /// Each open stock position's entries and exits since it was last at zero shares, one stock at a time, and how
    /// what is left of each entry adds up to the position's unrealized P&L.
    fn stock_transactions(&self) -> String {
        struct Row {
            order: Option<String>,
            time: crate::util::Ts,
            action: &'static str,
            qty: f64,
            amount: f64, // Σ shares × price
            realized: Option<f64>,
            held: f64,
            cost: f64,
            left: Option<(f64, f64)>, // shares still held and their cost, for an entry
        }
        let a = self.a;
        let l = &a.ledger;
        let (mut opts, mut views) = (String::new(), String::new());
        for p in a.open_positions.iter().filter(|p| !p.is_option) {
            let Some(moves) = l.stock_moves.get(&p.symbol) else { continue };
            // the position was opened by the first move after the last one that left no shares, or turned it around
            let mut from = 0;
            for (i, m) in moves.iter().enumerate() {
                if m.held.abs() < 1e-9 {
                    from = i + 1;
                } else if (m.held > 0.0) != (m.held - m.qty > 0.0) {
                    from = i;
                }
            }
            let lots = l.open_lots.get(&p.symbol).map(|v| v.as_slice()).unwrap_or(&[]);
            let mut rows: Vec<Row> = Vec::new();
            for m in &moves[from..] {
                let e = &l.events[m.event];
                let action = match (e.kind, m.qty > 0.0) {
                    (Kind::Trade, true) => "buy",
                    (Kind::Trade, false) => "sell",
                    (Kind::Delivery, true) => "buy (option delivery)",
                    (Kind::Delivery, false) => "sell (option delivery)",
                    (Kind::Split, _) => "split",
                    (Kind::Spin, _) => "spinoff",
                    _ => "transfer",
                };
                // what an entry still holds: the lots it opened
                let opened = e.kind != Kind::Split && (m.held > 0.0) == (m.qty > 0.0);
                let left = opened.then(|| lots.iter().filter(|x| x.event == m.event).fold((0.0, 0.0), |s, x| (s.0 + x.qty, s.1 + x.qty * x.price * x.multiplier)));
                // an order's partial fills are one row
                if let Some(r) = rows.last_mut().filter(|r| r.order.is_some() && r.order == e.order_id && r.action == action) {
                    r.qty += m.qty;
                    r.amount += m.qty * e.price;
                    r.realized = match (r.realized, m.realized) {
                        (Some(x), Some(y)) => Some(x + y),
                        (x, y) => x.or(y),
                    };
                    (r.held, r.cost) = (m.held, m.cost);
                    r.left = match (r.left, left) {
                        (Some(x), Some(y)) => Some((x.0 + y.0, x.1 + y.1)),
                        (x, y) => x.or(y),
                    };
                    continue;
                }
                rows.push(Row {
                    order: e.order_id.clone(),
                    time: e.time,
                    action,
                    qty: m.qty,
                    amount: if e.kind == Kind::Split { f64::NAN } else { m.qty * e.price },
                    realized: m.realized,
                    held: m.held,
                    cost: m.cost,
                    left,
                });
            }
            if rows.is_empty() {
                continue;
            }
            let mut t = Tbl::new(&["Date", "Action", "Qty", "Price (eff.)", "Realized", "Shares held", "Cost basis", "Avg cost (eff.)", "Still held", "Unrealized"])
                .priced(self.priced_cols(&["Unrealized"]))
                .f("Qty", super::fg())
                .f("Price (eff.)", super::fnum(4))
                .f("Realized", super::fm(true, 2))
                .f("Shares held", super::fg())
                .f("Cost basis", super::fm(false, 2))
                .f("Avg cost (eff.)", super::fnum(4))
                .f("Still held", |c| if c.f().is_nan() { "–".into() } else { util::g(c.f()) })
                .f("Unrealized", super::fm(true, 2))
                .tip("Price (eff.)", "Price per share with fees included.")
                .tip("Realized", "What the shares this exit closed made against what they cost, oldest shares first, fees included. It is not part of Unrealized.")
                .tip("Shares held", "Shares held after this transaction.")
                .tip("Cost basis", "What the shares held after this transaction cost, fees included.")
                .tip("Avg cost (eff.)", "Cost basis ÷ shares held after this transaction, fees included.")
                .tip("Still held", "Shares of this entry held now: exits close the oldest shares first. After a split, counted in today's shares.")
                .tip("Unrealized", "What this entry's shares still held are worth now minus what they cost.");
            for r in &rows {
                let left = r.left.filter(|x| x.0.abs() > 1e-9);
                t.push(vec![
                    Cell::s(iso(&r.time)),
                    Cell::s(r.action),
                    Cell::F(r.qty),
                    Cell::F(r.amount / r.qty),
                    Cell::of(r.realized),
                    Cell::F(r.held),
                    Cell::F(r.cost),
                    Cell::F(r.cost / r.held),
                    Cell::of(r.left.map(|x| x.0)),
                    Cell::of(left.map(|x| x.0 * p.price * p.multiplier - x.1)),
                ]);
            }
            let n = views.matches("interp-view").count();
            let basis = a.close_basis(&[(p.symbol.clone(), p.qty)]);
            let held: f64 = lots.iter().map(|x| x.qty).sum();
            let note = if (held - p.qty).abs() > 1e-6 {
                format!("Alpaca lists {} shares, but the downloaded history adds up to {}, so these rows don’t add up to the position’s unrealized P&amp;L.", util::g(p.qty), util::g(held))
            } else if p.market_value.is_nan() {
                "Alpaca has no price for this position, so it has no unrealized P&amp;L.".to_string()
            } else {
                format!("Unrealized adds up to the position’s: {} share{} at {} = {}, less their cost basis of {}, is {}.", util::g(p.qty), if p.qty.abs() == 1.0 { "" } else { "s" }, util::num(p.price, 4),
                    money(p.market_value, false, 2), money(basis, false, 2), money(p.market_value - basis, true, 2))
            };
            let mut label = format!("{} · {} sh", p.symbol, util::g(p.qty));
            if !p.market_value.is_nan() {
                let upl = p.market_value - basis;
                label.push_str(&format!(" · {} · P&L {}{}", money(p.market_value, false, 2), money(upl, true, 2), if basis != 0.0 { format!(" ({})", pct(upl / basis.abs(), true, 1)) } else { String::new() }));
            }
            opts.push_str(&format!("<option value=\"tx_{}\" data-o=\"{}\">{}</option>", n, esc(&p.symbol), esc(&label)));
            views.push_str(&format!("<div class=\"interp-view\" id=\"tx_{}\"{}>{}<p class=\"note\">{}</p></div>", n, if n == 0 { "" } else { " hidden" },
                table(&t, &format!("t_tx_{}", n), &["Realized", "Unrealized"]), note));
        }
        if views.is_empty() {
            return String::new();
        }
        format!(
            "<figure class=\"card wide\"><h3>Stock transactions</h3><p class=\"sub\">Every entry and exit since the position was opened, fees included; exits close the oldest shares first.</p><label class=\"pick\">Stock <select class=\"interp\" data-box=\"tx\">{}</select></label><div id=\"tx\">{}</div></figure>",
            opts, views
        )
    }

    pub fn positions(&mut self) {
        let a = self.a;
        let op = &a.open_positions;
        if op.is_empty() {
            return;
        }
        let mut parts = Vec::new();
        // at Model: Kalman filter, with positions valued at the model: each value's error band after it, a group's
        // its contracts' added up
        let bands = self.position_bands();
        let pos_pm = |t: &mut Tbl, xs: &[&crate::analysis::OpenPos], basis: f64, price: bool| {
            let bs: Vec<(&str, f64)> = xs.iter().filter_map(|x| bands.get(&x.symbol).map(|b| (x.symbol.as_str(), b * x.qty * x.multiplier))).collect();
            if bs.is_empty() {
                return;
            }
            let b = rp::add_bands(bs);
            if price {
                // per share, like the column (a plain number)
                t.pm("Price", bands.get(&xs[0].symbol).filter(|b| **b > 0.0).map(|b| format!("±{}", util::num(*b, 4))));
            }
            t.pm("Value", super::pm_usd(Some(b), 2));
            t.pm("Unrealized", super::pm_usd(Some(b), 2));
            if basis != 0.0 {
                t.pm("%", super::pm_pct(Some(b / basis.abs()), 1));
            }
        };
        // each open option position's DTE badge (trading sessions to expiration)
        let xb: std::collections::HashMap<String, String> = op.iter().map(|x| (x.symbol.clone(), self.exp_badge(&[x.symbol.as_str()]))).collect();
        let dte: std::collections::HashMap<String, i64> = op.iter().filter_map(|x| crate::occ::parse_occ(&x.symbol).map(|c| (x.symbol.clone(), self.dte_sessions(c.expiry)))).collect();
        let xb_txt = |sym: &str| dte.get(sym).map(|n| format!(" · DTE{}", n)).unwrap_or_default();
        // unrealized against what closing each position is measured by (its cost group's cash in), as in the tables
        let upl_of = |x: &crate::analysis::OpenPos| x.market_value - a.close_basis(&[(x.symbol.clone(), x.qty)]);
        let mut p: Vec<_> = op.iter().filter(|x| !x.unrealized_pl.is_nan() && !upl_of(x).is_nan()).collect();
        crate::util::sort_by(&mut p, |x, y| util::fcmp(upl_of(x), upl_of(y)));
        let data = vec![json!({"type": "bar", "orientation": "h", "y": p.iter().map(|x| format!("{}{}", leg(&x.symbol), xb_txt(&x.symbol))).collect::<Vec<_>>(),
            "x": jvec(&p.iter().map(|x| upl_of(x)).collect::<Vec<_>>(), 2),
            "marker": {"color": p.iter().map(|x| pn(upl_of(x))).collect::<Vec<_>>()}, "showlegend": false,
            "customdata": p.iter().map(|x| { let b = x.market_value - upl_of(x); json!([jr(x.market_value, 4), jr(if b != 0.0 { upl_of(x) / b.abs() } else { 0.0 }, 4)]) }).collect::<Vec<_>>(),
            "hovertemplate": "%{y}<br>%{x:$,.2f} (%{customdata[1]:+.1%})<br>value %{customdata[0]:$,.2f}<extra></extra>"})];
        let sub = format!(
            "Total {} on cost basis {}; cost basis is fee-inclusive.",
            money(p.iter().map(|x| x.market_value).sum::<f64>() - a.close_basis(&p.iter().map(|x| (x.symbol.clone(), x.qty)).collect::<Vec<_>>()), true, 2),
            money(a.close_basis(&p.iter().map(|x| (x.symbol.clone(), x.qty)).collect::<Vec<_>>()), false, 2)
        );
        parts.push(self.fig("f_unreal", data, json!({"xaxis": {"tickprefix": "$"}, "margin": {"l": 150}}), (22 * p.len() as i64 + 60).max(300), "", "Unrealized P&L by position", &sub, false));
        let mut stocks: Vec<_> = op.iter().filter(|x| !x.is_option && !x.market_value.is_nan()).collect();
        crate::util::sort_by(&mut stocks, |x, y| util::fcmp_desc(x.market_value, y.market_value));
        if !stocks.is_empty() {
            let tot: f64 = stocks.iter().map(|x| x.market_value).sum();
            let data = vec![json!({"type": "bar", "x": stocks.iter().map(|x| x.symbol.clone()).collect::<Vec<_>>(),
                "y": jvec(&stocks.iter().map(|x| x.market_value / tot).collect::<Vec<_>>(), 4), "marker": {"color": S[0]}, "showlegend": false,
                "customdata": jvec(&stocks.iter().map(|x| x.market_value).collect::<Vec<_>>(), 2),
                "hovertemplate": "%{x}: %{y:.1%} · %{customdata:$,.2f}<extra></extra>"})];
            let top3: f64 = stocks.iter().take(3).map(|x| x.market_value).sum();
            let sub = format!("Top 3 = {} of {}", pct(top3 / tot, false, 0), money(tot, false, 0));
            parts.push(self.fig("f_conc", data, json!({"yaxis": {"tickformat": ".0%"}, "bargap": 0.3}), 280, "", "Stock concentration (share of long stock value)", &sub, false));
        }
        let orders = O::parse_orders(&a.bundle.orders);
        let cols = ["Symbol", "Qty", "Avg cost (eff.)", "Broker avg", "Price", "Value", "Cost basis", "Unrealized", "P&L at natural", "%"];
        let priced: Vec<&str> = self.priced_cols(&["Price", "Value", "Unrealized", "%"]).to_vec();
        let mk = |cols: &[&str], priced: &[&str]| {
            Tbl::new(cols)
                .priced(priced)
                .f("Qty", |c| match c {
                    Cell::S(t) => t.clone(),
                    c if c.f().is_nan() => String::new(),
                    c => util::g(c.f()),
                })
                .f("Avg cost (eff.)", super::fnum(4))
                .f("Broker avg", super::fnum(4))
                .f("Price", super::fnum(4))
                .f("Value", super::fm(false, 2))
                .f("Cost basis", super::fm(false, 2))
                .f("Unrealized", super::fm(true, 2))
                .f("P&L at natural", super::fm(true, 2))
                .f("P&L if filled", super::fm(true, 2))
                .f("Weight", super::fp(false, 1))
                .f("%", super::fp(true, 1))
        };
        let this_year = chrono::Datelike::year(&self.today());
        // option contracts as "11/20 1C" (the group row names the underlying), with the year when not this one
        let short = |sym: &str| match crate::occ::parse_occ(sym) {
            Some(c) => format!(
                "{} {}{}",
                c.expiry.format(if chrono::Datelike::year(&c.expiry) == this_year { "%m/%d" } else { "%m/%d/%y" }),
                util::g(c.strike),
                c.right
            ),
            None => sym.to_string(),
        };
        // cost basis, unrealized and % against what closing the position is measured by (its cost group's
        // cash in, as in every close popup)
        let basis = |x: &crate::analysis::OpenPos| a.close_basis(&[(x.symbol.clone(), x.qty)]);
        // what a position is worth closed at the natural (a long sells at the bid, a short buys at the ask)
        let nat = |x: &crate::analysis::OpenPos| x.qty * super::options::natural_px(a, &x.symbol, x.qty) * x.multiplier;
        let row = |x: &crate::analysis::OpenPos| {
            let b = basis(x);
            vec![
                Cell::s(short(&x.symbol)),
                Cell::F(x.qty),
                Cell::F(x.avg_price),
                Cell::F(x.broker_avg_price),
                Cell::F(x.price),
                Cell::F(x.market_value),
                Cell::F(b),
                position_close_cell(a, x, b, &orders),
                Cell::F(nat(x) - b),
                Cell::F(if b != 0.0 { (x.market_value - b) / b.abs() } else { f64::NAN }),
            ]
        };
        // the stock table's own columns: each position's share of the account's equity (the header's), and what
        // its open closing order makes if it fills
        let equity = a.stats.as_ref().map(|s| s.ending_equity).or_else(|| a.bundle.account.as_ref().and_then(|x| crate::jv::ff(x, "equity"))).filter(|e| *e > 0.0).unwrap_or(f64::NAN);
        let stock_cols = ["Symbol", "Qty", "Avg cost (eff.)", "Broker avg", "Price", "Value", "Weight", "Cost basis", "Unrealized", "P&L at natural", "P&L if filled", "%"];
        let mut st = mk(&stock_cols, self.priced_cols(&["Price", "Value", "Weight", "Unrealized", "%"]));
        for x in op.iter().filter(|x| !x.is_option) {
            let mut r = row(x);
            r.insert(9, position_fill_cell(a, x, basis(x), &orders));
            r.insert(6, Cell::F(x.market_value / equity));
            st.push(r);
            st.badge("Symbol", xb[&x.symbol].clone());
        }
        if !st.rows.is_empty() {
            parts.push(format!(
                "<figure class=\"card wide\"><h3>Open stock positions</h3><p class=\"sub\">Avg cost = fee-inclusive cost basis ÷ quantity from the ledger; “Broker avg” is Alpaca’s figure for comparison. Click Unrealized to close a position at a chosen profit, or a position’s row to see its transactions below.</p>{}</figure>",
                table(&st, "t_pos", &["Unrealized", "P&L at natural", "P&L if filled", "%"])
            ));
        }
        parts.push(self.stock_transactions());
        parts.push(self.dividend_card());
        // options: one collapsible group per underlying, its total first
        let mut by: std::collections::BTreeMap<&str, Vec<&crate::analysis::OpenPos>> = std::collections::BTreeMap::new();
        for x in op.iter().filter(|x| x.is_option) {
            by.entry(x.underlying.as_str()).or_default().push(x);
        }
        if !by.is_empty() {
            let mut ot = mk(&cols, &priced);
            for (und, xs) in &by {
                let val: f64 = xs.iter().map(|x| x.market_value).sum();
                let all: Vec<(String, f64)> = xs.iter().map(|x| (x.symbol.clone(), x.qty)).collect();
                let cost = a.close_basis(&all);
                let upl = val - cost;
                let n: f64 = xs.iter().map(|x| x.qty.abs()).sum();
                // the whole underlying's options: close them all at a chosen profit
                let legs: Vec<(String, f64)> = xs.iter().filter(|x| x.qty.fract() == 0.0).map(|x| (x.symbol.clone(), x.qty)).collect();
                let tot_upl = if legs.len() == xs.len() && !upl.is_nan() && legs.len() <= 4 {
                    let (id, refs, _) = super::options::closer(a, &legs, cost, val, &orders, "1");
                    Cell::OrderF(upl, id, refs)
                } else {
                    Cell::F(upl)
                };
                ot.push_grouped(
                    vec![
                        Cell::s(*und),
                        Cell::s(format!("{} contract{} · {} leg{}", util::g(n), if n == 1.0 { "" } else { "s" }, xs.len(), if xs.len() == 1 { "" } else { "s" })),
                        Cell::s(""),
                        Cell::s(""),
                        Cell::s(""),
                        Cell::F(val),
                        Cell::F(cost),
                        tot_upl,
                        Cell::F(xs.iter().map(|x| nat(x)).sum::<f64>() - cost),
                        Cell::F(if cost != 0.0 { upl / cost.abs() } else { f64::NAN }),
                    ],
                    und,
                    true,
                );
                pos_pm(&mut ot, xs, cost, false);
                for x in xs {
                    ot.push_grouped(row(x), und, false);
                    ot.badge("Symbol", xb[&x.symbol].clone());
                    pos_pm(&mut ot, &[x], basis(x), true);
                }
            }
            parts.push(format!(
                "<figure class=\"card wide\"><h3>Open option positions</h3><p class=\"sub\">One row per underlying: ▸ shows its contracts. Prices are per share (× 100 per contract), {}: Alpaca’s own marks can sit at the closing side of wide quotes. Click Unrealized to close a contract, or a whole underlying (up to 4 legs), at a chosen profit.</p>{}</figure>",
                self.valued_at(),
                table(&ot, "t_pos_opt", &["Unrealized", "P&L at natural", "%"])
            ));
        }
        if let Some(t) = self.closing_orders() {
            parts.push(t);
        }
        // positions no open order closes: one collapsible group per underlying
        let covered = |x: &crate::analysis::OpenPos| orders.iter().any(|o| o.legs.iter().any(|l| l.symbol == x.symbol && (l.ratio > 0.0) != (x.qty > 0.0)));
        // shares that secure short calls (100 per net short call, held or in an open sell-to-open order)
        // are spoken for: they leave the card, or reduce the shares shown
        let mut secured: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
        {
            let mut calls: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
            for x in op.iter().filter(|x| x.is_option) {
                if crate::occ::parse_occ(&x.symbol).map(|c| c.right == 'C').unwrap_or(false) {
                    *calls.entry(x.underlying.clone()).or_insert(0.0) += x.qty;
                }
            }
            for (u, q) in calls {
                if q < 0.0 {
                    *secured.entry(u).or_insert(0.0) += -q * 100.0;
                }
            }
            for o in &orders {
                let net: f64 = o.legs.iter().filter(|l| crate::occ::parse_occ(&l.symbol).map(|c| c.right == 'C').unwrap_or(false) && l.intent != "close").map(|l| l.ratio * o.units).sum();
                if net < 0.0 {
                    *secured.entry(o.underlying.clone()).or_insert(0.0) += -net * 100.0;
                }
            }
        }
        let mut trimmed: Vec<crate::analysis::OpenPos> = Vec::new();
        let mut n_secured = 0.0;
        for x in op.iter().filter(|x| x.qty != 0.0 && !covered(x)) {
            let sec = if x.is_option || x.qty < 0.0 { 0.0 } else { secured.get(&x.symbol).copied().unwrap_or(0.0).min(x.qty) };
            if sec <= 0.0 {
                trimmed.push(x.clone());
                continue;
            }
            n_secured += sec;
            let left = x.qty - sec;
            if left > 1e-9 {
                let k = left / x.qty;
                let mut y = x.clone();
                y.qty = left;
                y.market_value *= k;
                y.cost_basis *= k;
                y.unrealized_pl *= k;
                trimmed.push(y);
            }
        }
        let mut un: std::collections::BTreeMap<&str, Vec<&crate::analysis::OpenPos>> = std::collections::BTreeMap::new();
        for x in &trimmed {
            un.entry(if x.is_option { x.underlying.as_str() } else { x.symbol.as_str() }).or_default().push(x);
        }
        if !un.is_empty() {
            let mut nt = mk(&cols, &priced);
            let n_pos: usize = un.values().map(|v| v.len()).sum();
            for (und, xs) in &un {
                let val: f64 = xs.iter().map(|x| x.market_value).sum();
                let all: Vec<(String, f64)> = xs.iter().map(|x| (x.symbol.clone(), x.qty)).collect();
                let cost = a.close_basis(&all);
                let upl = val - cost;
                if xs.len() == 1 {
                    // a single position: no group, just its row (named with the underlying)
                    let mut r = row(xs[0]);
                    if xs[0].is_option {
                        r[0] = Cell::s(format!("{} {}", und, short(&xs[0].symbol)));
                    }
                    nt.push(r);
                    nt.badge("Symbol", xb.get(&xs[0].symbol).cloned().unwrap_or_default());
                    pos_pm(&mut nt, &[xs[0]], basis(xs[0]), true);
                    continue;
                }
                let opts: Vec<(String, f64)> = xs.iter().filter(|x| x.is_option && x.qty.fract() == 0.0).map(|x| (x.symbol.clone(), x.qty)).collect();
                let tot_upl = if opts.len() == xs.len() && opts.len() <= 4 && !upl.is_nan() {
                    let (id, refs, _) = super::options::closer(a, &opts, cost, val, &orders, "2");
                    Cell::OrderF(upl, id, refs)
                } else {
                    Cell::F(upl)
                };
                nt.push_grouped(
                    vec![Cell::s(*und), Cell::s(format!("{} positions", xs.len())), Cell::s(""), Cell::s(""), Cell::s(""), Cell::F(val), Cell::F(cost), tot_upl,
                         Cell::F(xs.iter().map(|x| nat(x)).sum::<f64>() - cost), Cell::F(if cost != 0.0 { upl / cost.abs() } else { f64::NAN })],
                    und,
                    true,
                );
                pos_pm(&mut nt, xs, cost, false);
                for x in xs {
                    nt.push_grouped(row(x), und, false);
                    nt.badge("Symbol", xb.get(&x.symbol).cloned().unwrap_or_default());
                    pos_pm(&mut nt, &[x], basis(x), true);
                }
            }
            parts.push(format!(
                "<figure class=\"card wide\"><h3>Open positions with no closing order</h3><p class=\"sub\">{} position{} no open order would close{}. Click Unrealized to place a closing order at a chosen profit (for a whole underlying when it is all options, up to 4 legs).</p>{}</figure>",
                n_pos,
                if n_pos == 1 { "" } else { "s" },
                if n_secured > 0.0 { format!("; {} share{} securing short calls (100 per contract, held or in open orders) are left out", util::g(n_secured), if n_secured == 1.0 { "" } else { "s" }) } else { String::new() },
                table(&nt, "t_pos_open", &["Unrealized", "P&L at natural", "%"])
            ));
        }
        self.section("positions", "Positions", parts.concat());
    }

    /// Open orders with at least one leg that closes (part of) an open position: what they close, the
    /// prices, and the P&L if filled at the limit against the fee-inclusive cost basis.
    fn closing_orders(&mut self) -> Option<String> {
        let a = self.a;
        let mut allo = O::parse_orders(&a.bundle.orders);
        if allo.is_empty() {
            return None;
        }
        let market = self.market().cloned();
        O::evaluate(&mut allo, &a.ledger, &a.open_positions, &a.bundle.option_snapshots, &|u| spot_from(a, u), &self.now, market.as_ref());
        let pos_of = |sym: &str| a.open_positions.iter().find(|p| p.symbol == sym && p.qty != 0.0);
        let bands = self.position_bands();
        let (mid_col, nat_col) = quote_cols(a);
        let mut tb = Tbl::new(&["#", "Underlying", "Legs", "Order", "Limit", mid_col, nat_col, "Cost basis", "Unrealized", "P&L at natural", "P&L if filled"])
            .priced(self.priced_cols(&["Unrealized"]))
            .f("Cost basis", super::fm(false, 2))
            .f("Unrealized", super::fm(true, 2))
            .f("P&L at natural", super::fm(true, 2))
            .f("P&L if filled", super::fm(true, 2));
        let mut k = 0;
        for o in &allo {
            let units = o.units;
            let mut closes = Vec::new();
            let mut closed_legs: Vec<(String, f64)> = Vec::new();
            let mut value = 0.0;          // market value of what it closes (NaN if any is unknown)
            let mut natural = 0.0;        // ... closed at the natural instead
            let mut all_close = true;
            for l in &o.legs {
                let q = l.ratio * units;                      // signed: + buy, − sell
                match pos_of(&l.symbol).filter(|p| (p.qty > 0.0) != (q > 0.0)) {
                    Some(p) => {
                        let closed = q.abs().min(p.qty.abs()) * p.qty.signum();
                        closed_legs.push((p.symbol.clone(), closed));
                        value += p.market_value / p.qty * closed;
                        natural += closed * super::options::natural_px(a, &p.symbol, p.qty) * p.multiplier;
                        if q.abs() > p.qty.abs() + 1e-9 {
                            all_close = false;            // also opens the other way
                        }
                        let sign = if closed > 0.0 { "long" } else { "short" };
                        let what = if p.is_option { leg(&p.symbol) } else { format!("{} sh", p.symbol) };
                        let part = if closed.abs() + 1e-9 < p.qty.abs() { format!(" (of {})", util::g(p.qty.abs())) } else { String::new() };
                        closes.push(format!("{} {} {}{}", sign, util::g(closed.abs()), what, part));
                    }
                    None => all_close = false,
                }
            }
            if closes.is_empty() {
                continue;
            }
            // what it closes is measured against its cost group's cash in, as in every close popup
            let basis = a.close_basis(&closed_legs);
            k += 1;
            let kind = match (o.order_type.as_str(), o.stop) {
                (t, Some(sp)) if t.contains("stop") => format!("{} · stop ${} · {}", t.replace('_', " "), commas(sp, 2), o.tif.to_uppercase()),
                (t, _) => format!("{} · {}", t.replace('_', " "), o.tif.to_uppercase()),
            };
            // cash at the limit (a credit is cash in) less the cost basis of what it closes
            let pnl = match o.net {
                Some(n) if all_close && !o.net_is_estimate => -n * units * o.mult() - basis,
                _ => f64::NAN,
            };
            let bases = super::options::partial_bases(a, &closed_legs, basis, units);
            let wb = |c: Cell, profit: bool| if pnl.is_nan() { c } else { with_basis(c, basis, &bases, units * o.mult(), profit) };
            tb.push(vec![
                Cell::I(k),
                Cell::s(&o.underlying),
                Cell::Tip(o.legs_label(), format!("Closes {}", closes.join(", "))),
                Cell::s(kind),
                wb(limit_cell(o), false),
                Cell::s(px(o.mid_now, false)),
                wb(price_cell(o, o.natural), false),
                Cell::F(basis),
                // clicking it opens the popup set to close at that profit (today's market value)
                match wb(limit_cell(o), true) {
                    Cell::Order(_, id, refs) if !pnl.is_nan() && !(value - basis).is_nan() => {
                        let mut v: Value = serde_json::from_str(&refs).unwrap_or(json!({}));
                        v["target"] = jr(value - basis, 2);
                        Cell::OrderF(value - basis, id, v.to_string())
                    }
                    _ => Cell::F(value - basis),
                },
                Cell::F(natural - basis),
                match wb(limit_cell(o), true) {
                    Cell::Order(_, id, refs) if !pnl.is_nan() => Cell::OrderF(pnl, id, refs),
                    _ => Cell::F(pnl),
                },
            ]);
            tb.badge("Legs", self.exp_badge(&closed_legs.iter().map(|x| x.0.as_str()).collect::<Vec<_>>()));
            // at Model: Kalman filter, valued at the model: what it closes, its error band
            let bs: Vec<(&str, f64)> = closed_legs.iter().filter_map(|(sym, q)| bands.get(sym).map(|b| (sym.as_str(), b * q * pos_of(sym).map(|p| p.multiplier).unwrap_or(100.0)))).collect();
            if !bs.is_empty() {
                tb.pm("Unrealized", super::pm_usd(Some(rp::add_bands(bs)), 2));
            }
        }
        if tb.rows.is_empty() {
            return None;
        }
        Some(format!(
            "<figure class=\"card wide\"><h3>Open orders that close positions</h3><p class=\"sub\">Every open order with a leg that closes (part of) a position above; hover the legs for what it closes. <b>Cost basis</b> is the fee-inclusive basis of what it closes; <b>Unrealized</b> is what that part is up or down now (market value − cost basis); <b>P&amp;L if filled</b> = cash at your limit − that basis, before closing fees (– for stop/market orders, or when a leg also opens a new position). Click a limit or natural price to change the order, a P&amp;L to set the limit from a profit, or Unrealized to close at today\u{2019}s profit.</p>{}</figure>",
            table(&tb, "t_closing", &["Unrealized", "P&L at natural", "P&L if filled"])
        ))
    }

    pub fn notes(&mut self) {
        let a = self.a;
        let mut items = Vec::new();
        match &a.reconciliation {
            Some(Recon::Matched(ok)) => items.push(format!(
                "<li><b>Ledger vs. broker positions:</b> {}</li>",
                if *ok { "rebuilt positions match the broker exactly." } else { "some rebuilt positions differ from the broker (history may be incomplete)." }
            )),
            Some(Recon::Rows(rows)) => {
                let body = if rows.is_empty() {
                    "every open quantity matches Alpaca exactly.".to_string()
                } else {
                    let mut tb = Tbl::new(&["symbol", "ledger_qty", "broker_qty", "diff"]);
                    for r in rows {
                        tb.push(vec![Cell::s(&r.symbol), Cell::F(r.ledger_qty), Cell::F(r.broker_qty), Cell::F(r.diff)]);
                    }
                    format!("{} mismatches – history may be incomplete:{}", rows.len(), table(&tb, "t_rec", &[]))
                };
                items.push(format!("<li><b>Ledger vs. broker positions:</b> {}</li>", body));
            }
            None => {}
        }
        let cs = &a.cash_summary;
        let fee_amt = if self.share { String::new() } else { format!(" {} total; {} folded into fill prices", money(cs.fees, false, 2), money(cs.fees_in_trades, false, 2)) };
        items.push(format!(
            "<li><b>Fees:</b>{} (order-linked fees to their order, daily regulatory fees to that day's fills: TAF/REG→sells, ORF/OCC→option contracts, CAT→all executions).</li>",
            if fee_amt.is_empty() { " folded into fill prices".to_string() } else { fee_amt }
        ));
        items.push("<li><b>Assignments & exercises</b> close the option at $0 and deliver stock at the strike, as Alpaca books them: the option premium stays on the option, the stock P&L starts at the strike.</li>".into());
        items.push("<li><b>Returns</b> are time-weighted (Modified Dietz, flows at start of day) so deposits never count as performance. Benchmarks are run with the same deposits on the same days.</li>".into());
        if let (Some(start), false) = (a.start, self.share) {
            let early: Vec<f64> = a.ledger.closed_df().iter().filter(|t| util::ny_date(&t.close_time) < start).map(|t| t.pnl).collect();
            if !early.is_empty() {
                items.push(format!(
                    "<li><b>Window:</b> analysis starts {}. {} earlier closed lots ({}) are excluded; set an earlier start date to include them.</li>",
                    start.format("%b %d, %Y"),
                    early.len(),
                    money(early.iter().sum(), true, 2)
                ));
            }
        }
        for w in &a.warnings {
            items.push(format!("<li>{}</li>", esc(w)));
        }
        let _: Option<HashMap<(), ()>> = None;
        self.section("notes", "Method & data checks", format!("<div class=\"card wide prose\"><ul>{}</ul></div>", items.concat()));
    }
}
