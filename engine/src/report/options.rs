//! Options tab: strategy statistics, reinvest card, open positions read every way.

use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDate;
use indexmap::IndexMap;
use serde_json::{json, Value};

use super::trades::Group;
use super::{dur, iso, jf, jr, jraw, jvec, lim, pn, slug, spot_from, table, when, Cell, Report, Tbl, S};
use crate::analysis::{ComboRow, OpenPos};
use crate::interpret::{build_units, readings, OptRow};
use crate::orders as O;
use crate::reinvest::{dividend_table, reinvest_table};
use crate::reprice as rp;
use crate::util::{self, esc, interp, money, num, pct};

impl<'a> Report<'a> {
    pub fn options(&mut self) {
        let a = self.a;
        let c = &a.combos;
        if c.is_empty() {
            return;
        }
        let mut parts = Vec::new();
        let done: Vec<&ComboRow> = c.iter().filter(|r| !r.is_open).collect();
        let wins: Vec<f64> = done.iter().filter(|r| r.pnl > 0.0).map(|r| r.pnl).collect();
        let losses: Vec<f64> = done.iter().filter(|r| r.pnl <= 0.0).map(|r| r.pnl).collect();
        let sum = |f: &dyn Fn(&ComboRow) -> f64| c.iter().map(f).sum::<f64>();
        let rors: Vec<f64> = done.iter().map(|r| r.ror).collect();
        parts.push(Self::tiles(&[
            ("Options P&L".into(), money(sum(&|r| r.pnl), true, 0),
                format!("realized {} · open {}", money(sum(&|r| r.realized_pnl), true, 0), money(sum(&|r| r.unrealized_pnl), true, 0))),
            ("Strategies".into(), c.len().to_string(), format!("{} closed · {} open · {} rolls", done.len(), c.iter().filter(|r| r.is_open).count(), c.iter().filter(|r| r.rolled_from.is_some()).count())),
            ("Win rate".into(), pct(if done.is_empty() { f64::NAN } else { wins.len() as f64 / done.len() as f64 }, false, 0),
                format!("avg win {} · avg loss {}", money(util::mean(&wins), false, 0), money(util::mean(&losses), false, 0))),
            ("Median return on risk".into(), pct(util::median(&rors), true, 0), "defined-risk positions only".into()),
            ("Premium".into(), format!("{} paid", money(-c.iter().filter(|r| r.net_premium < 0.0).map(|r| r.net_premium).sum::<f64>(), false, 0)),
                format!("{} collected", money(c.iter().filter(|r| r.net_premium > 0.0).map(|r| r.net_premium).sum::<f64>(), false, 0))),
            ("Median DTE at entry".into(), format!("{:.0} d", util::median(&c.iter().map(|r| r.dte as f64).collect::<Vec<_>>())),
                format!("median hold {}", dur(util::median(&done.iter().map(|r| r.hold_days).collect::<Vec<_>>())))),
        ]));

        let open_note = "Open strategies count with their unrealized P&L.";
        let by_key = |key: &dyn Fn(&ComboRow) -> String| -> Vec<(String, f64)> {
            let mut m: BTreeMap<String, f64> = BTreeMap::new();
            for r in c {
                *m.entry(key(r)).or_insert(0.0) += r.pnl;
            }
            let mut v: Vec<(String, f64)> = m.into_iter().collect();
            crate::util::sort_by(&mut v, |x, y| util::fcmp(x.1, y.1));
            v
        };
        let grp = |key: &dyn Fn(&ComboRow) -> bool, lab: &str| Group { lab: lab.into(), tk: lab.into(), pnl: c.iter().filter(|r| key(r)).map(|r| r.pnl).collect() };
        let groups: Vec<Group> = by_key(&|r| r.strategy.clone()).into_iter().map(|(k, _)| grp(&|r| r.strategy == k, &k)).collect();
        parts.push(self.dist_fig("f_strat", groups, "P&L by strategy",
            &format!("Legs opened by one order form a strategy; covered calls are detected from shares held at entry. {}", open_note),
            true, "trades", "", "", None));

        // cumulative by strategy (top 5 + other)
        let mut absum: BTreeMap<String, f64> = BTreeMap::new();
        for r in c {
            *absum.entry(r.strategy.clone()).or_insert(0.0) += r.pnl.abs();
        }
        let mut top: Vec<(String, f64)> = absum.into_iter().collect();
        crate::util::sort_by(&mut top, |x, y| util::fcmp_desc(x.1, y.1));
        let top: Vec<String> = top.into_iter().take(5).map(|x| x.0).collect();
        let now = self.now;
        let mut cc: Vec<(&ComboRow, String, util::Ts)> = c
            .iter()
            .map(|r| (r, if top.contains(&r.strategy) { r.strategy.clone() } else { "Other".to_string() }, r.close_time.unwrap_or(now)))
            .collect();
        crate::util::sort_by(&mut cc, |x, y| x.2.cmp(&y.2));
        let mut names = top.clone();
        if cc.iter().any(|x| x.1 == "Other") {
            names.push("Other".into());
        }
        let mut data = Vec::new();
        for (i, g) in names.iter().enumerate() {
            let rows: Vec<&(&ComboRow, String, util::Ts)> = cc.iter().filter(|x| &x.1 == g).collect();
            data.push(json!({"type": "scatter", "mode": "lines", "name": g, "x": rows.iter().map(|x| iso(&x.2)).collect::<Vec<_>>(),
                "y": jvec(&util::cumsum(&rows.iter().map(|x| x.0.pnl).collect::<Vec<_>>()), 2), "line": {"color": S[i], "width": 2, "shape": "hv"}}));
        }
        parts.push(self.fig("f_stratcum", data, json!({"yaxis": {"tickprefix": "$"}}), 320, "", "Cumulative P&L by strategy", "", true));

        let bucket = |vals: Vec<f64>, edges: &[f64], labels: &[&str]| -> Vec<Group> {
            labels
                .iter()
                .enumerate()
                .map(|(i, lab)| {
                    let (lo, hi) = (edges[i], edges[i + 1]);
                    let pnl = c
                        .iter()
                        .zip(&vals)
                        .filter(|(_, v)| !v.is_nan() && ((*v > &lo && *v <= &hi) || (i == 0 && **v == lo)))
                        .map(|(r, _)| r.pnl)
                        .collect();
                    Group { lab: lab.to_string(), tk: lab.to_string(), pnl }
                })
                .collect()
        };
        let g = bucket(c.iter().map(|r| r.dte as f64).collect(), &[-1.0, 0.0, 2.0, 7.0, 14.0, 30.0, 60.0, 10_000.0], &["0DTE", "1–2", "3–7", "8–14", "15–30", "31–60", "60+"]);
        parts.push(self.dist_fig("f_dte", g, "P&L by days-to-expiration at entry", open_note, false, "trades", "", "", Some(340)));
        let g = bucket(c.iter().map(|r| r.hold_days).collect(), &[-1.0, 1.0 / 24.0, 1.0, 3.0, 7.0, 21.0, 10_000.0], &["<1h", "1h–1d", "1–3d", "3–7d", "1–3w", "3w+"]);
        parts.push(self.dist_fig("f_holdopt", g, "P&L by time in trade", "Open strategies count the time held so far.", false, "trades", "", "", Some(340)));

        let kind = |r: &ComboRow| -> &'static str {
            match r.rights.as_str() {
                "C" => "Calls",
                "P" => "Puts",
                _ => "Calls + puts",
            }
        };
        let mut cp = Vec::new();
        for k in ["Calls", "Puts", "Calls + puts"] {
            if c.iter().any(|r| kind(r) == k) {
                cp.push(grp(&|r| kind(r) == k, k));
            }
        }
        for k in ["Debit", "Credit"] {
            if c.iter().any(|r| r.premium_side == k) {
                cp.push(grp(&|r| r.premium_side == k, &format!("{} trades", k)));
            }
        }
        parts.push(self.dist_fig("f_cp", cp, "Calls vs. puts · debit vs. credit", open_note, false, "trades", "", "", Some(340)));

        let mut oc: IndexMap<&str, usize> = IndexMap::new();
        for r in c {
            *oc.entry(r.outcome).or_insert(0) += 1;
        }
        let mut oc: Vec<(&str, usize)> = oc.into_iter().collect();
        crate::util::sort_by(&mut oc, |x, y| y.1.cmp(&x.1));
        let g: Vec<Group> = oc.iter().map(|(k, _)| grp(&|r| r.outcome == *k, k)).collect();
        parts.push(self.dist_fig("f_outcome", g, "How positions ended", "", false, "trades", "", "", Some(340)));

        let g: Vec<Group> = by_key(&|r| r.underlying.clone()).into_iter().map(|(k, _)| grp(&|r| r.underlying == k, &k)).collect();
        parts.push(self.dist_fig("f_optund", g, "Options P&L by underlying", open_note, true, "trades", "", "", None));
        if !self.share {
            parts.push(self.reinvest_card());
        }

        let rr: Vec<f64> = done.iter().map(|r| r.ror).filter(|v| !v.is_nan()).collect();
        if rr.len() > 2 {
            let data = vec![json!({"type": "histogram", "x": jvec(&rr.iter().map(|v| v.clamp(-1.0, 3.0)).collect::<Vec<_>>(), 4), "xbins": {"size": 0.25},
                "marker": {"color": S[0], "line": {"color": "var:surface", "width": 2}}, "showlegend": false, "hovertemplate": "%{x}: %{y} trades<extra></extra>"})];
            parts.push(self.fig("f_ror", data, json!({"xaxis": {"tickformat": "+.0%", "title": {"text": "P&L ÷ max risk"}}, "yaxis": {"title": {"text": "Trades"}}}), 280, "",
                "Return on risk distribution", "−100% = full loss of the premium or spread width at risk.", false));
        }

        let mrows: Vec<&ComboRow> = c.iter().filter(|r| !r.moneyness.is_nan()).collect();
        if mrows.len() > 3 {
            let (myf, mh) = if self.share { (json!({"tickformat": "+.0%"}), "%{y:+.0%}") } else { (json!({"tickprefix": "$"}), "%{y:$,.2f}") };
            let ys: Vec<f64> = mrows.iter().map(|r| if self.share { r.ror } else { r.pnl }).collect();
            let data = vec![json!({"type": "scatter", "mode": "markers", "x": jvec(&mrows.iter().map(|r| r.moneyness).collect::<Vec<_>>(), 4), "y": jvec(&ys, 4),
                "text": mrows.iter().map(|r| r.legs.clone()).collect::<Vec<_>>(), "marker": {"color": mrows.iter().map(|r| pn(r.pnl)).collect::<Vec<_>>(), "size": 9},
                "showlegend": false, "hovertemplate": format!("%{{text}}<br>moneyness %{{x:+.1%}}<br>{}<extra></extra>", mh)})];
            parts.push(self.fig("f_money", data, json!({"xaxis": {"tickformat": "+.0%", "title": {"text": "Moneyness at entry (+ = ITM)"}}, "yaxis": myf}), 300, "",
                "Single-leg P&L vs. moneyness at entry", "", false));
        }

        // rolls
        let rolled: Vec<usize> = c.iter().filter(|r| r.rolled_from.is_some()).map(|r| r.campaign).collect();
        let camp: Vec<&ComboRow> = c.iter().filter(|r| rolled.contains(&r.campaign)).collect();
        if !camp.is_empty() {
            let mut by: BTreeMap<usize, Vec<&ComboRow>> = BTreeMap::new();
            for r in &camp {
                by.entry(r.campaign).or_default().push(r);
            }
            let mut tb = Tbl::new(&["Underlying", "Positions", "Start", "Total P&L", "Path"]);
            if !self.share {
                tb.cols.insert(4, "Unrealized".to_string());
                tb = tb.f("Total P&L", super::fm(true, 2)).f("Unrealized", super::fm(true, 2)).priced(self.priced_cols(&["Total P&L", "Unrealized"]));
            }
            for rows in by.values() {
                let p: f64 = rows.iter().map(|r| r.pnl).sum();
                let start = rows.iter().map(|r| r.open_time).min().unwrap();
                let mut row = vec![
                    Cell::s(&rows[0].underlying),
                    Cell::I(rows.len() as i64),
                    Cell::s(iso(&start)),
                    if self.share { Cell::s(if p > 0.0 { "gain" } else if p < 0.0 { "loss" } else { "flat" }) } else { Cell::F(p) },
                    Cell::s(rows.iter().map(|r| r.legs.as_str()).collect::<Vec<_>>().join("  →  ")),
                ];
                if !self.share {
                    // what the chain's still-open positions are up or down now; – once the whole chain is closed
                    let open: Vec<&&ComboRow> = rows.iter().filter(|r| r.is_open).collect();
                    row.insert(4, Cell::F(if open.is_empty() { f64::NAN } else { open.iter().map(|r| r.unrealized_pnl).sum() }));
                }
                tb.push(row);
            }
            parts.push(format!(
                "<figure class=\"card wide\"><h3>Roll chains</h3><p class=\"sub\">A position opened within the window of closing another on the same underlying is treated as a roll.</p>{}</figure>",
                table(&tb, "t_rolls", &["Total P&L", "Unrealized"])
            ));
        }

        let (reprice_card, underlying_cards) = self.open_options();
        parts.push(reprice_card);

        let mut tb = Tbl::new(&["Opened", "Underlying", "Strategy", "Legs", "Price now", "DTE (open)", "Net premium", "Max risk", "Outcome", "Days", "P&L", "P&L at natural", "P&L at model", "P&L if filled", "Return on risk"])
            .f("Price now", super::fm(false, 2))
            .f("Net premium", super::fm(true, 2))
            .f("Max risk", super::fm(false, 2))
            .f("Days", super::fnum(1))
            .f("P&L", super::fm(true, 2))
            .f("P&L at natural", super::fm(true, 2))
            .f("P&L at model", super::fm(true, 2))
            .tip("Days", "Calendar days held: from opening to closing, or to now while still open.")
            // a roll order's cell is its text ("roll at" its limit), not a number
            .f("P&L if filled", { let m = super::fm(true, 2); move |c: &Cell| match c { Cell::Order(t, _, _) => t.clone(), _ => m(c) } })
            .f("Return on risk", super::fp(true, 0))
            .priced(self.priced_cols(&["P&L", "Return on risk"]));
        let mut rows: Vec<&ComboRow> = c.iter().collect();
        crate::util::sort_by(&mut rows, |x, y| y.open_time.cmp(&x.open_time));
        // each underlying's current price, as its card below shows it
        let mut spots: HashMap<&str, f64> = HashMap::new();
        for r in &rows {
            spots.entry(r.underlying.as_str()).or_insert_with(|| {
                let live = self.market().and_then(|m| m.underlyings.get(&r.underlying)).and_then(|u| u.spot).filter(|s| *s != 0.0);
                live.or_else(|| spot_from(self.a, &r.underlying)).unwrap_or(f64::NAN)
            });
        }
        let closers = if self.share { HashMap::new() } else { self.close_targets() };
        // open strategies: the P&L with what they still hold closed at the natural instead of the mid
        let mark: HashMap<&str, f64> = self.a.open_positions.iter().map(|p| (p.symbol.as_str(), p.price)).collect();
        // and at their model values (the header's Model, whatever the Pricing setting)
        let models = if self.share { HashMap::new() } else { self.model_prices() };
        let mut held_by: HashMap<usize, BTreeMap<String, f64>> = HashMap::new();
        for (sym, lots) in &self.a.ledger.open_lots {
            if crate::occ::parse_occ(sym).is_none() {
                continue;
            }
            for l in lots {
                if let Some(cid) = l.combo_id {
                    *held_by.entry(cid).or_default().entry(sym.clone()).or_insert(0.0) += l.qty;
                }
            }
        }
        let splits = self.closer_splits();
        let bands = if self.share { HashMap::new() } else { self.position_bands() };
        let pending = if self.share { vec![] } else { O::parse_orders(&self.a.bundle.orders) };
        for r in rows {
            if let Some(parts) = splits.get(&r.combo_id).filter(|_| r.is_open) {
                self.push_split_rows(&mut tb, r, parts, spots[r.underlying.as_str()], &mark, &models, &bands);
                continue;
            }
            let natural = match held_by.get(&r.combo_id).filter(|_| r.is_open) {
                Some(h) => r.pnl + h.iter().filter(|(_, q)| q.abs() > 1e-9).map(|(s, q)| q * (natural_px(self.a, s, *q) - mark.get(s.as_str()).copied().unwrap_or(f64::NAN)) * 100.0).sum::<f64>(),
                None => f64::NAN,
            };
            let model = match held_by.get(&r.combo_id).filter(|_| r.is_open) {
                Some(h) => r.pnl + h.iter().filter(|(_, q)| q.abs() > 1e-9).map(|(s, q)| q * (models.get(s).copied().unwrap_or(f64::NAN) - mark.get(s.as_str()).copied().unwrap_or(f64::NAN)) * 100.0).sum::<f64>(),
                None => f64::NAN,
            };
            tb.push(vec![
                Cell::s(iso(&r.open_time)),
                Cell::s(&r.underlying),
                Cell::s(&r.strategy),
                Cell::s(&r.legs),
                Cell::F(spots[r.underlying.as_str()]),
                Cell::I(r.dte),
                Cell::F(r.net_premium),
                Cell::F(r.max_risk),
                Cell::s(r.outcome),
                Cell::F(if r.is_open { util::secs(&r.open_time, &self.now) / 86400.0 } else { r.hold_days }),
                match closers.get(&r.combo_id) {
                    Some((id, refs, _)) => Cell::OrderF(r.pnl, id.clone(), refs.clone()),
                    None => Cell::F(r.pnl),
                },
                {
                    let legs: Vec<(String, f64)> = held_by.get(&r.combo_id).map(|h| h.iter().map(|(s, q)| (s.clone(), *q)).collect()).unwrap_or_default();
                    natural_cell(self.a, &r.underlying, &legs, natural, &self.now)
                },
                if model.is_nan() { Cell::N } else { Cell::F(model) },
                // realized so far + closing the rest at the open closing order's limit
                match closers.get(&r.combo_id) {
                    Some((id, refs, Some(f))) => {
                        let mut v: Value = serde_json::from_str(refs).unwrap_or(json!({}));
                        v["target"] = Value::Null;
                        v["profit"] = json!(true);
                        Cell::OrderF(*f, id.clone(), v.to_string())
                    }
                    // no order closes just these legs, but a roll does: its limit, opening the order popup to change it
                    _ => match held_by.get(&r.combo_id).filter(|_| r.is_open).and_then(|h| roll_order_of(h, &pending)) {
                        Some(o) => super::orders::order_cell(o, format!("roll at {}", super::orders::px(o.net, o.net_is_estimate)), None),
                        None => Cell::N,
                    },
                },
                Cell::F(r.ror),
            ]);
            if let Some(h) = held_by.get(&r.combo_id).filter(|_| r.is_open) {
                strat_pm(&mut tb, &bands, h.iter().map(|(s, q)| (s.as_str(), *q)), r.max_risk);
            }
            if r.is_open {
                let held: Vec<&str> = a_ledger_syms(self.a, r.combo_id);
                tb.badge("Legs", self.exp_badge(&held));
            }
            // Legs sorts by DTE from now, counted like the badge: an open strategy's soonest-expiring held leg
            // (closed ones: their soonest leg, negative once past); ties keep the table's order
            let held: std::collections::HashSet<&str> = self.a.open_positions.iter().filter(|p| p.qty != 0.0).map(|p| p.symbol.as_str()).collect();
            let legs: Vec<&str> = self.a.ledger.combos.get(r.combo_id.wrapping_sub(1)).map(|c| c.legs.keys().map(|s| s.as_str()).collect()).unwrap_or_default();
            let soonest = |syms: &[&str]| syms.iter().filter_map(|s| crate::occ::parse_occ(s).map(|c| c.expiry)).min();
            let still: Vec<&str> = if r.is_open { a_ledger_syms(self.a, r.combo_id).into_iter().filter(|s| held.contains(*s)).collect() } else { vec![] };
            if let Some(e) = soonest(&still).or_else(|| soonest(&legs)) {
                tb.sort_key("Legs", self.dte_signed(e) as f64);
            }
        }
        let mut sub = "Net premium: blue = credit received, red = debit paid, fees included. Open positions include unrealized P&L; click an open position's row to see it in its underlying's card below, or its P&L to close it (or change its closing order) at a chosen profit. P&L if filled: realized so far + closing the rest at the open closing order's limit. An open strategy whose legs are closed by separate open closing orders shows one row per closing order (and one for any legs none of them closes).";
        if self.share {
            tb.drop_cols(&["Net premium", "Max risk", "P&L", "P&L at natural", "P&L at model", "P&L if filled"]);
            sub = "Return on risk = P&L ÷ max risk at entry. Per-position dollar amounts are omitted in the shared view.";
        }
        parts.push(format!("<figure class=\"card wide\"><h3>All option strategies</h3><p class=\"sub\">{}</p>{}</figure>", sub, table(&tb, "t_strats", &["P&L", "P&L at natural", "P&L at model", "P&L if filled", "Return on risk"])));
        // the underlying cards below the table
        parts.push(underlying_cards);
        self.section("options", "Options", parts.concat());
    }

    fn reinvest_card(&mut self) -> String {
        let a = self.a;
        let mut held: IndexMap<String, f64> = IndexMap::new();
        for p in a.open_positions.iter().filter(|p| !p.is_option) {
            *held.entry(p.symbol.clone()).or_insert(0.0) += p.qty;
        }
        let df = reinvest_table(&a.combos, &a.bundle.bars, &|u| spot_from(a, u), &held);
        let df: Vec<_> = df.into_iter().filter(|r| r.profits > 0.0 || r.held != 0.0).collect();
        if df.is_empty() {
            return String::new();
        }
        let diff = |c: &Cell| {
            let v = c.f();
            let base = if v.is_nan() || v.abs() < 1e-9 {
                "on plan".to_string()
            } else if v > 0.0 {
                format!("buy {}", util::g(v))
            } else {
                format!("{} extra", util::g(-v))
            };
            // an open limit buy for the stock already: say so right in the cell
            match c {
                Cell::OrderF(_, _, refs) => match serde_json::from_str::<Value>(refs).ok().and_then(|r| r.get("open").and_then(|x| x.as_f64())) {
                    Some(q) => format!("{} · {} on order", base, util::g(q)),
                    None => base,
                },
                _ => base,
            }
        };
        let mut tb = Tbl::new(&["Underlying", "Closed (W/L)", "Profits from wins", "Shares", "Shares (L)", "Avg cost", "Cash left", "Cash left (L)", "Price now", "Value now", "Gain on shares", "You hold", "Vs. plan"])
            .f("Profits from wins", super::fm(false, 2))
            .f("Shares", super::fg())
            .f("Avg cost", super::fm(false, 2))
            .f("Cash left", super::fm(false, 2))
            .f("Price now", super::fm(false, 2))
            .f("Value now", super::fm(false, 2))
            .f("Gain on shares", super::fm(true, 2))
            .f("You hold", super::fg())
            .f("Vs. plan", diff)
            .f("Shares (L)", super::fg())
            .f("Cash left (L)", super::fm(true, 2));
        // a limit buy of the stock at today's price: N shares from "Vs. plan". When a limit buy for it is already
        // open, "Vs. plan" changes that order instead, starting from its own quantity and limit. "Price now" always places a new one, so orders
        // of other sizes at other limits can sit next to it: N minus the shares still to fill on its open limit
        // buys, or 1 share when that leaves none.
        let orders = if self.share { Vec::new() } else { O::parse_orders(&a.bundle.orders) };
        let open_buy = |und: &str| {
            orders.iter().find(|o| !o.is_option && o.order_type == "limit" && o.legs.len() == 1 && o.legs[0].symbol == und && o.legs[0].ratio > 0.0)
        };
        let on_order = |und: &str| -> f64 {
            orders.iter().filter(|o| !o.is_option && o.order_type == "limit" && o.legs.len() == 1 && o.legs[0].symbol == und && o.legs[0].ratio > 0.0).map(|o| o.units).sum()
        };
        let buy = |r: &crate::reinvest::Row, v: f64, n: f64, from_plan: bool| -> Cell {
            if self.share || !r.price_now.is_finite() || r.price_now <= 0.0 || !super::is_ticker(&r.underlying) {
                return Cell::F(v);
            }
            if let Some(o) = open_buy(&r.underlying).filter(|_| from_plan) {
                // the popup starts from the order's own quantity and limit
                let mut refs = json!({"label": format!("{} limit buy", r.underlying), "open": on_order(&r.underlying)});
                // several open buys: the popup lets you pick which one to change (newest first)
                let ids: Vec<&String> = orders.iter().filter(|x| !x.is_option && x.order_type == "limit" && x.legs.len() == 1 && x.legs[0].symbol == r.underlying && x.legs[0].ratio > 0.0).map(|x| &x.id).collect();
                if ids.len() > 1 {
                    refs["pick"] = json!(ids);
                }
                return Cell::OrderF(v, o.id.clone(), refs.to_string());
            }
            if n < 1.0 {
                return Cell::F(v);
            }
            let refs = json!({"label": format!("{} shares", r.underlying), "prefill": jr(r.price_now, 4),
                "buy": {"symbol": r.underlying, "qty": n}});
            Cell::OrderF(v, format!("buy:{}", r.underlying), refs.to_string())
        };
        for r in &df {
            tb.push(vec![
                Cell::s(&r.underlying),
                Cell::s(format!("{} / {}", r.wins, r.losses)),
                Cell::F(r.profits),
                Cell::I(r.shares),
                Cell::I(r.net_shares),
                Cell::F(r.avg_cost),
                Cell::F(r.cash),
                Cell::F(r.net_cash),
                buy(r, r.price_now, (r.short_by.ceil() - on_order(&r.underlying)).ceil().max(1.0), false),
                Cell::F(if r.shares > 0 { r.value } else { f64::NAN }),
                Cell::F(r.gain),
                Cell::F(r.held),
                buy(r, r.short_by, if r.short_by > 0.0 { r.short_by.ceil() } else { 0.0 }, true),
            ]);
        }
        let to_buy: Vec<_> = df.iter().filter(|r| r.short_by > 0.0).collect();
        let buy_cost: f64 = to_buy.iter().map(|r| r.short_by * r.price_now).filter(|v| !v.is_nan()).sum();
        let tot_cost: f64 = df.iter().map(|r| r.cost).sum();
        let tot_val: f64 = df.iter().map(|r| r.value).filter(|v| !v.is_nan()).sum();
        let unpriced: usize = df.iter().map(|r| r.unpriced).sum();
        let sub = format!(
            "Profits from {} winning positions ({}) would have bought shares costing {}, worth {} now ({}). Matching the plan means buying {} shares across {} names for about {} at current prices.",
            df.iter().map(|r| r.wins).sum::<usize>(),
            money(df.iter().map(|r| r.profits).sum(), false, 0),
            money(tot_cost, false, 0),
            money(tot_val, false, 0),
            money(tot_val - tot_cost, true, 0),
            to_buy.iter().map(|r| r.short_by).sum::<f64>().trunc() as i64,
            to_buy.len(),
            money(buy_cost, false, 0)
        );
        let mut note = "How it's counted: each closed winning option position adds its profit to a pot for that underlying on the day it closed; whenever the pot covers a share, whole shares are bought at that day's close and the rest stays in the pot (<b>Cash left</b>). Losing positions are ignored. <b>(L)</b> columns count losses too: they come out of the same pot, so they have to be earned back before more shares are bought (shares already bought are kept; red cash = losses still to recover). <b>Vs. plan</b> compares with all the shares you hold now, however you bought them.".to_string();
        if unpriced > 0 {
            note.push_str(&format!(" {} closing day(s) had no price history, so no shares were bought then.", unpriced));
        }
        format!(
            "<figure class=\"card wide\"><h3>Option profits reinvested in the underlying</h3><p class=\"sub\">{}</p>{}<p class=\"note\">{}</p></figure>",
            sub,
            table(&tb, "t_reinvest", &["Gain on shares", "Cash left (L)"]),
            note
        )
    }

    /// Positions tab: the Options reinvest card's plan, fed by each stock's dividends instead of option profits.
    pub fn dividend_card(&mut self) -> String {
        let a = self.a;
        if self.share {
            return String::new();
        }
        let divs: Vec<(NaiveDate, String, f64)> = a
            .ledger
            .cash_rows()
            .into_iter()
            .filter(|r| r.kind == crate::ledger::Kind::Income && a.start.map(|s| r.date >= s).unwrap_or(true))
            .map(|r| (r.date, r.symbol, r.cash))
            .collect();
        let buys: Vec<(NaiveDate, String, f64)> = a
            .ledger
            .events
            .iter()
            .filter(|e| e.kind == crate::ledger::Kind::Trade && !e.is_option && e.qty > 0.0)
            .map(|e| (e.ny_date(), e.symbol.clone(), e.qty))
            .collect();
        let df: Vec<_> = dividend_table(&divs, &buys, &a.bundle.bars, &|u| spot_from(a, u)).into_iter().filter(|r| r.paid > 0.0).collect();
        if df.is_empty() {
            return String::new();
        }
        let mut held: IndexMap<String, f64> = IndexMap::new();
        for p in a.open_positions.iter().filter(|p| !p.is_option) {
            *held.entry(p.symbol.clone()).or_insert(0.0) += p.qty;
        }
        let diff = |c: &Cell| {
            let v = c.f();
            let base = if v.is_nan() || v.abs() < 1e-9 {
                "on plan".to_string()
            } else if v > 0.0 {
                format!("buy {}", util::g(v))
            } else {
                format!("{} extra", util::g(-v))
            };
            match c {
                Cell::OrderF(_, _, refs) => match serde_json::from_str::<Value>(refs).ok().and_then(|r| r.get("open").and_then(|x| x.as_f64())) {
                    Some(q) => format!("{} · {} on order", base, util::g(q)),
                    None => base,
                },
                _ => base,
            }
        };
        let mut tb = Tbl::new(&["Symbol", "Payments", "Dividends paid", "Shares", "Avg cost", "Cash left", "Price now", "Value now", "Gain on shares", "Dividend ROI", "Dividend ROI (ann.)", "ROI reinvested", "ROI reinvested (ann.)", "You hold", "Bought since", "Vs. plan"])
            .f("Payments", super::fg())
            .f("Dividends paid", super::fm(false, 2))
            .f("Shares", super::fg())
            .f("Avg cost", super::fm(false, 2))
            .f("Cash left", super::fm(false, 2))
            .f("Price now", super::fm(false, 2))
            .f("Value now", super::fm(false, 2))
            .f("Gain on shares", super::fm(true, 2))
            .f("Dividend ROI", super::fp(true, 1))
            .f("Dividend ROI (ann.)", super::fp(true, 1))
            .f("ROI reinvested", super::fp(true, 1))
            .f("ROI reinvested (ann.)", super::fp(true, 1))
            .f("You hold", super::fg())
            .f("Bought since", super::fg())
            .f("Vs. plan", diff)
            .tip("Payments", "Dividend payments received on this stock.")
            .tip("Dividends paid", "Total dividends received on this stock, net of any tax withheld.")
            .tip("Shares", "Whole shares the dividends would have bought at each pay day's close.")
            .tip("Cash left", "Dividends not yet used: less than one share's price.")
            .tip("Price now", "Current price of the stock.")
            .tip("Dividend ROI", "Dividends paid ÷ the cost basis of the shares you hold now (no longer held: everything you paid buying it).")
            .tip("ROI reinvested", "With the dividends reinvested: (value now of the plan's shares + cash left) ÷ the same cost basis as Dividend ROI.")
            .tip("Dividend ROI (ann.)", "Dividend ROI as a yearly rate, compounded like Annualized in the Risk & return summary, from your first buy of the stock to today (or to your last sale when you no longer hold it).")
            .tip("ROI reinvested (ann.)", "ROI reinvested as a yearly rate, over the same period as Dividend ROI (ann.).")
            .tip("Bought since", "Shares of this stock you bought on or after the first pay day the plan bought shares.")
            .tip("Vs. plan", "'buy N' = shares still to buy to match the plan; 'N extra' = you bought more than it calls for since then.");
        // as on the Options reinvest card: "Vs. plan" places a limit buy of the N shares still to buy (or changes the
        // open limit buy for the stock, if there is one); "Price now" always places a new one, N minus the shares
        // still to fill on its open limit buys, or 1 share when that leaves none
        let orders = O::parse_orders(&a.bundle.orders);
        let open_buy = |sym: &str| orders.iter().find(|o| !o.is_option && o.order_type == "limit" && o.legs.len() == 1 && o.legs[0].symbol == sym && o.legs[0].ratio > 0.0);
        let on_order = |sym: &str| -> f64 {
            orders.iter().filter(|o| !o.is_option && o.order_type == "limit" && o.legs.len() == 1 && o.legs[0].symbol == sym && o.legs[0].ratio > 0.0).map(|o| o.units).sum()
        };
        let buy = |r: &crate::reinvest::DivRow, v: f64, n: f64, from_plan: bool| -> Cell {
            if !r.price_now.is_finite() || r.price_now <= 0.0 || !super::is_ticker(&r.symbol) {
                return Cell::F(v);
            }
            if let Some(o) = open_buy(&r.symbol).filter(|_| from_plan) {
                let mut refs = json!({"label": format!("{} limit buy", r.symbol), "prefill": jr(r.price_now, 4), "open": on_order(&r.symbol)});
                if n >= 1.0 {
                    refs["qty"] = json!(n);
                }
                return Cell::OrderF(v, o.id.clone(), refs.to_string());
            }
            if n < 1.0 {
                return Cell::F(v);
            }
            let refs = json!({"label": format!("{} shares", r.symbol), "prefill": jr(r.price_now, 4), "buy": {"symbol": r.symbol, "qty": n}});
            Cell::OrderF(v, format!("buy:{}", r.symbol), refs.to_string())
        };
        // a stock no longer held: everything paid buying it in the analysis period (fees included)
        let basis_paid = |sym: &str| -> f64 {
            let paid: f64 = a.ledger.events.iter()
                .filter(|e| e.kind == crate::ledger::Kind::Trade && !e.is_option && e.qty > 0.0 && e.symbol == sym && a.start.map(|s| e.ny_date() >= s).unwrap_or(true))
                .map(|e| -e.cash)
                .sum();
            if paid > 0.0 { paid } else { f64::NAN }
        };
        // annualized like the Risk & return summary: (1 + ROI)^(1 / years) - 1, years = calendar days / 365.25, from
        // the first buy of the stock in the analysis period (else its first pay day) to today, or to its last sale
        // when no longer held
        let today = self.today();
        let stock_fills = |sym: &str| -> Vec<(NaiveDate, f64)> {
            a.ledger.events.iter()
                .filter(|e| e.kind == crate::ledger::Kind::Trade && !e.is_option && e.symbol == sym && a.start.map(|s| e.ny_date() >= s).unwrap_or(true))
                .map(|e| (e.ny_date(), e.qty))
                .collect()
        };
        let annualize = |roi: f64, sym: &str, held_now: bool| -> f64 {
            let fills = stock_fills(sym);
            let first_pay = divs.iter().filter(|x| x.1 == sym).map(|x| x.0).min();
            let Some(from) = fills.iter().filter(|f| f.1 > 0.0).map(|f| f.0).min().or(first_pay) else { return f64::NAN };
            let to = if held_now { today } else { fills.iter().filter(|f| f.1 < 0.0).map(|f| f.0).max().unwrap_or(today) };
            let years = ((to - from).num_days() as f64 / 365.25).max(1.0 / 365.25);
            if !roi.is_finite() {
                f64::NAN
            } else if roi > -1.0 {
                (1.0 + roi).powf(1.0 / years) - 1.0
            } else {
                -1.0
            }
        };
        for r in &df {
            let hq = held.get(&r.symbol).copied().unwrap_or(0.0);
            let basis = if hq > 0.0 { a.close_basis(&[(r.symbol.clone(), hq)]) } else { basis_paid(&r.symbol) };
            let roi = |x: f64| if basis.is_finite() && basis > 0.0 { x / basis } else { f64::NAN };
            let reinvested = if r.shares > 0 { r.value + r.cash } else { r.cash };
            tb.push(vec![
                Cell::s(&r.symbol),
                Cell::I(r.payments as i64),
                Cell::F(r.paid),
                Cell::I(r.shares),
                Cell::F(r.avg_cost),
                Cell::F(r.cash),
                buy(r, r.price_now, (r.short_by.ceil() - on_order(&r.symbol)).ceil().max(1.0), false),
                Cell::F(if r.shares > 0 { r.value } else { f64::NAN }),
                Cell::F(r.gain),
                Cell::F(roi(r.paid)),
                Cell::F(annualize(roi(r.paid), &r.symbol, hq > 0.0)),
                Cell::F(roi(reinvested)),
                Cell::F(annualize(roi(reinvested), &r.symbol, hq > 0.0)),
                Cell::F(hq),
                Cell::F(r.bought_since),
                buy(r, r.short_by, if r.short_by > 0.0 { r.short_by.ceil() } else { 0.0 }, true),
            ]);
        }
        let to_buy: Vec<_> = df.iter().filter(|r| r.short_by > 0.0).collect();
        let buy_cost: f64 = to_buy.iter().map(|r| r.short_by * r.price_now).filter(|v| !v.is_nan()).sum();
        let tot_cost: f64 = df.iter().map(|r| r.cost).sum();
        let tot_val: f64 = df.iter().map(|r| r.value).filter(|v| !v.is_nan()).sum();
        let unpriced: usize = df.iter().map(|r| r.unpriced).sum();
        let sub = format!(
            "Dividends from {} stock{} ({}) would have bought shares costing {}, worth {} now ({}). Matching the plan means buying {} shares across {} names for about {} at current prices.",
            df.len(),
            if df.len() == 1 { "" } else { "s" },
            money(df.iter().map(|r| r.paid).sum(), false, 0),
            money(tot_cost, false, 0),
            money(tot_val, false, 0),
            money(tot_val - tot_cost, true, 0),
            to_buy.iter().map(|r| r.short_by).sum::<f64>().trunc() as i64,
            to_buy.len(),
            money(buy_cost, false, 0)
        );
        let mut note = "How it's counted: each dividend paid on a stock adds to a pot for that stock on its pay day (net of any tax withheld); whenever the pot covers a share, whole shares are bought at that day's close and the rest stays in the pot (<b>Cash left</b>). <b>Vs. plan</b> compares with the shares you bought from the plan's first buy on (<b>Bought since</b>), however you bought them. <b>Dividend ROI</b> and <b>ROI reinvested</b> are against the cost basis of the shares you hold now; for a stock you no longer hold, against everything you paid buying it since the analysis start date. <b>(ann.)</b> columns turn them into yearly rates, compounded like Annualized in the Risk & return summary, from your first buy of the stock to today (or to your last sale). Counts dividends from the analysis start date.".to_string();
        if unpriced > 0 {
            note.push_str(&format!(" {} pay day(s) had no price history, so no shares were bought then.", unpriced));
        }
        format!(
            "<figure class=\"card wide\"><h3>Dividends reinvested in the stock</h3><p class=\"sub\">{}</p>{}<p class=\"note\">{}</p></figure>",
            sub,
            table(&tb, "t_divreinvest", &["Gain on shares", "Dividend ROI", "Dividend ROI (ann.)", "ROI reinvested", "ROI reinvested (ann.)"]),
            note
        )
    }

    /// The open-options cards: (re-pricing card, the per-underlying cards and the Greeks card).
    fn open_options(&mut self) -> (String, String) {
        let a = self.a;
        let op = &a.open_positions;
        if op.is_empty() || !op.iter().any(|p| p.is_option) {
            return (String::new(), String::new());
        }
        let today = a.equity.as_ref().map(|e| *e.dates.last().unwrap()).unwrap_or_else(|| self.today());
        let oo: Vec<&OpenPos> = op.iter().filter(|p| p.is_option && p.expiry.map(|e| e >= today).unwrap_or(false)).collect();
        let mut by: BTreeMap<&str, Vec<&OpenPos>> = BTreeMap::new();
        for p in &oo {
            by.entry(p.underlying.as_str()).or_default().push(p);
        }
        let mut out = Vec::new();
        struct GRow {
            sym: String,
            und: String,
            contract: String,
            qty: f64,
            iv: Option<f64>,
            d: f64,
            g: f64,
            t: f64,
            v: f64,
        }
        let mut greek_rows: Vec<GRow> = Vec::new();
        for (i, (und, g)) in by.iter().enumerate() {
            let mspot = self.market().and_then(|m| m.underlyings.get(*und)).and_then(|u| u.spot).filter(|s| *s != 0.0);
            let spot = mspot.or_else(|| spot_from(a, und));
            for r in g {
                let snap = a.bundle.option_snapshots.get(&r.symbol).unwrap_or(crate::jv::empty_obj());
                let iv = crate::jv::f(snap, "impliedVolatility");
                if let Some(gk) = crate::jv::obj(snap.get("greeks")).filter(|o| !o.is_empty()) {
                    let gv = |k: &str| gk.get(k).and_then(crate::jv::float_of).unwrap_or(0.0) * 100.0 * r.qty;
                    greek_rows.push(GRow { sym: r.symbol.clone(), und: und.to_string(), contract: super::leg(&r.symbol), qty: r.qty, iv, d: gv("delta"), g: gv("gamma"), t: gv("theta"), v: gv("vega") });
                }
            }
            let sh: Vec<&OpenPos> = op.iter().filter(|p| !p.is_option && p.symbol == *und).collect();
            let shares: f64 = sh.iter().map(|p| p.qty).sum();
            let share_cost: f64 = sh.iter().map(|p| p.cost_basis).sum();
            let share_value: f64 = sh.iter().map(|p| if p.market_value.is_nan() { 0.0 } else { p.market_value }).sum();
            if shares != 0.0 {
                greek_rows.push(GRow { sym: String::new(), und: und.to_string(), contract: "shares".into(), qty: shares, iv: None, d: shares, g: 0.0, t: 0.0, v: 0.0 });
            }
            let Some(spot) = spot else { continue };
            out.push(self.readings_card(i, und, g, spot, shares, share_cost, share_value));
        }
        let mut html_g = String::new();
        if !greek_rows.is_empty() {
            let mut tot: BTreeMap<String, [f64; 4]> = BTreeMap::new();
            for r in &greek_rows {
                let e = tot.entry(r.und.clone()).or_insert([0.0; 4]);
                e[0] += r.d;
                e[1] += r.g;
                e[2] += r.t;
                e[3] += r.v;
            }
            for (und, v) in tot {
                greek_rows.push(GRow { sym: String::new(), und, contract: "TOTAL".into(), qty: f64::NAN, iv: None, d: v[0], g: v[1], t: v[2], v: v[3] });
            }
            crate::util::sort_by(&mut greek_rows, |x, y| (x.und.clone(), x.contract != "TOTAL", x.contract.clone()).cmp(&(y.und.clone(), y.contract != "TOTAL", y.contract.clone())));
            let mut tb = Tbl::new(&["Underlying", "Contract", "Qty", "IV", "Δ shares", "Γ", "Θ $/day", "Vega $/vol-pt"])
                .f("Qty", |c| if c.f().is_nan() { String::new() } else { util::g(c.f()) })
                .f("IV", |c| if c.f().is_nan() { String::new() } else { pct(c.f(), false, 0) })
                .f("Δ shares", super::fnum(1))
                .f("Γ", super::fnum(2))
                .f("Θ $/day", super::fm(true, 2))
                .f("Vega $/vol-pt", super::fm(true, 2));
            // one collapsible group per underlying: the TOTAL row shows, its contracts and shares expand
            for r in &greek_rows {
                let total = r.contract == "TOTAL";
                let contract = if total {
                    let n = greek_rows.iter().filter(|x| x.und == r.und && x.contract != "TOTAL" && x.contract != "shares").count();
                    let sh = greek_rows.iter().any(|x| x.und == r.und && x.contract == "shares");
                    format!("Total · {} contract{}{}", n, if n == 1 { "" } else { "s" }, if sh { " + shares" } else { "" })
                } else {
                    r.contract.clone()
                };
                tb.push_grouped(vec![Cell::s(&r.und), Cell::s(contract), Cell::F(r.qty), Cell::of(r.iv), Cell::F(r.d), Cell::F(r.g), Cell::F(r.t), Cell::F(r.v)], &r.und, total);
                if !total {
                    tb.badge("Contract", self.exp_badge(&[r.sym.as_str()]));
                }
            }
            html_g = format!(
                "<figure class=\"card wide\"><h3>Open option Greeks</h3><p class=\"sub\">Position Greeks from Alpaca snapshots, totalled per underlying: ▸ shows the contracts and shares behind a total. Δ in share-equivalents; Θ is dollars per day; vega is dollars per 1 vol point.</p>{}</figure>",
                table(&tb, "t_greeks", &["Θ $/day"])
            );
        }
        let card = if out.is_empty() {
            String::new()
        } else {
            let unds: Vec<String> = by.keys().map(|s| s.to_string()).collect();
            self.rp_card(&unds, "Edit a price or apply an IV change and the estimated value and the dotted curve of every reading for that underlying update, here and on the Orders tab.")
        };
        (card, format!("{}{}", out.concat(), html_g))
    }

    #[allow(clippy::too_many_arguments)]
    fn readings_card(&mut self, i: usize, und: &str, g: &[&OpenPos], spot: f64, shares: f64, share_cost: f64, share_value: f64) -> String {
        let mprices = if self.share { HashMap::new() } else { self.model_prices() };
        let a = self.a;
        let bands = if self.share { HashMap::new() } else { self.position_bands() };
        let rows: Vec<OptRow> = g
            .iter()
            .map(|r| OptRow { symbol: r.symbol.clone(), qty: r.qty, cost_basis: a.held_cost(&r.symbol), market_value: if r.market_value.is_nan() { 0.0 } else { r.market_value } })
            .collect();
        let (units, odd, split) = build_units(&rows, shares, share_cost, share_value, &a.bundle.option_snapshots, self.market());
        let mut by_combo: IndexMap<String, Vec<String>> = IndexMap::new();
        for r in g {
            for lot in a.ledger.open_lots.get(&r.symbol).map(|v| v.as_slice()).unwrap_or(&[]) {
                let n = if split { lot.qty.abs().round() as usize } else { 1 };
                let key = lot.combo_id.map(|c| c.to_string()).unwrap_or_else(|| format!("solo-{}", r.symbol));
                by_combo.entry(key).or_default().extend(std::iter::repeat(r.symbol.clone()).take(n.max(1)));
            }
        }
        let opened: Vec<Vec<String>> = by_combo.into_values().collect();
        let (rs, mut whole) = readings(&units, spot, &self.now, Some(&opened));
        if rs.is_empty() {
            return String::new();
        }
        let n_legs = g.len();
        let snaps = &a.bundle.option_snapshots;
        let mut model = None;
        let mut leg_models = None;
        let mut est_unreal = 0.0;
        let mut is_open = false;
        let mut when_s = String::new();
        if let Some(m) = self.market().filter(|m| m.underlyings.contains_key(und)).cloned() {
            let ur: Vec<&crate::interpret::Unit> = units.iter().collect();
            let models = O::models_for(&ur, snaps, Some(&m), und, &rp::underlying_ivs(snaps));
            whole.today = O::curve_open(&ur, &models, &whole.x, 0.0);
            model = Some(O::model_payload(&ur, &models));
            leg_models = Some(models);
            est_unreal = interp(spot, &whole.x, &whole.today);
            is_open = m.is_open;
            when_s = when(&m);
        }
        // the whole position's error band (Model: Kalman filter), and where the stock may be at the first expiration
        // and, while the market is closed, at the next open (payoff.js's price shading)
        let whole_band = leg_models.as_ref().and_then(|lm| O::band_open(&units.iter().collect::<Vec<_>>(), lm, &whole.x, 0.0));
        let first_exp = units.iter().filter_map(|u| crate::occ::parse_occ(&u.symbol)).map(|c| c.expiry).min();
        let xc = match self.market().cloned() {
            Some(m) => super::price_shading(&m, und, first_exp, !m.is_open && model.is_some()),
            None => json!([]),
        };
        let lot_shares = shares - odd.as_ref().map(|o| o.qty).unwrap_or(0.0);
        let stock_note = if lot_shares != 0.0 { format!(" + {} shares", util::g(lot_shares)) } else { String::new() };
        let odd_note = match &odd {
            Some(o) => {
                let q = o.qty.abs();
                format!(
                    " {} odd-lot share{} (not a multiple of 100) {} left out: shares only count toward a strategy in 100-share lots, one per contract.",
                    util::g(q),
                    if q != 1.0 { "s" } else { "" },
                    if q != 1.0 { "are" } else { "is" }
                )
            }
            None => String::new(),
        };
        let mut head = format!(
            "Whole position: max gain {} · max loss {} · profit zone {} · unrealized {}{}",
            lim(whole.max_gain),
            super::lim_loss(whole.max_loss),
            super::zones_text(&whole.zones),
            money(whole.unrealized, true, 2),
            match whole.greeks.theta.filter(|t| *t != 0.0) {
                Some(t) => format!(" · Δ {} sh · Θ {}/day", num(whole.greeks.delta.unwrap_or(0.0), 1), money(t, true, 2)),
                None => String::new(),
            }
        );
        // Alpaca's own marks, when they differ from the values used here
        {
            let mid: f64 = g.iter().map(|p| p.market_value).sum();
            let brk: f64 = g.iter().map(|p| p.broker_value).sum();
            if mid.is_finite() && brk.is_finite() && (mid - brk).abs() >= 1.0 {
                let cost: f64 = g.iter().map(|p| a.held_cost(&p.symbol)).sum();
                head.push_str(&format!(
                    "<br><span class=\"muted\">Values are {}. Alpaca's position marks say value {} · unrealized {}: they can sit at the closing side of wide quotes (shorts at the ask, longs at the bid).</span>",
                    self.valued_at(),
                    money(brk, true, 2),
                    money(brk - cost, true, 2)
                ));
            }
        }
        if let Some(mp) = &model {
            head.push_str(&format!(
                "<br><span class=\"rp-est\" id=\"est_rd_{}\">Estimated at {}: unrealized <b>{}</b> · value {}</span>",
                i,
                when_s,
                money(est_unreal, true, 2),
                money(est_unreal + mp.cost, true, 2)
            ));
        }
        let orders = if self.share { Vec::new() } else { O::parse_orders(&a.bundle.orders) };
        // the option legs of a group, summed per contract (None when it holds shares: no multi-leg order)
        let legs_of = |units: &[crate::interpret::Unit]| -> Option<Vec<(String, f64)>> {
            let mut m: BTreeMap<String, f64> = BTreeMap::new();
            for u in units {
                if u.symbol == crate::interpret::STOCK {
                    return None;
                }
                *m.entry(u.symbol.clone()).or_insert(0.0) += u.qty;
            }
            let v: Vec<(String, f64)> = m.into_iter().filter(|x| x.1.abs() > 1e-9).collect();
            (!v.is_empty()).then_some(v)
        };
        // what closing a group is measured against: its cost group's cash in (Analysis::close_basis)
        let basis_of = |units: &[crate::interpret::Unit], own: f64| legs_of(units).map(|l| a.close_basis(&l)).unwrap_or(own);
        let mut opts = Vec::new();
        let mut views = Vec::new();
        for (j, r) in rs.iter().enumerate() {
            let vid = format!("iv_{}_{}", i, j);
            let mut lbls: Vec<String> = r.groups.iter().map(|g| g.legs_label()).collect();
            lbls.sort();
            let label = r.label();
            let mut parts: Vec<&str> = vec![und, &label];
            parts.extend(lbls.iter().map(|s| s.as_str()));
            let fid = format!("f_read_{}", slug(&parts));
            let tag = if r.as_opened { "As opened: " } else { "" };
            let warn = if r.undefined() > 0 { format!(" ({} undefined-risk)", r.undefined()) } else { String::new() };
            opts.push(format!("<option value=\"{}\">{}</option>", vid, esc(&format!("{}{}{}", tag, label, warn))));
            // the payoff chart (payoff.js, as the Strategy explorer draws it)
            let mut lines = Vec::new();
            for (k, grp) in r.groups.iter().enumerate() {
                lines.push(json!({"kind": "group", "k": k, "g": k, "name": format!("{} ({})", grp.strategy, grp.legs_label()), "x": jraw(&grp.curve_x), "y": jraw(&grp.curve_expiry), "tag": grp.strategy}));
            }
            lines.push(json!({"kind": "whole", "fill": true, "name": "Whole position at expiration", "y": jraw(&whole.expiry), "tag": "whole position"}));
            let nm = if model.is_some() {
                if is_open { "Whole position now (est.)" } else { "Whole position at next open (est.)" }
            } else {
                "Whole position today"
            };
            let open_tag = if model.is_some() { if is_open { "now (est.)" } else { "next open (est.)" } } else { "today" };
            // at Model: Kalman filter, in a cloud of its uncertainty (the legs' error bands at each price)
            match &whole_band {
                Some(sd) => lines.push(json!({"kind": "open", "name": format!("{}, ±2σ shaded)", nm.trim_end_matches(')')), "y": jraw(&whole.today), "group": "open",
                    "sd": sd.iter().map(|v| jr(*v, 2)).collect::<Vec<_>>(), "tag": open_tag})),
                None => lines.push(json!({"kind": "open", "name": nm, "y": jraw(&whole.today), "group": "open", "tag": open_tag})),
            }
            let mut mark = Value::Null;
            let mut points = Vec::new();
            if let Some(mp) = &model {
                mark = json!({"x": jf(spot), "y": jr(est_unreal, 2)});
                // the estimate at each later trading day's close until the first expiration, fading out
                let days = self.day_lines(mp, &whole.x);
                lines.extend(days);
                // the table's checkboxes: which strategies the whole-position curves add up (each one's legs)
                let sel = leg_models.as_ref().filter(|_| r.groups.len() > 1).map(|lm| json!({
                    "table": format!("t_read_{}_{}", i, j),
                    "groups": r.groups.iter().enumerate().map(|(k, g)| {
                        let gu: Vec<&crate::interpret::Unit> = g.units.iter().collect();
                        json!({"key": format!("{}|{}", g.strategy, g.legs_label()), "t": k, "m": O::model_payload(&gu, lm).to_json()})
                    }).collect::<Vec<_>>()}));
                self.rp_views.push(json!({"kind": "pos", "fid": fid, "und": und, "x": jraw(&whole.x), "order": mp.to_json(), "pos": Value::Null, "net": 0.0, "um": Value::Null,
                    "est": format!("est_rd_{}", i), "rows": [], "sel": sel.unwrap_or(Value::Null)}));
            }
            // open closing orders: the P&L they lock in, and where today's value curve reaches it
            if !self.share {
                let mut seen: Vec<String> = Vec::new();
                let mut cands: Vec<(Vec<(String, f64)>, f64, &[f64], &[f64], String)> = Vec::new();
                if let Some(l) = legs_of(&units) {
                    let b = a.close_basis(&l);
                    cands.push((l, b, &whole.x, &whole.today, "whole position".into()));
                }
                for grp in &r.groups {
                    if let Some(l) = legs_of(&grp.units) {
                        let b = a.close_basis(&l);
                        cands.push((l, b, &grp.curve_x, &grp.curve_today, grp.strategy.clone()));
                    }
                }
                for (l, basis, xs, now, what) in cands {
                    let (id, _, fill) = closer(a, &l, basis, f64::NAN, &orders, "0");
                    let Some((pnl, net)) = fill else {
                        if let Some((id, line)) = roll_line(&l, &orders, &what, &whole.x) {
                            if !seen.contains(&id) {
                                seen.push(id);
                                lines.push(line);
                            }
                        }
                        continue;
                    };
                    if seen.contains(&id) {
                        continue;
                    }
                    seen.push(id);
                    let price = format!("${:.2} {}", net.abs(), if net < 0.0 { "credit" } else { "debit" });
                    // every x of the chart, so the unified hover lists it wherever you point
                    lines.push(json!({"kind": "close", "name": format!("Closing order ({}) at {}: {} if filled", what, price, money(pnl, true, 2)),
                        "y": whole.x.iter().map(|_| jr(pnl, 2)).collect::<Vec<_>>(), "tag": "closing order"}));
                    if let Some(p) = fills_here(xs, now, pnl, und, &price) {
                        points.push(p);
                    }
                }
            }
            let fig = self.payoff(&fid, json!({"x": jraw(&whole.x), "lines": lines, "points": points, "mark": mark, "spot": jf(spot), "spotText": format!("spot ${}", util::commas(spot, 2)),
                "dayRange": super::day_range(a, und), "xc": xc.clone(), "strikes": strikes_of_units(&units), "xTitle": format!("{} price at expiration", und), "yTitle": "Profit / loss ($)"}));
            let mut tb = Tbl::new(&["Strategy", "Legs", "Cost", "Value", "Unrealized", "P&L at natural", "P&L at model", "P&L if filled", "Max gain", "Max loss", "Profit zone", "Δ sh", "Θ $/day"])
                .priced(self.priced_cols(&["Value", "Unrealized"]))
                .f("Cost", super::fm(true, 2))
                .f("Value", super::fm(true, 2))
                .f("Unrealized", super::fm(true, 2))
                .f("P&L at natural", super::fm(true, 2))
                .f("P&L at model", super::fm(true, 2))
                .f("P&L if filled", { let m = super::fm(true, 2); move |c: &Cell| match c { Cell::Order(t, _, _) => t.clone(), _ => m(c) } })
                .f("Max gain", super::flim())
                .f("Max loss", super::flim_loss())
                .f("Δ sh", super::fnum(1))
                .f("Θ $/day", super::fm(true, 2));
            for grp in &r.groups {
                let gb = basis_of(&grp.units, grp.cost);
                tb.push(vec![
                    Cell::s(&grp.strategy),
                    Cell::s(grp.legs_label()),
                    Cell::F(gb),
                    Cell::F(grp.value),
                    match legs_of(&grp.units).filter(|_| !self.share) {
                        Some(l) => {
                            let (id, refs, _) = closer(a, &l, gb, grp.value, &orders, &format!("{}{}", i, j));
                            Cell::OrderF(grp.value - gb, id, refs)
                        }
                        None => Cell::F(grp.value - gb),
                    },
                    natural_cell(a, und, &grp.units.iter().map(|u| (u.symbol.clone(), u.qty)).collect::<Vec<_>>(), natural_units(a, und, &grp.units) - gb, &self.now),
                    model_cell(model_units(&mprices, und, &grp.units) - gb),
                    // the open order that closes exactly these legs, if it fills at its limit
                    match legs_of(&grp.units).filter(|_| !self.share) {
                        Some(l) => match closer(a, &l, gb, f64::NAN, &orders, "0") {
                            (id, refs, Some((pnl, _))) => {
                                let mut v: Value = serde_json::from_str(&refs).unwrap_or(json!({}));
                                v["profit"] = json!(true);
                                Cell::OrderF(pnl, id, v.to_string())
                            }
                            _ => roll_cell(&l, &orders).unwrap_or(Cell::N),
                        },
                        None => Cell::N,
                    },
                    Cell::F(grp.max_gain),
                    Cell::F(grp.max_loss),
                    super::zone_cell(&grp.zones, &grp.breakevens),
                    Cell::F(grp.greeks.delta.unwrap_or(f64::NAN)),
                    Cell::F(grp.greeks.theta.unwrap_or(f64::NAN)),
                ]);
                tb.badge("Legs", self.exp_badge(&grp.units.iter().map(|u| u.symbol.as_str()).collect::<Vec<_>>()));
                if let Some(b) = units_band(&bands, &grp.units) {
                    tb.pm("Value", super::pm_usd(Some(b), 2));
                    tb.pm("Unrealized", super::pm_usd(Some(b), 2));
                }
            }
            let sum_loss = r.sum_max_loss();
            let n_strat = r.groups.iter().filter(|g| g.strategy != "Odd-lot shares").count();
            let summary = format!(
                "<p class=\"sub\">{} strateg{} · sum of each one's own max loss {}{}.</p>",
                n_strat,
                if n_strat != 1 { "ies" } else { "y" },
                lim(sum_loss),
                if n_strat > 1 && !sum_loss.is_infinite() {
                    " (margin-style worst case: the groups' worst prices differ, so this overstates what the legs can lose together, but it's what you could be left exposed to after closing some groups and keeping others)"
                } else {
                    ""
                }
            );
            views.push(format!(
                "<div class=\"interp-view\" id=\"{}\"{}>{}{}{}</div>",
                vid,
                if j == 0 { "" } else { " hidden" },
                summary,
                table(&tb, &format!("t_read_{}_{}", i, j), &["Unrealized", "P&L at natural", "P&L at model", "P&L if filled"]),
                fig
            ));
        }
        // ---- one position at a time: every distinct strategy group of the readings above, on its own
        let mut seen_g: Vec<String> = Vec::new();
        let mut one_opts = Vec::new();
        for r in &rs {
            for grp in &r.groups {
                let key = format!("{}|{}", grp.strategy, grp.legs_label());
                if seen_g.contains(&key) || rs.iter().all(|r| r.groups.len() < 2) {
                    continue;
                }
                seen_g.push(key);
                let k = seen_g.len() - 1;
                let vid = format!("iv_{}_g{}", i, k);
                let fid = format!("f_readg_{}", slug(&[und, &grp.strategy, &grp.legs_label()]));
                let gname = format!("{} ({})", grp.strategy, grp.legs_label());
                let gb = basis_of(&grp.units, grp.cost);
                one_opts.push(format!("<option value=\"{}\" data-g=\"{}\">{}</option>", vid, esc(&format!("{}|{}", grp.strategy, grp.legs_label())), esc(&gname)));
                let gu: Vec<&crate::interpret::Unit> = grp.units.iter().collect();
                let mut stats = format!(
                    "{} · cost {} · value {} · unrealized {} · max gain {} · max loss {} · profit zone {}{}",
                    esc(&gname),
                    money(gb, true, 2),
                    money(grp.value, true, 2),
                    money(grp.value - gb, true, 2),
                    lim(grp.max_gain),
                    super::lim_loss(grp.max_loss),
                    super::zones_text(&grp.zones),
                    match grp.greeks.theta.filter(|t| *t != 0.0) {
                        Some(t) => format!(" · Δ {} sh · Θ {}/day", num(grp.greeks.delta.unwrap_or(0.0), 1), money(t, true, 2)),
                        None => String::new(),
                    }
                );
                // the payoff chart (payoff.js, as the Strategy explorer draws it)
                let mut lines = vec![json!({"kind": "main", "name": format!("{} at expiration", grp.strategy), "y": jraw(&grp.curve_expiry), "tag": "at expiration"})];
                let gm = leg_models.as_ref().map(|lm| (O::model_payload(&gu, lm), O::curve_open(&gu, lm, &grp.curve_x, 0.0), O::band_open(&gu, lm, &grp.curve_x, 0.0)));
                let today_y = gm.as_ref().map(|g| g.1.clone()).unwrap_or_else(|| grp.curve_today.clone());
                let nm = match (&gm, is_open) {
                    (Some(_), true) => format!("{} now (est.)", grp.strategy),
                    (Some(_), false) => format!("{} at next open (est.)", grp.strategy),
                    _ => format!("{} today", grp.strategy),
                };
                let open_tag = match (&gm, is_open) {
                    (Some(_), true) => "now (est.)",
                    (Some(_), false) => "next open (est.)",
                    _ => "today",
                };
                // at Model: Kalman filter, in a cloud of its uncertainty (the legs' error bands at each price)
                match gm.as_ref().and_then(|g| g.2.as_ref()) {
                    Some(sd) => lines.push(json!({"kind": "open", "name": format!("{}, ±2σ shaded)", nm.trim_end_matches(')')), "y": jraw(&today_y), "group": "open",
                        "sd": sd.iter().map(|v| jr(*v, 2)).collect::<Vec<_>>(), "tag": open_tag})),
                    None => lines.push(json!({"kind": "open", "name": nm, "y": jraw(&today_y), "group": "open", "tag": open_tag})),
                }
                let mut mark = Value::Null;
                let mut points = Vec::new();
                if let Some((mp, _, _)) = &gm {
                    let est = interp(spot, &grp.curve_x, &today_y);
                    stats.push_str(&format!(
                        "<br><span class=\"rp-est\" id=\"est_rdg_{}_{}\">Estimated at {}: unrealized <b>{}</b> · value {}</span>",
                        i, k, when_s, money(est, true, 2), money(est + mp.cost, true, 2)
                    ));
                    mark = json!({"x": jf(spot), "y": jr(est, 2)});
                    // the estimate at each later trading day's close until the first expiration, fading out
                    let days = self.day_lines(mp, &grp.curve_x);
                    lines.extend(days);
                    self.rp_views.push(json!({"kind": "pos", "fid": fid, "und": und, "x": jraw(&grp.curve_x), "order": mp.to_json(), "pos": Value::Null, "net": 0.0, "um": Value::Null,
                        "est": format!("est_rdg_{}_{}", i, k), "rows": []}));
                }
                // its open closing order: the P&L it locks in
                let mut close_cell = Cell::N;
                let mut unreal_cell = Cell::F(grp.value - gb);
                if let Some(l) = legs_of(&grp.units).filter(|_| !self.share) {
                    let (id, refs, fill) = closer(a, &l, gb, grp.value, &orders, &format!("{}{}", i, k));
                    unreal_cell = Cell::OrderF(grp.value - gb, id, refs);
                    if let (id, refs, Some((pnl, net))) = (closer(a, &l, gb, f64::NAN, &orders, "0").0, closer(a, &l, gb, f64::NAN, &orders, "0").1, fill.or(closer(a, &l, gb, f64::NAN, &orders, "0").2)) {
                        let mut v: Value = serde_json::from_str(&refs).unwrap_or(json!({}));
                        v["profit"] = json!(true);
                        close_cell = Cell::OrderF(pnl, id, v.to_string());
                        let price = format!("${:.2} {}", net.abs(), if net < 0.0 { "credit" } else { "debit" });
                        lines.push(json!({"kind": "close", "name": format!("Closing order at {}: {} if filled", price, money(pnl, true, 2)),
                            "y": grp.curve_x.iter().map(|_| jr(pnl, 2)).collect::<Vec<_>>(), "tag": "closing order"}));
                        if let Some(p) = fills_here(&grp.curve_x, &today_y, pnl, und, &price) {
                            points.push(p);
                        }
                    } else if let Some(c) = roll_cell(&l, &orders) {
                        close_cell = c;
                        lines.extend(roll_line(&l, &orders, "", &grp.curve_x).map(|x| x.1));
                    }
                }
                let fig = self.payoff(&fid, json!({"x": jraw(&grp.curve_x), "lines": lines, "points": points, "mark": mark, "spot": jf(spot), "spotText": format!("spot ${}", util::commas(spot, 2)),
                    "dayRange": super::day_range(a, und), "xc": xc.clone(), "strikes": strikes_of_units(&grp.units), "xTitle": format!("{} price at expiration", und), "yTitle": "Profit / loss ($)"}));
                let mut tb = Tbl::new(&["Strategy", "Legs", "Cost", "Value", "Unrealized", "P&L at natural", "P&L at model", "P&L if filled", "Max gain", "Max loss", "Profit zone", "Δ sh", "Θ $/day"])
                .priced(self.priced_cols(&["Value", "Unrealized"]))
                    .f("Cost", super::fm(true, 2))
                    .f("Value", super::fm(true, 2))
                    .f("Unrealized", super::fm(true, 2))
                    .f("P&L at natural", super::fm(true, 2))
                    .f("P&L at model", super::fm(true, 2))
                    .f("P&L if filled", { let m = super::fm(true, 2); move |c: &Cell| match c { Cell::Order(t, _, _) => t.clone(), _ => m(c) } })
                    .f("Max gain", super::flim())
                    .f("Max loss", super::flim_loss())
                    .f("Δ sh", super::fnum(1))
                    .f("Θ $/day", super::fm(true, 2));
                tb.push(vec![
                    Cell::s(&grp.strategy),
                    Cell::s(grp.legs_label()),
                    Cell::F(gb),
                    Cell::F(grp.value),
                    unreal_cell,
                    natural_cell(a, und, &grp.units.iter().map(|u| (u.symbol.clone(), u.qty)).collect::<Vec<_>>(), natural_units(a, und, &grp.units) - gb, &self.now),
                    model_cell(model_units(&mprices, und, &grp.units) - gb),
                    close_cell,
                    Cell::F(grp.max_gain),
                    Cell::F(grp.max_loss),
                    super::zone_cell(&grp.zones, &grp.breakevens),
                    Cell::F(grp.greeks.delta.unwrap_or(f64::NAN)),
                    Cell::F(grp.greeks.theta.unwrap_or(f64::NAN)),
                ]);
                tb.badge("Legs", self.exp_badge(&grp.units.iter().map(|u| u.symbol.as_str()).collect::<Vec<_>>()));
                if let Some(b) = units_band(&bands, &grp.units) {
                    tb.pm("Value", super::pm_usd(Some(b), 2));
                    tb.pm("Unrealized", super::pm_usd(Some(b), 2));
                }
                views.push(format!(
                    "<div class=\"interp-view\" id=\"{}\" hidden><p class=\"sub\">{}</p>{}{}</div>",
                    vid,
                    stats,
                    table(&tb, &format!("t_readg_{}_{}", i, k), &["Unrealized", "P&L at natural", "P&L at model", "P&L if filled"]),
                    fig
                ));
            }
        }
        if !one_opts.is_empty() {
            opts = vec![format!("<optgroup label=\"All positions together\">{}</optgroup><optgroup label=\"One position\">{}</optgroup>", opts.concat(), one_opts.concat())];
        }
        let more = if split { "" } else { " Legs with several contracts are kept whole here (too many contracts to split every way)." };
        format!(
            "<figure class=\"card wide\"><h3>{}: {} way{} to read {} open leg{}{}</h3><p class=\"sub\">{}</p><label class=\"pick\">Interpretation <select class=\"interp\" data-box=\"ib_{}\">{}</select></label><div id=\"ib_{}\">{}</div><p class=\"note\">Every reading is the same legs, so total P&L is identical. What changes is how risk is grouped: per-group max loss and breakevens, and what you'd be left holding if you closed one group. Expiration curves value all legs at intrinsic, ignoring time value left on later-dated legs of calendars/diagonals.{}{}</p></figure>",
            super::ticker(und),
            rs.len(),
            if rs.len() != 1 { "s" } else { "" },
            n_legs,
            if n_legs != 1 { "s" } else { "" },
            stock_note,
            head,
            i,
            opts.concat(),
            i,
            views.concat(),
            more,
            odd_note
        )
    }
}

impl<'a> Report<'a> {
    /// For each open option position (combo): what the change-price popup needs to close it at a chosen
    /// profit. If an open order already closes exactly its legs, that order (to change); otherwise a new
    /// closing order ("new:<combo>") with the legs reversed. Profit is measured against the open lots'
    /// cost, like the unrealized P&L.
    fn close_targets(&self) -> HashMap<usize, (String, String, Option<f64>)> {
        let a = self.a;
        let mark: HashMap<&str, f64> = a.open_positions.iter().map(|p| (p.symbol.as_str(), p.price)).collect();
        let mut legs: BTreeMap<usize, BTreeMap<String, (f64, f64, f64)>> = BTreeMap::new();   // qty, cost, value
        for (sym, lots) in &a.ledger.open_lots {
            if crate::occ::parse_occ(sym).is_none() {
                continue;
            }
            for l in lots {
                let Some(cid) = l.combo_id else { continue };
                let e = legs.entry(cid).or_default().entry(sym.clone()).or_insert((0.0, 0.0, 0.0));
                e.0 += l.qty;
                e.1 += l.qty * l.price * l.multiplier;
                e.2 += l.qty * mark.get(sym.as_str()).copied().unwrap_or(f64::NAN) * l.multiplier;
            }
        }
        let orders = O::parse_orders(&a.bundle.orders);
        let mut out = HashMap::new();
        for (cid, lg) in legs {
            let lg: Vec<(String, f64, f64, f64)> = lg.into_iter().filter(|(_, v)| v.0.abs() > 1e-9).map(|(k, v)| (k, v.0, v.1, v.2)).collect();
            if lg.is_empty() {
                continue;
            }
            let value: f64 = lg.iter().map(|x| x.3).sum();
            let qty: Vec<(String, f64)> = lg.iter().map(|x| (x.0.clone(), x.1)).collect();
            let basis = a.close_basis(&qty);
            let (id, refs, fill) = closer(a, &qty, basis, value, &orders, &cid.to_string());
            let if_filled = fill.map(|f| f.0);
            if !id.is_empty() {
                out.insert(cid, (id, refs.to_string(), if_filled));
            }
        }
        out
    }
}

impl<'a> Report<'a> {
    /// Open strategies whose held legs are closed by more than one open closing order, or only partly by one: the
    /// legs each of those orders closes, in order, then the legs no order closes (if any). An order that closes the
    /// same contracts as several strategies is shared out between them, oldest strategy first; an order only counts
    /// for legs it closes (every leg of it sells what's held long or buys back what's held short).
    fn closer_splits(&self) -> HashMap<usize, Vec<IndexMap<String, f64>>> {
        let a = self.a;
        let mut held: BTreeMap<usize, IndexMap<String, f64>> = BTreeMap::new();
        let open_time = |cid: usize| a.ledger.combos.get(cid.wrapping_sub(1)).map(|c| c.open_time);
        for (sym, lots) in &a.ledger.open_lots {
            if crate::occ::parse_occ(sym).is_none() {
                continue;
            }
            for l in lots {
                if let Some(cid) = l.combo_id {
                    *held.entry(cid).or_default().entry(sym.clone()).or_insert(0.0) += l.qty;
                }
            }
        }
        // each strategy's legs in the order it opened them
        for (cid, h) in held.iter_mut() {
            if let Some(c) = a.ledger.combos.get(cid.wrapping_sub(1)) {
                let mut o: IndexMap<String, f64> = c.legs.keys().filter_map(|s| h.get(s).map(|q| (s.clone(), *q))).collect();
                for (s, q) in h.iter() {
                    o.entry(s.clone()).or_insert(*q);
                }
                *h = o;
            }
            h.retain(|_, q| q.abs() > 1e-9);
        }
        let mut cids: Vec<usize> = held.keys().copied().collect();
        cids.sort_by_key(|c| (open_time(*c), *c));
        let mut orders: Vec<O::PendingOrder> = O::parse_orders(&a.bundle.orders).into_iter().filter(|o| o.is_option && o.legs.iter().all(|l| l.is_option())).collect();
        crate::util::sort_by(&mut orders, |x, y| x.submitted.cmp(&y.submitted).then(x.id.cmp(&y.id)));
        // the orders the held lots were opened by (an mleg order's fills can carry its legs' ids)
        let keys: std::collections::HashSet<&str> = a.ledger.open_lots.values().flatten().filter(|l| l.combo_id.is_some()).map(|l| l.order_key.as_str()).collect();
        let opening: std::collections::HashSet<String> = a
            .bundle
            .orders
            .iter()
            .filter(|o| {
                std::iter::once(crate::jv::s(o, "id")).chain(crate::jv::arr(o.get("legs")).iter().map(|l| crate::jv::s(l, "id"))).any(|id| !id.is_empty() && keys.contains(id.as_str()))
            })
            .map(|o| crate::jv::s(o, "id"))
            .collect();
        let mut left = held.clone();
        let mut groups: HashMap<usize, Vec<IndexMap<String, f64>>> = HashMap::new();
        for o in &orders {
            // the order must say it closes (every leg "…_to_close") what's held: every leg on the other side of an
            // open position. An order that opened one of the strategies (still listed while its fills come in)
            // never counts.
            let closes = o.legs.iter().all(|l| {
                let q = l.ratio * o.units;
                l.intent == "close" && left.values().any(|h| h.get(&l.symbol).is_some_and(|hq| hq * q < 0.0))
            });
            if !closes || opening.contains(o.id.as_str()) {
                continue;
            }
            let mut need: Vec<(String, f64)> = o.legs.iter().map(|l| (l.symbol.clone(), -l.ratio * o.units)).collect();
            for cid in &cids {
                let h = left.get_mut(cid).unwrap();
                let mut g: IndexMap<String, f64> = IndexMap::new();
                for (sym, q) in need.iter_mut() {
                    if let Some(hq) = h.get_mut(sym.as_str()).filter(|hq| **hq * *q > 0.0) {
                        let take = hq.abs().min(q.abs()) * q.signum();
                        if take.abs() > 1e-9 {
                            *hq -= take;
                            *q -= take;
                            g.insert(sym.clone(), take);
                        }
                    }
                }
                if !g.is_empty() {
                    let order: Vec<&String> = held[cid].keys().collect();
                    g.sort_by_cached_key(|k, _| order.iter().position(|s| *s == k));
                    groups.entry(*cid).or_default().push(g);
                }
            }
        }
        let mut out = HashMap::new();
        for (cid, mut gs) in groups {
            let rest: IndexMap<String, f64> = left[&cid].iter().filter(|(_, q)| q.abs() > 1e-9).map(|(s, q)| (s.clone(), *q)).collect();
            if gs.len() < 2 && rest.is_empty() {
                continue;
            }
            if !rest.is_empty() {
                gs.push(rest);
            }
            out.insert(cid, gs);
        }
        out
    }

    /// The rows of an open strategy split by its closing orders (see `closer_splits`), in place of its one row.
    /// Each part shows its own legs' entry premium, risk and P&L; the last part (the legs no order closes, or else
    /// the last order's) also carries what the strategy's already-closed legs made, so the rows add up to the
    /// strategy's own.
    fn push_split_rows(&self, tb: &mut Tbl, r: &ComboRow, parts: &[IndexMap<String, f64>], spot: f64, mark: &HashMap<&str, f64>, models: &HashMap<String, f64>, bands: &HashMap<String, f64>) {
        let a = self.a;
        let Some(c0) = a.ledger.combos.get(r.combo_id.wrapping_sub(1)) else { return };
        // per contract held by the strategy: (qty, cost) of its lots
        let mut lots: HashMap<&str, (f64, f64, f64)> = HashMap::new();
        for (sym, ls) in &a.ledger.open_lots {
            for l in ls.iter().filter(|l| l.combo_id == Some(r.combo_id)) {
                let e = lots.entry(sym.as_str()).or_insert((0.0, 0.0, l.multiplier));
                e.0 += l.qty;
                e.1 += l.qty * l.price * l.multiplier;
            }
        }
        let cost = |s: &str, q: f64| lots.get(s).map(|(lq, lc, _)| if lq.abs() > 1e-9 { lc / lq * q } else { 0.0 }).unwrap_or(0.0);
        let mult = |s: &str| lots.get(s).map(|x| x.2).unwrap_or(100.0);
        let px = |s: &str| mark.get(s).copied().unwrap_or(f64::NAN);
        let orders = O::parse_orders(&a.bundle.orders);
        let held_now: std::collections::HashSet<&str> = a.open_positions.iter().filter(|p| p.qty != 0.0).map(|p| p.symbol.as_str()).collect();
        let open_d = util::ny_date(&r.open_time);
        let n = parts.len();
        let (mut other_cash, mut other_pnl) = (0.0, 0.0);
        for (i, g) in parts.iter().enumerate() {
            let last = i + 1 == n;
            let own_cost: f64 = g.iter().map(|(s, q)| cost(s, *q)).sum();
            let value: f64 = g.iter().map(|(s, q)| q * px(s) * mult(s)).sum();
            let own_pnl = value - own_cost;
            // the carrying row: the strategy's figures less the other rows'
            let cash = if last { r.net_premium - other_cash } else { -own_cost };
            let pnl = if last { r.pnl - other_pnl } else { own_pnl };
            let extra = pnl - own_pnl;
            other_cash += cash;
            other_pnl += pnl;
            let mut c = c0.clone();
            c.legs = g.clone();
            c.open_cash = cash;
            c.strategy = crate::ledger::classify(&c);
            let mr = crate::ledger::max_risk(&c);
            let legs_txt = g.iter().map(|(s, q)| format!("{}{} {}", if *q > 0.0 { "+" } else { "" }, util::g(*q), crate::analysis::leg_label(s))).collect::<Vec<_>>().join(", ");
            let exps: Vec<NaiveDate> = g.keys().filter_map(|s| crate::occ::parse_occ(s).map(|k| k.expiry)).collect();
            let natural = pnl + g.iter().map(|(s, q)| q * (natural_px(a, s, *q) - px(s)) * 100.0).sum::<f64>();
            let model = pnl + g.iter().map(|(s, q)| q * (models.get(s).copied().unwrap_or(f64::NAN) - px(s)) * 100.0).sum::<f64>();
            let qty: Vec<(String, f64)> = g.iter().map(|(s, q)| (s.clone(), *q)).collect();
            let (id, refs, fill) = if self.share { (String::new(), String::new(), None) } else { closer(a, &qty, own_cost - extra, value, &orders, &format!("{}{}", r.combo_id, i)) };
            tb.push(vec![
                Cell::s(iso(&r.open_time)),
                Cell::s(&r.underlying),
                Cell::s(&c.strategy),
                Cell::s(&legs_txt),
                Cell::F(spot),
                Cell::I(exps.iter().min().map(|e| (*e - open_d).num_days()).unwrap_or(r.dte)),
                Cell::F(cash),
                Cell::F(mr),
                Cell::s(r.outcome),
                Cell::F(util::secs(&r.open_time, &self.now) / 86400.0),
                if id.is_empty() { Cell::F(pnl) } else { Cell::OrderF(pnl, id.clone(), refs.clone()) },
                natural_cell(a, &r.underlying, &qty, natural, &self.now),
                if model.is_nan() { Cell::N } else { Cell::F(model) },
                match fill {
                    Some((f, _)) => {
                        let mut v: Value = serde_json::from_str(&refs).unwrap_or(json!({}));
                        v["target"] = Value::Null;
                        v["profit"] = json!(true);
                        Cell::OrderF(f, id.clone(), v.to_string())
                    }
                    None => Cell::N,
                },
                Cell::F(if mr > 0.0 { pnl / mr } else { f64::NAN }),
            ]);
            strat_pm(tb, bands, g.iter().filter(|(s, _)| held_now.contains(s.as_str())).map(|(s, q)| (s.as_str(), *q)), mr);
            let syms: Vec<&str> = g.keys().map(|s| s.as_str()).collect();
            tb.badge("Legs", self.exp_badge(&syms));
            let still: Vec<&str> = syms.iter().copied().filter(|s| held_now.contains(*s)).collect();
            let soonest = |ss: &[&str]| ss.iter().filter_map(|s| crate::occ::parse_occ(s).map(|c| c.expiry)).min();
            if let Some(e) = soonest(&still).or_else(|| soonest(&syms)) {
                tb.sort_key("Legs", self.dte_signed(e) as f64);
            }
        }
    }
}

/// A strategy group's value's error band (see ``Report::position_bands``); None when none of its legs has one.
fn units_band(bands: &HashMap<String, f64>, units: &[crate::interpret::Unit]) -> Option<f64> {
    let bs: Vec<(&str, f64)> = units.iter().filter_map(|u| bands.get(&u.symbol).map(|b| (u.symbol.as_str(), b * u.qty * 100.0))).collect();
    (!bs.is_empty()).then(|| rp::add_bands(bs))
}

/// At Model: Kalman filter, with positions valued at the model: the error band of an open strategy's P&L (what it
/// still holds, `legs` as symbol and signed qty, see ``Report::position_bands``) and of its return on `max_risk`.
fn strat_pm<'l>(tb: &mut Tbl, bands: &HashMap<String, f64>, legs: impl Iterator<Item = (&'l str, f64)>, max_risk: f64) {
    let bs: Vec<(&str, f64)> = legs.filter_map(|(s, q)| bands.get(s).map(|b| (s, b * q * 100.0))).collect();
    if bs.is_empty() {
        return;
    }
    let b = rp::add_bands(bs);
    tb.pm("P&L", super::pm_usd(Some(b), 2));
    if max_risk > 0.0 {
        tb.pm("Return on risk", super::pm_pct(Some(b / max_risk), 0));
    }
}

/// The cost basis of closing only part of `legs` (symbol, signed qty), for the popup's quantity: one per whole
/// quantity 1..=`units`, the last being `basis`. None when it is the same share of `basis` for every quantity
/// (stocks, and anything outside a cost group), or for more quantities than a popup needs to carry.
pub(super) fn partial_bases(a: &crate::analysis::Analysis, legs: &[(String, f64)], basis: f64, units: f64) -> Option<Value> {
    if !(2.0..=500.0).contains(&units) || units.fract() != 0.0 || legs.iter().any(|x| crate::occ::parse_occ(&x.0).is_none()) {
        return None;
    }
    let of = |q: f64| a.close_basis(&legs.iter().map(|x| (x.0.clone(), x.1 * q / units)).collect::<Vec<_>>());
    let all = of(units);
    Some((1..=units as i64).map(|q| jr(basis - all + of(q as f64), 2)).collect())
}

/// What the change-price popup needs to close `legs` (symbol, signed qty) at a chosen profit against
/// `basis`: the open limit order that closes exactly these legs (to change it), or a new closing order
/// ("new:<key>", legs reversed). Also, for an existing order, the P&L if it fills and its net price.
pub fn closer(a: &crate::analysis::Analysis, legs: &[(String, f64)], basis: f64, value: f64, orders: &[O::PendingOrder], key: &str) -> (String, String, Option<(f64, f64)>) {
    let und = crate::occ::underlying_of(&legs[0].0);
    let leg_txt = legs.iter().map(|x| format!("{}{} {}", if x.1 > 0.0 { "+" } else { "" }, util::g(x.1), super::leg(&x.0))).collect::<Vec<_>>().join(", ");
    let exact = orders.iter().find(|o| {
        o.order_type == "limit"
            && o.legs.len() == legs.len()
            && o.legs.iter().all(|l| legs.iter().any(|x| x.0 == l.symbol && (l.ratio * o.units + x.1).abs() < 1e-9))
    });
    let mut refs = json!({"basis": jr(basis, 2), "label": format!("{} close · {}", und, leg_txt)});
    if !value.is_nan() {
        refs["target"] = jr(value - basis, 2);
    }
    let units = exact.map(|o| o.units).unwrap_or_else(|| legs.iter().map(|x| x.1.abs().round() as u64).fold(0, gcd).max(1) as f64);
    if let Some(b) = partial_bases(a, legs, basis, units) {
        refs["bases"] = b;
    }
    let fill = exact.and_then(|o| o.net.map(|n| (-n * o.units * 100.0 - basis, n)));
    let id = match exact {
        Some(o) => {
            refs["scale"] = jf(o.units * 100.0);
            o.id.clone()
        }
        None => {
            // open orders that already close some of these legs: Alpaca may refuse a second one
            let overlap: Vec<String> = orders
                .iter()
                .filter(|o| o.legs.iter().any(|l| legs.iter().any(|x| x.0 == l.symbol && (l.ratio > 0.0) != (x.1 > 0.0))))
                .map(|o| format!("{} at {}", o.legs_label(), o.net.map(|n| format!("${:.2} {}", n.abs(), if n < 0.0 { "credit" } else { "debit" })).unwrap_or_else(|| "market".into())))
                .collect();
            if !overlap.is_empty() {
                refs["overlap"] = json!(overlap.join("; "));
            }
            let q = units;
            refs["scale"] = jf(q * 100.0);
            refs["new"] = json!({"qty": q, "legs": legs.iter().map(|x| json!({
                "symbol": x.0, "side": if x.1 > 0.0 { "sell" } else { "buy" },
                "position_intent": if x.1 > 0.0 { "sell_to_close" } else { "buy_to_close" },
                "ratio_qty": (x.1.abs() / q).round()})).collect::<Vec<_>>()});
            let k: String = key.chars().filter(|c| c.is_ascii_digit()).take(9).collect();
            format!("new:{}", if k.is_empty() { "0".into() } else { k })
        }
    };
    (id, refs.to_string(), fill)
}

/// The P&L if filled cell of an open roll order for legs `l` (see `roll_order_of`): "roll at" its limit, opening the order popup
fn roll_cell(l: &[(String, f64)], orders: &[O::PendingOrder]) -> Option<Cell> {
    let held: BTreeMap<String, f64> = l.iter().cloned().collect();
    roll_order_of(&held, orders).map(|o| super::orders::order_cell(o, format!("roll at {}", super::orders::px(o.net, o.net_is_estimate)), None))
}

/// A payoff chart's legend entry for an open roll order for legs `l`, with the order's id: no line (what closing them makes isn't known before the
/// fill), its limit and what it opens; over `xs`, so the unified hover lists it
fn roll_line(l: &[(String, f64)], orders: &[O::PendingOrder], what: &str, xs: &[f64]) -> Option<(String, Value)> {
    let held: BTreeMap<String, f64> = l.iter().cloned().collect();
    let o = roll_order_of(&held, orders)?;
    let opens = o.legs.iter().filter(|x| x.intent == "open").map(|x| format!("{}{} {}", if x.ratio > 0.0 { "+" } else { "−" }, util::g((x.ratio * o.units).abs()), super::leg(&x.symbol))).collect::<Vec<_>>().join(", ");
    let what = if what.is_empty() { String::new() } else { format!(" ({})", what) };
    Some((o.id.clone(), json!({"kind": "close", "name": format!("Roll order{} at {}: closes these legs and opens {}", what, super::orders::px(o.net, o.net_is_estimate), opens),
        "y": xs.iter().map(|_| Value::Null).collect::<Vec<_>>(), "tag": "roll order"})))
}

/// An open limit roll order for held legs `held` (symbol -> contracts, signed): it closes every one of them in full and
/// opens other contracts.
fn roll_order_of<'o>(held: &BTreeMap<String, f64>, orders: &'o [O::PendingOrder]) -> Option<&'o O::PendingOrder> {
    let held: Vec<(&String, f64)> = held.iter().filter(|(_, q)| q.abs() > 1e-9).map(|(s, q)| (s, *q)).collect();
    if held.is_empty() {
        return None;
    }
    orders.iter().find(|o| {
        o.order_type == "limit"
            && o.legs.iter().any(|l| l.intent == "open")
            && held.iter().all(|(s, q)| o.legs.iter().any(|l| &l.symbol == *s && l.intent == "close" && (l.ratio * o.units + q).abs() < 1e-9))
            && o.legs.iter().all(|l| l.intent == "open" || held.iter().any(|(s, _)| *s == &l.symbol))
    })
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// A held position's price at the natural: what closing it gets now (a long sells at the bid, a short buys at
/// the ask), from the option or stock quote. NaN without a two-sided quote.
pub(super) fn natural_px(a: &crate::analysis::Analysis, sym: &str, qty: f64) -> f64 {
    let q = latest_quote(a, sym);
    let side = |k: &str| q.and_then(|q| crate::jv::f(q, k)).filter(|x| *x > 0.0);
    match (side("bp"), side("ap")) {
        (Some(bp), Some(ap)) if ap >= bp => if qty > 0.0 { bp } else { ap },
        _ => f64::NAN,
    }
}

/// The latest quote of an option contract or a stock.
fn latest_quote<'b>(a: &'b crate::analysis::Analysis, sym: &str) -> Option<&'b Value> {
    let snap = if crate::occ::parse_occ(sym).is_some() {
        a.bundle.option_snapshots.get(sym)
    } else {
        let s = &a.bundle.stock_snapshots;
        s.get("default").filter(|v| v.is_object()).or_else(|| s.get("")).and_then(|b| b.get(sym))
    };
    snap.and_then(|s| s.get("latestQuote"))
}

/// A P&L at natural cell, its tooltip listing each leg's quote (bid and ask with their sizes, and the quote's
/// time): the natural adds up separate leg quotes, which isn't a price for the whole order. `legs` are option
/// symbols (or `STOCK` for shares of `und`) with signed quantities.
pub(super) fn natural_cell(a: &crate::analysis::Analysis, und: &str, legs: &[(String, f64)], v: f64, now: &util::Ts) -> Cell {
    if v.is_nan() {
        return Cell::N;
    }
    let today = util::ny_date(now);
    let mut held: IndexMap<&str, f64> = IndexMap::new();
    for (s, q) in legs {
        *held.entry(s.as_str()).or_insert(0.0) += q;
    }
    let mut rows = vec![json!(["Leg", "Bid", "Ask", "Quote time"])];
    for (s, q) in held.iter().filter(|(_, q)| q.abs() > 1e-9) {
        let stock = *s == crate::interpret::STOCK;
        let sym = if stock { und } else { *s };
        let name = if stock { format!("{} sh", und) } else { crate::analysis::leg_label(s) };
        let quote = latest_quote(a, sym);
        let side = |p: &str, z: &str| match quote.and_then(|x| crate::jv::f(x, p)).filter(|x| *x > 0.0) {
            Some(px) => format!("${:.2}{}", px, quote.and_then(|x| crate::jv::f(x, z)).map(|n| format!(" ×{}", util::g(n))).unwrap_or_default()),
            None => "none".into(),
        };
        let at = quote.and_then(|x| crate::reprice::ts(&crate::jv::s(x, "t"))).map(|t| {
            let l = util::to_ny(&t);
            let day = if l.date() == today { String::new() } else { format!("{} ", l.format("%a %m/%d")) };
            format!("{}{} ET", day, l.format("%-I:%M:%S %p"))
        });
        rows.push(json!([format!("{}{} {}", if *q > 0.0 { "+" } else { "" }, util::g(*q), name), side("bp", "bs"), side("ap", "as"), at.unwrap_or_else(|| "–".into())]));
    }
    Cell::FTip(v, "Each leg at its own latest quote (longs at the bid, shorts at the ask). Separate quotes, possibly from different moments: not a price for the whole order, which fills only when the whole position trades at its limit.".into(), Value::Array(rows).to_string())
}

/// What a group's units (option contracts and shares of `und`) are worth closed at the natural.
fn natural_units(a: &crate::analysis::Analysis, und: &str, units: &[crate::interpret::Unit]) -> f64 {
    units
        .iter()
        .map(|u| if u.symbol == crate::interpret::STOCK { u.qty * natural_px(a, und, u.qty) } else { u.qty * natural_px(a, &u.symbol, u.qty) * 100.0 })
        .sum()
}

/// What a group's units are worth at their model prices (``Report::model_prices``); NaN when one has none.
fn model_units(models: &HashMap<String, f64>, und: &str, units: &[crate::interpret::Unit]) -> f64 {
    units
        .iter()
        .map(|u| if u.symbol == crate::interpret::STOCK { u.qty * models.get(und).copied().unwrap_or(f64::NAN) } else { u.qty * models.get(&u.symbol).copied().unwrap_or(f64::NAN) * 100.0 })
        .sum()
}

/// A P&L at model cell: – when a contract has no model value.
fn model_cell(v: f64) -> Cell {
    if v.is_finite() { Cell::F(v) } else { Cell::N }
}

/// The option symbols a strategy (cost group) still holds.
fn a_ledger_syms(a: &crate::analysis::Analysis, cid: usize) -> Vec<&str> {
    a.ledger.open_lots.iter().filter(|(_, l)| l.iter().any(|x| x.combo_id == Some(cid))).map(|(s, _)| s.as_str()).collect()
}

/// A payoff chart's legs (``super::strikes_of``) of a group of units: each contract's quantity
fn strikes_of_units(units: &[crate::interpret::Unit]) -> Value {
    let legs: Vec<(String, f64)> = units.iter().filter(|u| u.symbol != crate::interpret::STOCK).map(|u| (u.symbol.clone(), u.qty)).collect();
    super::strikes_of(&legs)
}

/// Where the value curve `now` (across `xs`) crosses a closing order's P&L `pnl`: roughly where the order would fill
/// now, as payoff.js's ``points``; None when it doesn't.
fn fills_here(xs: &[f64], now: &[f64], pnl: f64, und: &str, price: &str) -> Option<Value> {
    let mut cx = Vec::new();
    if xs.len() == now.len() {
        for k in 1..xs.len() {
            let (a0, a1) = (now[k - 1] - pnl, now[k] - pnl);
            if a0.is_finite() && a1.is_finite() && (a0 == 0.0 || (a0 < 0.0) != (a1 < 0.0)) {
                cx.push(xs[k - 1] + (xs[k] - xs[k - 1]) * if a1 != a0 { -a0 / (a1 - a0) } else { 0.0 });
            }
        }
    }
    (!cx.is_empty()).then(|| json!({"name": "Fills about here today (est.)", "x": cx.iter().map(|v| jr(*v, 2)).collect::<Vec<_>>(),
        "y": cx.iter().map(|_| jr(pnl, 2)).collect::<Vec<_>>(), "hover": format!("{} at %{{x:$,.2f}}: closing order at {} fills (est.)", und, price)}))
}
