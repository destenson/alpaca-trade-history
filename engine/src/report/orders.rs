//! Orders, Positions and Notes tabs, and the re-pricing input card.

use std::collections::HashMap;

use chrono::NaiveDate;
use serde_json::{json, Value};

use super::{jf, jr, jvec, leg, lim, pn, slug, spot_from, table, when, Cell, Report, Tbl, GAIN, LOSS, NEUTRAL, S};
use crate::analysis::Recon;
use crate::fillodds::fill_odds;
use crate::orders::{self as O, PendingOrder};
use crate::reprice as rp;
use crate::util::{self, commas, esc, interp, money, num, pct, pyfmt_pct};

fn px(v: Option<f64>, est: bool) -> String {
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
    if o.max_gain.is_infinite() || o.max_loss.is_infinite() || o.max_loss == 0.0 || o.max_loss.is_nan() {
        return f64::NAN;
    }
    o.max_gain / -o.max_loss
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

/// The limit price, clickable in the app to change it: carries the order id and the reference prices
/// (per spread, debit positive) the change-price popup shows next to the input.
fn limit_cell(o: &PendingOrder) -> Cell {
    order_cell(o, px(o.net, o.net_is_estimate), None)
}

/// A reference price (natural, estimate): clicking it opens the change-price popup prefilled with it.
fn price_cell(o: &PendingOrder, v: Option<f64>) -> Cell {
    order_cell(o, px(v, false), v)
}

fn order_cell(o: &PendingOrder, text: String, prefill: Option<f64>) -> Cell {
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
fn position_close_cell(p: &crate::analysis::OpenPos, orders: &[PendingOrder]) -> Cell {
    let upl = p.unrealized_pl;
    if upl.is_nan() || p.qty == 0.0 || p.qty.fract() != 0.0 {
        return Cell::F(upl);
    }
    let mult = if p.is_option { 100.0 } else { 1.0 };
    let what = if p.is_option { leg(&p.symbol) } else { format!("{} sh", p.symbol) };
    let mut refs = json!({"basis": jr(p.cost_basis, 2), "target": jr(upl, 2),
        "label": format!("{} close · {}{} {}", p.underlying, if p.qty > 0.0 { "+" } else { "" }, util::g(p.qty), what)});
    let exact = orders.iter().find(|o| o.order_type == "limit" && o.legs.len() == 1 && o.legs[0].symbol == p.symbol && (o.legs[0].ratio * o.units + p.qty).abs() < 1e-9);
    let id = match exact {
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

/// For an order that only closes positions: the cost basis of what it closes and the dollars per point of
/// price (units × multiplier), so the popup can work from a target profit; `profit` opens it on that input.
fn with_basis(c: Cell, basis: f64, scale: f64, profit: bool) -> Cell {
    match c {
        Cell::Order(t, id, refs) => {
            let mut v: Value = serde_json::from_str(&refs).unwrap_or(json!({}));
            v["basis"] = jr(basis, 2);
            v["scale"] = jf(scale);
            if profit {
                v["profit"] = json!(true);
            }
            Cell::Order(t, id, v.to_string())
        }
        c => c,
    }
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
        O::evaluate(&mut allo, &a.ledger, &a.open_positions, snaps, &|u| spot_from(a, u), today, Some(&market));
        let skipped_close = allo.iter().filter(|o| o.is_option && o.effect == "close").count();
        let skipped_stock = allo.iter().filter(|o| !o.is_option).count();
        let mut skipped = Vec::new();
        if skipped_close > 0 {
            skipped.push(format!("{} closing option order{}", skipped_close, if skipped_close != 1 { "s" } else { "" }));
        }
        if skipped_stock > 0 {
            skipped.push(format!("{} stock order{}", skipped_stock, if skipped_stock != 1 { "s" } else { "" }));
        }
        let skip_note = if skipped.is_empty() {
            String::new()
        } else {
            format!("<p class=\"note\">Not projected here: {} (take-profits and exits on positions you already hold).</p>", skipped.join(" and "))
        };
        let closing: Vec<PendingOrder> = allo.iter().filter(|o| o.is_option && o.effect == "close").cloned().collect();
        let mut opening: Vec<PendingOrder> = allo.into_iter().filter(|o| o.is_option && o.effect != "close").collect();
        if opening.is_empty() {
            self.section("orders", "Orders", format!("<p class=\"empty\">No open option strategy orders.</p>{}", skip_note));
            return;
        }
        opening.sort_by(|x, y| {
            (x.expiry.unwrap_or(NaiveDate::MAX), x.underlying.clone(), x.submitted.map(|s| s.timestamp_micros()).unwrap_or(0))
                .cmp(&(y.expiry.unwrap_or(NaiveDate::MAX), y.underlying.clone(), y.submitted.map(|s| s.timestamp_micros()).unwrap_or(0)))
        });
        for o in opening.iter_mut() {
            o.fill = if o.model.is_some() { fill_odds(o, &market, 0.0) } else { None };
        }
        let priced: Vec<usize> = (0..opening.len()).filter(|&i| opening[i].curves.is_some()).collect();
        let w = when(&market);

        // ---- tiles
        let net: f64 = opening.iter().filter_map(|o| o.net.map(|n| n * o.units * o.mult())).sum();
        // a worst case that is still a gain (e.g. an inverted strangle bought at $0) counts as no loss
        let fin_loss: Vec<f64> = priced.iter().map(|&i| opening[i].max_loss.min(0.0)).filter(|v| !v.is_infinite()).collect();
        let fin_gain: Vec<f64> = priced.iter().map(|&i| opening[i].max_gain).filter(|v| !v.is_infinite()).collect();
        let n_unl = priced.iter().filter(|&&i| opening[i].max_loss.is_infinite()).count();
        let pops: Vec<f64> = priced.iter().filter_map(|&i| opening[i].pop).collect();
        let edge: Vec<f64> = opening.iter().filter(|o| o.mid_now.is_some() && o.net.is_some() && !o.net_is_estimate).map(|o| o.mid_now.unwrap() - o.net.unwrap()).collect();
        let nearest = opening.iter().filter_map(|o| o.expiry).min();
        let und_set: Vec<&str> = {
            let mut v: Vec<&str> = opening.iter().map(|o| o.underlying.as_str()).collect();
            v.sort();
            v.dedup();
            v
        };
        let mut stale: Vec<&rp::Underlying> = market.underlyings.values().filter(|u| u.stale() && und_set.contains(&u.symbol.as_str())).collect();
        stale.sort_by(|x, y| y.mv().abs().partial_cmp(&x.mv().abs()).unwrap_or(std::cmp::Ordering::Equal));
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
            ("Limits vs mid".into(), if edge.is_empty() { "–".into() } else { format!("{}/{}", edge.iter().filter(|e| **e >= -0.005).count(), edge.len()) },
                "priced at or better than the quoted mid (less likely to fill)".into()),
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
        let mut parts = vec![Self::tiles(&tiles)];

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
                "At your limit price, held to expiration, fees excluded. Undefined-risk sides are left off the bars (see the table). Top axis, market-implied estimates rather than forecasts: ◆ chance of profit at expiration (from the legs' implied vol, lognormal, no drift); ○ chance the order fills (before it expires; this session for DAY orders). ★ on the dollar axis: expected profit, a rough guide = chance of filling × chance of profit × max profit.", true));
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
        let mut entry = Tbl::new(&["#", "Underlying", "Strategy", "Legs", "DTE", "Limit", "Mid (quoted)", "Natural", "Edge vs mid", est_col, "Edge vs est.", "TIF", "Placed"])
            .f("Edge vs mid", super::fm(true, 2))
            .f("Edge vs est.", super::fm(true, 2));
        let mut payoff = Tbl::new(&["#", "Underlying", "Strategy", "Legs", "Expires", "Limit", "Natural", "Max profit", "Max loss", "Reward/risk", "Profit zone", "Prob. profit", "Fill", "Exp. profit"])
            .f("Max profit", super::flim())
            .f("Max loss", super::flim_loss())
            .f("Reward/risk", super::fnum(2))
            .f("Prob. profit", super::fp(false, 0))
            .f("Fill", super::fp(false, 0))
            .f("Exp. profit", super::flim());
        for (k, o) in opening.iter().enumerate() {
            let em = match (o.mid_now, o.net) {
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
                Cell::s(o.tif.to_uppercase()),
                placed,
            ]);
            entry.push(r);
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
        }
        let legs_note = "<b>Legs</b>: blue = buy, red = sell, a quantity only when it isn't 1, each expiry written once.";
        parts.push(format!(
            "<figure class=\"card wide\"><h3>Entry: prices and estimates</h3><p class=\"sub\">Net price per spread: debit you pay or credit you receive. Mid/natural are the last quotes (stale while the market is closed); <b>Est.</b> is the model value at {} from the re-pricing inputs above. <b>Edge</b> = dollars your limit is better than the mid / estimate (blue: a better price, but less likely to fill; red: you are paying up). {}</p>{}</figure>",
            w,
            legs_note,
            table(&entry, "t_orders", &["Edge vs mid", "Edge vs est."])
        ));
        parts.push(format!(
            "<figure class=\"card wide\"><h3>If filled: payoff and odds</h3><p class=\"sub\">Each order held to expiration after filling at your limit, fees excluded. <b>Prob. profit</b> is the market-implied chance the underlying finishes past breakeven at the first expiry (lognormal at the legs' IV, no drift). <b>Fill</b> is the chance it fills, from the Chance of filling simulation (before the order expires; this session for DAY orders); <b>Exp. profit</b> = Fill × Prob. profit × Max profit, a rough guide. {}{}</p>{}</figure>",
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
        ft = ft.f("Exp. profit", super::flim());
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
        }
        if !ft.rows.is_empty() {
            parts.push(format!(
                "<figure class=\"card wide\" id=\"fillodds\"><h3>Chance of filling</h3><p class=\"sub\">Chance the estimated value of each order reaches your limit within the next 1, 2, 3, 5 and 8 trading sessions (DAY orders only have the session they live for). GTC orders also show the chance before they expire: the first option expiration, or Alpaca's 90-day GTC limit. Simulated from the re-pricing price at the legs' implied volatility, re-pricing the spread every half hour of trading; it measures the fair value touching your limit, so treat it as a guide: actual fills also depend on the bid/ask and market makers.</p>{}</figure>",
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
            let (label, cur, mut stats, comb_ml, comb_mg, sp, exp_lbl, model, net_total, um, rows_k, est_total);
            let no_market = os.iter().all(|&i| opening[i].unpriced());
            if *all {
                let refs: Vec<&PendingOrder> = os.iter().map(|&i| &opening[i]).collect();
                let Some(d) = O::combine(&refs, &a.open_positions, snaps, today, Some(&market)) else { continue };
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
                cur = d.curves;
            } else {
                let o = &opening[os[0]];
                let k = os[0] + 1;
                label = format!("#{} {} @ {}", k, name(o), px(o.net, o.net_is_estimate));
                cur = o.curves.clone().unwrap();
                stats = format!(
                    "{} · limit {} (quoted mid {}, natural {}) · max profit {} · max loss {} · reward/risk {} · profit zone {}{}",
                    o.legs_label(),
                    px(o.net, o.net_is_estimate),
                    px(o.mid_now, false),
                    px(o.natural, false),
                    lim(o.max_gain),
                    super::lim_loss(o.max_loss),
                    num(rr(o), 2),
                    super::zones_text(&o.zones),
                    o.pop.map(|p| format!(" · prob. of profit ~{}", pyfmt_pct(p, 0, false))).unwrap_or_default()
                );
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
            let mut data = vec![json!({"type": "scatter", "mode": "lines", "name": "Order at expiration", "x": super::jraw(&cur.x), "y": super::jraw(&cur.expiry), "line": {"color": S[0], "width": 2.5}})];
            if !no_market {      // with no quotes, a value before expiration would rest on a guessed volatility
                data.push(json!({"type": "scatter", "mode": "lines", "name": open_name, "x": super::jraw(&cur.x), "y": super::jraw(&cur.today), "line": {"color": S[0], "width": 1.5, "dash": "dot"}}));
            }
            let mut t_mark = Value::Null;
            let mut t_comb = Value::Null;
            if model.is_some() {
                let y0 = interp(sp, &cur.x, &cur.today);
                t_mark = json!(data.len());
                data.push(json!({"type": "scatter", "mode": "markers", "name": "Estimated P&L at that price", "x": [jf(sp)], "y": [jr(y0, 2)],
                    "marker": {"color": S[0], "size": 9, "symbol": "circle-open", "line": {"width": 2}}, "hovertemplate": "est. P&L %{y:$,.2f}<extra></extra>"}));
            }
            if let (Some(pos), Some(comb)) = (&cur.position, &cur.combined) {
                data.push(json!({"type": "scatter", "mode": "lines", "name": "Current position at expiration", "x": super::jraw(&cur.x), "y": super::jraw(pos), "line": {"color": NEUTRAL, "width": 1.5}, "visible": "legendonly", "legendgroup": "pos"}));
                data.push(json!({"type": "scatter", "mode": "lines", "name": "Position + order at expiration", "x": super::jraw(&cur.x), "y": super::jraw(comb), "line": {"color": "var:ink", "width": 2, "dash": "dash"}, "visible": "legendonly", "legendgroup": "pos"}));
                if let (Some(m), Some(ct)) = (&model, &cur.combined_today) {
                    if m.pos.is_some() {
                        t_comb = json!(data.len());
                        data.push(json!({"type": "scatter", "mode": "lines", "name": "Position + order at next open (est.)", "x": super::jraw(&cur.x), "y": super::jraw(ct), "line": {"color": "var:ink", "width": 1.2, "dash": "dot"}, "visible": "legendonly", "legendgroup": "pos"}));
                    }
                }
            }
            let shapes = json!([{"type": "line", "x0": sp, "x1": sp, "yref": "paper", "y0": 0, "y1": 1, "line": {"color": "var:muted", "width": 1, "dash": "dot"}},
                                {"type": "line", "xref": "paper", "x0": 0, "x1": 1, "y0": 0, "y1": 0, "line": {"color": "var:axis", "width": 1}}]);
            let mu = market.underlyings.get(und);
            let spot_lbl = if mu.map(|u| u.stale()).unwrap_or(false) { "latest" } else { "spot" };
            let fid = if *all {
                format!("f_ord_{}", slug(&[und, "all"]))
            } else {
                let o = &opening[os[0]];
                let key = if o.id.is_empty() { o.legs_label() } else { o.id.clone() };
                format!("f_ord_{}", slug(&[und, &key]))
            };
            let xt = format!("{} price at expiration{}", und, exp_lbl.map(|e| format!(" ({})", e.format("%b %d"))).unwrap_or_default());
            let fig = self.fig(&fid, data, json!({"shapes": shapes, "hovermode": "x unified", "showlegend": true,
                "legend": {"orientation": "h", "y": -0.22, "yanchor": "top"},
                "xaxis": {"tickprefix": "$", "title": {"text": xt}}, "yaxis": {"tickprefix": "$"},
                "annotations": [{"x": sp, "yref": "paper", "y": 1, "text": format!("{} ${}", spot_lbl, commas(sp, 2)), "showarrow": false, "yanchor": "bottom", "font": {"size": 11}}]}),
                380, "", "", "", false);
            if let Some(m) = &model {
                self.rp_views.push(json!({"kind": "order", "fid": fid, "und": und, "x": super::jraw(&cur.x), "order": m.order.to_json(),
                    "pos": if t_comb.is_null() { Value::Null } else { m.pos.as_ref().map(|p| p.to_json()).unwrap_or(Value::Null) },
                    "net": jf(net_total), "um": um.map(jf).unwrap_or(Value::Null), "t_open": 1, "t_mark": t_mark, "t_comb": t_comb,
                    "est": format!("est_{}", vid), "rows": rows_k}));
            }
            if group_open.as_deref() != Some(und.as_str()) {
                opts.push(format!("{}<optgroup label=\"{}\">", if group_open.is_some() { "</optgroup>" } else { "" }, esc(und)));
                group_open = Some(und.clone());
            }
            opts.push(format!("<option value=\"{}\">{}</option>", vid, esc(&label)));
            views.push(format!("<div class=\"interp-view\" id=\"{}\"{}><p class=\"sub\">{}</p>{}</div>", vid, if views.is_empty() { "" } else { " hidden" }, stats, fig));
        }
        if group_open.is_some() {
            opts.push("</optgroup>".into());
        }
        if !views.is_empty() {
            parts.push(format!(
                "<figure class=\"card wide\"><h3>Payoff if filled</h3><label class=\"pick\">Order <select class=\"interp\" data-box=\"ob\">{}</select></label><div id=\"ob\">{}</div><p class=\"note\">P&amp;L at your limit price, fees excluded. Expiration curves value every leg at intrinsic (later-dated legs of calendars/diagonals are approximated). The dotted curve is the estimated value at {} from the re-pricing inputs. The chart shows only the selected order; where you already hold the underlying or options on it, click “Current position” or “Position + order” in the legend to add your position and the combined result after the fill.</p></figure>",
                opts.concat(),
                views.concat(),
                w
            ));
        }
        // ---- one card per underlying: every order on it together, like the Options tab's position cards
        for (gi, (und, os)) in groups.iter().enumerate() {
            parts.push(self.underlying_card(gi, und, os, &opening, &closing, today, &market));
        }
        parts.push(skip_note);
        self.section("orders", "Orders", parts.concat());
    }

    /// The orders on one underlying as if they all filled: each order's payoff, the total, the estimate
    /// now and at each later close, your current position on it and open orders that close part of it.
    #[allow(clippy::too_many_arguments)]
    fn underlying_card(&mut self, gi: usize, und: &str, os: &[usize], opening: &[PendingOrder], closing: &[PendingOrder], today: NaiveDate, market: &rp::Market) -> String {
        let a = self.a;
        let snaps = &a.bundle.option_snapshots;
        let w = when(market);
        let n = os.len();
        let no_market = os.iter().any(|&i| opening[i].unpriced());
        // the whole set: combined when there are several orders, the order itself otherwise
        let (cur, max_gain, max_loss, zones, net_total, est_total, model, sp) = if n > 1 {
            let refs: Vec<&PendingOrder> = os.iter().map(|&i| &opening[i]).collect();
            let Some(d) = O::combine(&refs, &a.open_positions, snaps, today, Some(market)) else { return String::new() };
            (d.curves, d.max_gain, d.max_loss, d.zones, d.net, d.est_open, d.model, d.spot)
        } else {
            let o = &opening[os[0]];
            let u = o.units * o.mult();
            (o.curves.clone().unwrap(), o.max_gain, o.max_loss, o.zones.clone(), o.net.unwrap_or(0.0) * u, o.est_open.map(|e| e * u), o.model.clone(), o.spot.unwrap())
        };
        let all = if n > 1 { format!("If all {} fill", n) } else { "If it fills".into() };
        let mut head = format!("{}: net {} · max profit {} · max loss {} · profit zone {}", all, px(Some(net_total), false), lim(max_gain), super::lim_loss(max_loss), super::zones_text(&zones));
        if cur.combined.is_some() {
            head.push_str(&format!(
                "<br>With your current {} position: max loss after {} {} · max profit {} · profit zone {}",
                esc(und),
                if n > 1 { "all fill" } else { "the fill" },
                super::lim_loss(cur.comb_max_loss),
                lim(cur.comb_max_gain),
                super::zones_text(&cur.comb_zones)
            ));
        }
        if model.is_some() {
            head.push_str(&format!("<br><span class=\"rp-est\" id=\"est_ou_{}\">Estimated value at {}: <b>{}</b> vs {} at your limits</span>", gi, w, px(est_total, false), px(Some(net_total), false)));
        }
        if no_market {
            head.push_str("<br>Some of these contracts have no quotes yet: the estimate curves appear once they all trade.");
        }

        // ---- chart: each order, all of them, the estimate now and at each later close
        let mut data = Vec::new();
        for (k, &i) in os.iter().enumerate() {
            let o = &opening[i];
            if o.curves.is_none() {
                continue;
            }
            // on the shared price grid, so every curve spans the whole chart
            let us = O::order_units(o);
            let ur: Vec<&crate::interpret::Unit> = us.iter().collect();
            let g = crate::interpret::evaluate(&ur, &o.strategy, sp, today, &cur.x, &cur.x);
            data.push(json!({"type": "scatter", "mode": "lines", "name": format!("#{} {} @ {}", i + 1, name(o), px(o.net, o.net_is_estimate)),
                "x": super::jraw(&g.curve_x), "y": super::jraw(&g.curve_expiry), "line": {"color": S[k % 8], "width": 2}}));
        }
        let (all_exp, all_now) = if n > 1 { ("All orders at expiration", "All orders") } else { ("Order at expiration", "Order") };
        if n > 1 {
            data.push(json!({"type": "scatter", "mode": "lines", "name": all_exp, "x": super::jraw(&cur.x), "y": super::jraw(&cur.expiry), "line": {"color": "var:ink", "width": 2, "dash": "dash"}}));
        }
        let mut t_open = Value::Null;
        let mut t_mark = Value::Null;
        let mut t_comb = Value::Null;
        let mut days = Vec::new();
        if !no_market {
            let nm = match (&model, market.is_open) {
                (Some(_), true) => format!("{} now (est.)", all_now),
                (Some(_), false) => format!("{} at next open (est.)", all_now),
                _ => format!("{} today (at IV)", all_now),
            };
            t_open = json!(data.len());
            data.push(json!({"type": "scatter", "mode": "lines", "name": nm, "x": super::jraw(&cur.x), "y": super::jraw(&cur.today), "line": {"color": NEUTRAL, "width": 2, "dash": "dot"}}));
        }
        if let Some(m) = &model {
            let y0 = interp(sp, &cur.x, &cur.today);
            t_mark = json!(data.len());
            data.push(json!({"type": "scatter", "mode": "markers", "name": "Estimated P&L at that price", "x": [jf(sp)], "y": [jr(y0, 2)],
                "marker": {"color": "var:ink", "size": 9, "symbol": "circle-open", "line": {"width": 2}}, "hovertemplate": "est. P&L %{y:$,.2f}<extra></extra>"}));
            // the estimate at each later trading day's close until the first expiration, fading out
            let mp = &m.order;
            let first = mp.legs.iter().map(|l| l[3]).fold(f64::INFINITY, f64::min);
            let mut ds = Vec::new();
            let mut d = util::ny_date(&market.valuation);
            for _ in 0..400 {
                d += chrono::Duration::days(1);
                if !rp::is_trading_day(d) {
                    continue;
                }
                let dt = rp::trading_days(&market.valuation, &util::from_ny(d, 16, 0, 0)) / rp::TRADING_DAYS;
                if dt >= first - 0.5 / rp::TRADING_DAYS {
                    break;
                }
                ds.push((d, dt));
            }
            let step = (ds.len() as f64 / 12.0).ceil().max(1.0) as usize;
            let nd = ds.len();
            let picked: Vec<(NaiveDate, f64)> = ds.into_iter().enumerate().filter(|(k, _)| (nd - 1 - k) % step == 0).map(|x| x.1).collect();
            let np = picked.len();
            for (k, (d, dt)) in picked.into_iter().enumerate() {
                let y: Vec<f64> = cur.x.iter().map(|&x| {
                    let mut v = -mp.cost + mp.shares * x;
                    for l in &mp.legs {
                        v += l[2] * rp::bs(x, l[0], (l[3] - dt).max(0.0), l[4].max(1e-3), if l[1] == 1.0 { 'C' } else { 'P' });
                    }
                    v
                }).collect();
                let fade = 0.75 - 0.55 * k as f64 / (np.max(2) - 1) as f64;
                days.push(json!([data.len(), jr(dt, 8)]));
                data.push(json!({"type": "scatter", "mode": "lines", "name": "Each later trading day's close (est.)", "x": super::jraw(&cur.x), "y": super::jraw(&y),
                    "line": {"color": NEUTRAL, "width": 1.5, "dash": "dot"}, "opacity": jr(fade, 3), "legendgroup": "days", "showlegend": k == 0,
                    "hovertemplate": format!("{} close (est.): %{{y:$,.2f}}<extra></extra>", d.format("%a %m/%d"))}));
            }
        }
        let plus = if n > 1 { "Position + all orders" } else { "Position + order" };
        if let (Some(pos), Some(comb)) = (&cur.position, &cur.combined) {
            data.push(json!({"type": "scatter", "mode": "lines", "name": "Current position at expiration", "x": super::jraw(&cur.x), "y": super::jraw(pos), "line": {"color": "var:muted", "width": 1.5}, "visible": "legendonly", "legendgroup": "pos"}));
            data.push(json!({"type": "scatter", "mode": "lines", "name": format!("{} at expiration", plus), "x": super::jraw(&cur.x), "y": super::jraw(comb), "line": {"color": "var:series-5", "width": 2, "dash": "dash"}, "visible": "legendonly", "legendgroup": "pos"}));
            if let (Some(m), Some(ct)) = (&model, &cur.combined_today) {
                if m.pos.is_some() {
                    t_comb = json!(data.len());
                    data.push(json!({"type": "scatter", "mode": "lines", "name": format!("{} at next open (est.)", plus), "x": super::jraw(&cur.x), "y": super::jraw(ct), "line": {"color": "var:series-5", "width": 1.2, "dash": "dot"}, "visible": "legendonly", "legendgroup": "pos"}));
                }
            }
        }
        // open orders that close part of what you hold on it: the P&L they lock in against the legs' cost
        let mut closers = Vec::new();
        for o in closing.iter().filter(|o| o.underlying == und) {
            let Some(net) = o.net else { continue };
            let mut basis = 0.0;
            let mut ok = true;
            for l in &o.legs {
                match a.open_positions.iter().find(|p| p.symbol == l.symbol && p.qty != 0.0) {
                    Some(p) => basis += p.cost_basis / p.qty * -l.ratio * o.units,
                    None => ok = false,
                }
            }
            if !ok {
                continue;
            }
            let pnl = -net * o.units * o.mult() - basis;
            let price = format!("${:.2} {}", net.abs(), if net < 0.0 { "credit" } else { "debit" });
            closers.push(format!("{} at {} ({} if filled)", o.legs_label(), price, money(pnl, true, 2)));
            data.push(json!({"type": "scatter", "mode": "lines", "name": format!("Closing order ({}) at {}: {} if filled", o.legs_label(), price, money(pnl, true, 2)),
                "x": super::jraw(&cur.x), "y": cur.x.iter().map(|_| jr(pnl, 2)).collect::<Vec<_>>(), "line": {"color": "var:series-6", "width": 2, "dash": "dashdot"},
                "visible": "legendonly", "legendgroup": "close", "hovertemplate": "%{y:$,.2f}"}));
        }
        if !closers.is_empty() {
            head.push_str(&format!("<br>Open closing order{} on your {} position: {}", if closers.len() != 1 { "s" } else { "" }, esc(und), closers.join("; ")));
        }
        let mu = market.underlyings.get(und);
        let spot_lbl = if mu.map(|u| u.stale()).unwrap_or(false) { "latest" } else { "spot" };
        let first_exp = os.iter().filter_map(|&i| opening[i].expiry).min();
        let xt = format!("{} price at expiration{}", und, first_exp.map(|e| format!(" ({})", e.format("%b %d"))).unwrap_or_default());
        let fid = format!("f_ordu_{}", slug(&[und]));
        let shapes = json!([{"type": "line", "x0": sp, "x1": sp, "yref": "paper", "y0": 0, "y1": 1, "line": {"color": "var:muted", "width": 1, "dash": "dot"}},
                            {"type": "line", "xref": "paper", "x0": 0, "x1": 1, "y0": 0, "y1": 0, "line": {"color": "var:axis", "width": 1}}]);
        let fig = self.fig(&fid, data, json!({"shapes": shapes, "hovermode": "x unified", "showlegend": true,
            "legend": {"orientation": "h", "y": -0.22, "yanchor": "top"},
            "xaxis": {"tickprefix": "$", "title": {"text": xt}}, "yaxis": {"tickprefix": "$"},
            "annotations": [{"x": sp, "yref": "paper", "y": 1, "text": format!("{} ${}", spot_lbl, commas(sp, 2)), "showarrow": false, "yanchor": "bottom", "font": {"size": 11}}]}),
            420, "", "", "", false);
        if let (Some(m), false) = (&model, t_open.is_null()) {
            self.rp_views.push(json!({"kind": "order", "fid": fid, "und": und, "x": super::jraw(&cur.x), "order": m.order.to_json(),
                "pos": if t_comb.is_null() { Value::Null } else { m.pos.as_ref().map(|p| p.to_json()).unwrap_or(Value::Null) },
                "net": jf(net_total), "um": Value::Null, "t_open": t_open, "t_mark": t_mark, "t_comb": t_comb,
                "est": format!("est_ou_{}", gi), "rows": [], "days": days}));
        }

        // ---- table: the orders on it
        let mut tb = Tbl::new(&["#", "Strategy", "Legs", "Expires", "Limit", "Mid (quoted)", "Natural", "Max profit", "Max loss", "Profit zone", "Prob. profit"])
            .f("Max profit", super::flim())
            .f("Max loss", super::flim_loss())
            .f("Prob. profit", super::fp(false, 0));
        for &i in os {
            let o = &opening[i];
            let exp = match o.expiry {
                Some(e) => Cell::T(format!("{} · {}d", e.format("%m/%d"), (e - today).num_days()), (e - today).num_days() as f64),
                None => Cell::s("–"),
            };
            tb.push(vec![
                Cell::I(i as i64 + 1),
                strat(o),
                Cell::s(o.legs_label()),
                exp,
                limit_cell(o),
                Cell::s(px(o.mid_now, false)),
                price_cell(o, o.natural),
                Cell::F(o.max_gain),
                Cell::F(o.max_loss),
                super::zone_cell(&o.zones, &o.breakevens),
                Cell::F(o.pop.unwrap_or(f64::NAN)),
            ]);
        }
        let sum_loss: f64 = os.iter().map(|&i| opening[i].max_loss.min(0.0)).sum();
        let summary = if n > 1 {
            format!(
                "<p class=\"sub\">{} orders · sum of each one's own max loss {}{}.</p>",
                n,
                lim(sum_loss),
                if !sum_loss.is_infinite() && (sum_loss - max_loss).abs() > 0.5 { " (each order's worst price differs, so together they can lose less than this; but if only some fill, this is what you could be left exposed to)" } else { "" }
            )
        } else {
            String::new()
        };
        format!(
            "<figure class=\"card wide\"><h3>{}: {} open order{}</h3><p class=\"sub\">{}</p>{}{}{}<p class=\"note\">P&amp;L at your limit prices, fees excluded, as if every order here filled now. Expiration curves value every leg at intrinsic (later-dated legs of calendars/diagonals are approximated). The dotted curves are the estimated value at {} and at each later trading day's close, from the re-pricing inputs. Click “Current position”, “{}” or a closing order in the legend to add them.</p></figure>",
            super::ticker(und),
            n,
            if n != 1 { "s" } else { "" },
            head,
            summary,
            table(&tb, &format!("t_ordu_{}", gi), &[]),
            fig,
            w,
            plus
        )
    }

    /// Per-underlying re-pricing inputs. Rows for the same underlying stay in sync across tabs.
    pub fn rp_card(&mut self, unds: &[String], how: &str) -> String {
        let Some(market) = self.market().cloned() else { return String::new() };
        let mut unds: Vec<&String> = unds.iter().collect();
        unds.sort_by(|x, y| {
            let k = |u: &String| market.underlyings.get(u).map(|m| -m.mv().abs()).unwrap_or(0.0);
            k(x).partial_cmp(&k(y)).unwrap_or(std::cmp::Ordering::Equal).then(x.cmp(y))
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
            "<figure class=\"card wide\"><h3>Re-pricing: underlying moves since the option quotes</h3><p class=\"sub\">{} Rows with a move of {} or more are highlighted. {}</p><div class=\"tablewrap\"><table class=\"rp-table\"><thead><tr>{}</tr></thead><tbody>{}</tbody></table></div><p class=\"note\">How the estimate works: each leg's implied vol is backed out of its own quoted mid at the price the quotes reflect (one-sided or very wide quotes fall back to Alpaca's IV), then the leg is re-priced with Black-Scholes at the new price and the time left at {}, counted in trading days (weekends and market holidays don't decay). Each strike keeps its own IV (sticky strike) unless you change it. Single after-hours prints can be far from where the stock opens: check the size and time. European pricing, r = 4%, no dividends.</p></figure>",
            status,
            pyfmt_pct(rp::STALE_MOVE, 0, false),
            how,
            heads,
            rows.concat(),
            w
        )
    }

    pub fn positions(&mut self) {
        let a = self.a;
        let op = &a.open_positions;
        if op.is_empty() {
            return;
        }
        let mut parts = Vec::new();
        let mut p: Vec<_> = op.iter().filter(|x| !x.unrealized_pl.is_nan()).collect();
        p.sort_by(|x, y| x.unrealized_pl.partial_cmp(&y.unrealized_pl).unwrap());
        let data = vec![json!({"type": "bar", "orientation": "h", "y": p.iter().map(|x| leg(&x.symbol)).collect::<Vec<_>>(),
            "x": jvec(&p.iter().map(|x| x.unrealized_pl).collect::<Vec<_>>(), 2),
            "marker": {"color": p.iter().map(|x| pn(x.unrealized_pl)).collect::<Vec<_>>()}, "showlegend": false,
            "customdata": p.iter().map(|x| json!([jr(x.market_value, 4), jr(if x.unrealized_pct.is_nan() { 0.0 } else { x.unrealized_pct }, 4)])).collect::<Vec<_>>(),
            "hovertemplate": "%{y}<br>%{x:$,.2f} (%{customdata[1]:+.1%})<br>value %{customdata[0]:$,.2f}<extra></extra>"})];
        let sub = format!(
            "Total {} on cost basis {}; cost basis is fee-inclusive.",
            money(p.iter().map(|x| x.unrealized_pl).sum(), true, 2),
            money(p.iter().map(|x| x.cost_basis).sum(), false, 2)
        );
        parts.push(self.fig("f_unreal", data, json!({"xaxis": {"tickprefix": "$"}, "margin": {"l": 150}}), (22 * p.len() as i64 + 60).max(300), "", "Unrealized P&L by position", &sub, false));
        let mut stocks: Vec<_> = op.iter().filter(|x| !x.is_option && !x.market_value.is_nan()).collect();
        stocks.sort_by(|x, y| y.market_value.partial_cmp(&x.market_value).unwrap());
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
        let cols = ["Symbol", "Qty", "Avg cost (eff.)", "Broker avg", "Price", "Value", "Cost basis", "Unrealized", "%"];
        let mk = || {
            Tbl::new(&cols)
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
        let row = |x: &crate::analysis::OpenPos| {
            vec![
                Cell::s(short(&x.symbol)),
                Cell::F(x.qty),
                Cell::F(x.avg_price),
                Cell::F(x.broker_avg_price),
                Cell::F(x.price),
                Cell::F(x.market_value),
                Cell::F(x.cost_basis),
                position_close_cell(x, &orders),
                Cell::F(x.unrealized_pct),
            ]
        };
        let mut st = mk();
        for x in op.iter().filter(|x| !x.is_option) {
            st.push(row(x));
        }
        if !st.rows.is_empty() {
            parts.push(format!(
                "<figure class=\"card wide\"><h3>Open stock positions</h3><p class=\"sub\">Avg cost = fee-inclusive cost basis ÷ quantity from the ledger; “Broker avg” is Alpaca’s figure for comparison. Click Unrealized to close a position at a chosen profit.</p>{}</figure>",
                table(&st, "t_pos", &["Unrealized", "%"])
            ));
        }
        // options: one collapsible group per underlying, its total first
        let mut by: std::collections::BTreeMap<&str, Vec<&crate::analysis::OpenPos>> = std::collections::BTreeMap::new();
        for x in op.iter().filter(|x| x.is_option) {
            by.entry(x.underlying.as_str()).or_default().push(x);
        }
        if !by.is_empty() {
            let mut ot = mk();
            for (und, xs) in &by {
                let val: f64 = xs.iter().map(|x| x.market_value).sum();
                let cost: f64 = xs.iter().map(|x| x.cost_basis).sum();
                let upl: f64 = xs.iter().map(|x| x.unrealized_pl).sum();
                let n: f64 = xs.iter().map(|x| x.qty.abs()).sum();
                // the whole underlying's options: close them all at a chosen profit
                let legs: Vec<(String, f64)> = xs.iter().filter(|x| x.qty.fract() == 0.0).map(|x| (x.symbol.clone(), x.qty)).collect();
                let tot_upl = if legs.len() == xs.len() && !upl.is_nan() && legs.len() <= 4 {
                    let (id, refs, _) = super::options::closer(&legs, cost, val, &orders, "1");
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
                        Cell::F(if cost != 0.0 { upl / cost.abs() } else { f64::NAN }),
                    ],
                    und,
                    true,
                );
                for x in xs {
                    ot.push_grouped(row(x), und, false);
                }
            }
            parts.push(format!(
                "<figure class=\"card wide\"><h3>Open option positions</h3><p class=\"sub\">One row per underlying: ▸ shows its contracts. Prices are per share (× 100 per contract), at the quote mid: Alpaca’s own marks can sit at the closing side of wide quotes. Click Unrealized to close a contract, or a whole underlying (up to 4 legs), at a chosen profit.</p>{}</figure>",
                table(&ot, "t_pos_opt", &["Unrealized", "%"])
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
            let mut nt = mk();
            let n_pos: usize = un.values().map(|v| v.len()).sum();
            for (und, xs) in &un {
                let val: f64 = xs.iter().map(|x| x.market_value).sum();
                let cost: f64 = xs.iter().map(|x| x.cost_basis).sum();
                let upl: f64 = xs.iter().map(|x| x.unrealized_pl).sum();
                if xs.len() == 1 {
                    // a single position: no group, just its row (named with the underlying)
                    let mut r = row(xs[0]);
                    if xs[0].is_option {
                        r[0] = Cell::s(format!("{} {}", und, short(&xs[0].symbol)));
                    }
                    nt.push(r);
                    continue;
                }
                let opts: Vec<(String, f64)> = xs.iter().filter(|x| x.is_option && x.qty.fract() == 0.0).map(|x| (x.symbol.clone(), x.qty)).collect();
                let tot_upl = if opts.len() == xs.len() && opts.len() <= 4 && !upl.is_nan() {
                    let (id, refs, _) = super::options::closer(&opts, cost, val, &orders, "2");
                    Cell::OrderF(upl, id, refs)
                } else {
                    Cell::F(upl)
                };
                nt.push_grouped(
                    vec![Cell::s(*und), Cell::s(format!("{} positions", xs.len())), Cell::s(""), Cell::s(""), Cell::s(""), Cell::F(val), Cell::F(cost), tot_upl,
                         Cell::F(if cost != 0.0 { upl / cost.abs() } else { f64::NAN })],
                    und,
                    true,
                );
                for x in xs {
                    nt.push_grouped(row(x), und, false);
                }
            }
            parts.push(format!(
                "<figure class=\"card wide\"><h3>Open positions with no closing order</h3><p class=\"sub\">{} position{} no open order would close{}. Click Unrealized to place a closing order at a chosen profit (for a whole underlying when it is all options, up to 4 legs).</p>{}</figure>",
                n_pos,
                if n_pos == 1 { "" } else { "s" },
                if n_secured > 0.0 { format!("; {} share{} securing short calls (100 per contract, held or in open orders) are left out", util::g(n_secured), if n_secured == 1.0 { "" } else { "s" }) } else { String::new() },
                table(&nt, "t_pos_open", &["Unrealized", "%"])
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
        let today = self.today();
        let market = self.market().cloned();
        O::evaluate(&mut allo, &a.ledger, &a.open_positions, &a.bundle.option_snapshots, &|u| spot_from(a, u), today, market.as_ref());
        let pos_of = |sym: &str| a.open_positions.iter().find(|p| p.symbol == sym && p.qty != 0.0);
        let mut tb = Tbl::new(&["#", "Underlying", "Legs", "Order", "Limit", "Mid (quoted)", "Natural", "Cost basis", "Unrealized", "P&L if filled"])
            .f("Cost basis", super::fm(false, 2))
            .f("Unrealized", super::fm(true, 2))
            .f("P&L if filled", super::fm(true, 2));
        let mut k = 0;
        for o in &allo {
            let units = o.units;
            let mut closes = Vec::new();
            let mut basis = 0.0;
            let mut value = 0.0;          // market value of what it closes (NaN if any is unknown)
            let mut all_close = true;
            for l in &o.legs {
                let q = l.ratio * units;                      // signed: + buy, − sell
                match pos_of(&l.symbol).filter(|p| (p.qty > 0.0) != (q > 0.0)) {
                    Some(p) => {
                        let closed = q.abs().min(p.qty.abs()) * p.qty.signum();
                        basis += p.cost_basis / p.qty * closed;
                        value += p.market_value / p.qty * closed;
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
            let wb = |c: Cell, profit: bool| if pnl.is_nan() { c } else { with_basis(c, basis, units * o.mult(), profit) };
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
                match wb(limit_cell(o), true) {
                    Cell::Order(_, id, refs) if !pnl.is_nan() => Cell::OrderF(pnl, id, refs),
                    _ => Cell::F(pnl),
                },
            ]);
        }
        if tb.rows.is_empty() {
            return None;
        }
        Some(format!(
            "<figure class=\"card wide\"><h3>Open orders that close positions</h3><p class=\"sub\">Every open order with a leg that closes (part of) a position above; hover the legs for what it closes. <b>Cost basis</b> is the fee-inclusive basis of what it closes; <b>Unrealized</b> is what that part is up or down now (market value − cost basis); <b>P&amp;L if filled</b> = cash at your limit − that basis, before closing fees (– for stop/market orders, or when a leg also opens a new position). Click a limit or natural price to change the order, a P&amp;L to set the limit from a profit, or Unrealized to close at today\u{2019}s profit.</p>{}</figure>",
            table(&tb, "t_closing", &["Unrealized", "P&L if filled"])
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
