//! Behaviour tests (ported from the Python suite) plus a smoke test over every fixture bundle.

use std::collections::BTreeMap;
use std::fs;

use alpaca_engine::ledger::{allocate_fees, build_ledger, normalize, Ledger};
use alpaca_engine::util::{date_ymd, parse_ts};
use serde_json::{json, Value};

fn fill(t: &str, sym: &str, side: &str, qty: f64, px: f64, oid: Option<&str>) -> Value {
    json!({"activity_type": "FILL", "transaction_time": t, "symbol": sym, "side": side, "qty": qty.to_string(), "price": px.to_string(), "order_id": oid})
}

fn ledger_of(acts: Vec<Value>) -> Ledger {
    let mut evs = normalize(&acts);
    allocate_fees(&mut evs, &BTreeMap::new());
    build_ledger(evs, 120.0)
}

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6 * b.abs().max(1.0)
}

#[test]
fn fifo_partial_and_flip() {
    let l = ledger_of(vec![
        fill("2026-01-05T15:00:00Z", "XYZ", "buy", 10.0, 10.0, None),
        fill("2026-01-06T15:00:00Z", "XYZ", "buy", 10.0, 12.0, None),
        fill("2026-01-07T15:00:00Z", "XYZ", "sell", 15.0, 13.0, None),
    ]);
    let pnl: Vec<f64> = l.closed.iter().map(|c| c.pnl()).collect();
    assert!(approx(pnl[0], 30.0) && approx(pnl[1], 5.0));
    let lot = &l.open_lots["XYZ"][0];
    assert!(approx(lot.qty, 5.0) && approx(lot.price, 12.0));
}

#[test]
fn fees_fold_into_effective_price() {
    let l = ledger_of(vec![
        fill("2026-01-05T15:00:00Z", "ABC260116C00010000", "buy", 2.0, 1.0, Some("o1")),
        fill("2026-01-06T15:00:00Z", "ABC260116C00010000", "sell", 2.0, 1.5, Some("o2")),
        json!({"activity_type": "FEE", "activity_sub_type": "OCC", "order_id": "o1", "date": "2026-01-05", "net_amount": "-0.06"}),
        json!({"activity_type": "FEE", "activity_sub_type": "TAF", "date": "2026-01-06", "net_amount": "-0.02"}),
    ]);
    assert_eq!(l.closed.len(), 1);
    let c = &l.closed[0];
    assert!(approx(c.open_price, 1.0003));
    assert!(approx(c.close_price, 1.4999));
    assert!(approx(c.pnl(), 100.0 - 0.08));
}

#[test]
fn expiration_assignment_and_covered_call() {
    let l = ledger_of(vec![
        fill("2026-08-03T14:00:00Z", "RXT", "buy", 100.0, 4.5, None),
        fill("2026-08-03T15:00:00Z", "RXT260807C00004000", "sell", 1.0, 0.75, None),
        json!({"activity_type": "OPASN", "date": "2026-08-07", "symbol": "RXT260807C00004000", "qty": "1", "net_amount": "0"}),
        json!({"activity_type": "OPTRD", "date": "2026-08-07", "symbol": "RXT", "qty": "-100", "price": "4", "net_amount": "400"}),
    ]);
    assert_eq!(l.combos[0].strategy, "Covered call");
    let opt = l.closed.iter().find(|c| c.is_option).unwrap();
    assert_eq!(opt.close_kind, "assigned");
    assert!(approx(opt.pnl(), 75.0));
    let stk = l.closed.iter().find(|c| !c.is_option).unwrap();
    assert!(approx(stk.pnl(), -50.0));
    assert!(l.open_lots.is_empty());
}

#[test]
fn reverse_split_preserves_basis() {
    let l = ledger_of(vec![
        fill("2026-07-24T15:00:00Z", "GPUS", "buy", 1000.0, 0.124, None),
        json!({"activity_type": "SPLIT", "date": "2026-08-25", "created_at": "2026-08-25T05:59:00Z", "symbol": "GPUS", "qty": "-1000", "corporate_action_id": "x"}),
        json!({"activity_type": "SPLIT", "date": "2026-08-25", "created_at": "2026-08-25T06:07:00Z", "symbol": "GPUS", "qty": "200", "corporate_action_id": "x"}),
    ]);
    let lot = &l.open_lots["GPUS"][0];
    assert!(approx(lot.qty, 200.0) && approx(lot.price * lot.qty, 124.0));
}

#[test]
fn strategy_classification() {
    let cases: Vec<(Vec<(&str, &str)>, &str)> = vec![
        (vec![("X260116C00100000", "buy"), ("X260116C00105000", "sell")], "Bull call spread"),
        (vec![("X260116P00100000", "buy"), ("X260116P00095000", "sell")], "Bear put spread"),
        (vec![("X260116P00100000", "sell"), ("X260116P00095000", "buy")], "Bull put spread"),
        (vec![("X260116C00100000", "buy"), ("X260116P00100000", "buy")], "Long straddle"),
        (vec![("X260116C00110000", "sell"), ("X260116C00115000", "buy"), ("X260116P00090000", "sell"), ("X260116P00085000", "buy")], "Iron condor"),
        (vec![("X260116C00100000", "sell"), ("X260220C00100000", "buy")], "Calendar spread"),
    ];
    for (legs, want) in cases {
        let l = ledger_of(legs.iter().map(|(s, side)| fill("2026-01-05T15:00:00Z", s, side, 1.0, 1.0, None)).collect());
        assert_eq!(l.combos.iter().map(|c| c.strategy.as_str()).collect::<Vec<_>>(), vec![want]);
    }
}

#[test]
fn roll_detected_regardless_of_leg_order() {
    let l = ledger_of(vec![
        fill("2026-01-05T15:00:00Z", "X260116C00100000", "buy", 1.0, 2.0, None),
        fill("2026-01-09T15:00:00Z", "X260123C00100000", "buy", 1.0, 2.5, None),
        fill("2026-01-09T15:00:00Z", "X260116C00100000", "sell", 1.0, 1.0, None),
    ]);
    assert_eq!(l.combo(2).rolled_from, Some(1));
    assert_eq!(l.combo(1).rolled_to, Some(2));
}

#[test]
fn partial_fills_count_as_one_trade() {
    let l = ledger_of(vec![
        fill("2026-01-05T15:00:00Z", "XYZ", "buy", 89.0, 1.70, Some("o1")),
        fill("2026-01-05T15:00:01Z", "XYZ", "buy", 1.0, 1.70, Some("o1")),
        fill("2026-01-05T15:00:03Z", "XYZ", "buy", 10.0, 1.71, Some("o1")),
        fill("2026-01-06T15:00:00Z", "XYZ", "sell", 100.0, 2.0, Some("o2")),
    ]);
    let t = l.closed_df();
    assert_eq!(t.len(), 1);
    assert!(approx(t[0].qty, 100.0));
}

#[test]
fn time_weighted_return_ignores_deposits() {
    use alpaca_engine::metrics::{add_returns, EqFrame};
    let mut f = EqFrame {
        dates: (5..=8).map(|d| date_ymd(2026, 1, d)).collect(),
        equity: vec![1000.0, 1100.0, 2100.0, 2310.0],
        flow: vec![1000.0, 0.0, 1000.0, 0.0],
        ..Default::default()
    };
    add_returns(&mut f);
    assert!(approx(*f.twr.last().unwrap(), 1.1 * 1.0 * 1.1));
    assert!(approx(*f.cum_pnl.last().unwrap(), 310.0));
}

/// Every fixture (bundles from the Python test-suite) builds both reports without panicking.
#[test]
fn fixtures_build() {
    let now = parse_ts("2026-11-23T15:00:00Z").unwrap();
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
    let mut n = 0;
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.extension().map(|x| x != "json").unwrap_or(true) {
            continue;
        }
        let b = fs::read_to_string(&p).unwrap();
        let o = fs::read_to_string(p.with_extension("opts")).unwrap_or_else(|_| "{}".into());
        let out = alpaca_engine::build_reports(&b, &o, now, 0).unwrap_or_else(|e| panic!("{}: {}", p.display(), e));
        let v: Value = serde_json::from_str(&out).unwrap();
        for view in ["full", "share"] {
            let html = v[view].as_str().unwrap();
            assert!(html.contains("const FIGS = {"), "{}", p.display());
            assert!(!html.contains(">NaN<") && !html.contains("$nan"), "{}: NaN in {}", p.display(), view);
        }
        let share = v["share"].as_str().unwrap();
        assert!(!share.contains("id=\"orders\""), "{}: orders tab in shared view", p.display());
        n += 1;
    }
    assert!(n >= 10);
}

/// A butterfly is 1:2:1; one short, one long and one short put at three strikes is not (it's a put spread
/// with a naked put).
#[test]
fn butterfly_needs_one_two_one() {
    use alpaca_engine::ledger::{classify, Combo};
    let c = |legs: &[(&str, f64)]| classify(&Combo::bare(legs.iter().map(|(s, q)| (s.to_string(), *q)).collect()));
    assert_ne!(c(&[("ANT261204P00074000", -1.0), ("ANT261204P00076500", 1.0), ("ANT261204P00082500", -1.0)]), "Short butterfly");
    assert_eq!(c(&[("SPCX261209P00142000", -1.0), ("SPCX261209P00145000", 2.0), ("SPCX261209P00148000", -1.0)]), "Short butterfly");
    assert_eq!(c(&[("SPCX261209P00142000", 1.0), ("SPCX261209P00145000", -2.0), ("SPCX261209P00149000", 1.0)]), "Long butterfly");
}

/// A strategy with one leg closed shows what's still held: ANT bear put spread −82.5P/+83P after the
/// 82.5P is bought back is a long 83P, carrying the cash taken so far ($27 debit + $43 to buy back).
#[test]
fn partly_closed_strategy_shows_legs_still_held() {
    let acts = vec![
        json!({"activity_type": "CSD", "date": "2026-11-02", "net_amount": "10000"}),
        fill("2026-11-25T17:34:30Z", "ANT261204P00082500", "sell", 1.0, 4.90, Some("a")),
        fill("2026-11-25T17:34:30Z", "ANT261204P00083000", "buy", 1.0, 5.17, Some("b")),
        fill("2026-11-30T17:10:43Z", "ANT261204P00082500", "buy", 1.0, 0.43, Some("c")),
    ];
    let b = json!({"activities": acts, "positions": [{"symbol": "ANT261204P00083000", "asset_class": "us_option", "qty": "1",
                   "avg_entry_price": "5.17", "current_price": "0.5", "market_value": "50", "cost_basis": "517"}]});
    let bundle = alpaca_engine::bundle_from_json(&b);
    let a = alpaca_engine::analysis::run(bundle, &[], 120.0, None, 0.0);
    let open: Vec<_> = a.combos.iter().filter(|r| r.is_open).collect();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].strategy, "Long put");
    assert!(open[0].legs.contains("83P") && !open[0].legs.contains("82.5P"), "{}", open[0].legs);
    assert!(approx(open[0].max_risk, 70.0), "{}", open[0].max_risk);
}

#[test]
fn close_basis_counts_the_whole_fill_group() {
    // a put spread with its short leg bought back: closing the long put is measured against the cash still in
    // the spread, not the long put's own $517
    let acts = vec![
        json!({"activity_type": "CSD", "date": "2026-11-02", "net_amount": "10000"}),
        fill("2026-11-25T17:34:30Z", "ANT261204P00082500", "sell", 1.0, 4.90, Some("a")),
        fill("2026-11-25T17:34:30Z", "ANT261204P00083000", "buy", 1.0, 5.17, Some("b")),
        fill("2026-11-30T17:10:43Z", "ANT261204P00082500", "buy", 1.0, 0.43, Some("c")),
    ];
    let b = json!({"activities": acts, "positions": [{"symbol": "ANT261204P00083000", "asset_class": "us_option", "qty": "1",
                   "avg_entry_price": "5.17", "current_price": "0.5", "market_value": "50", "cost_basis": "517"}]});
    let a = alpaca_engine::analysis::run(alpaca_engine::bundle_from_json(&b), &[], 120.0, None, 0.0);
    let basis = a.close_basis(&[("ANT261204P00083000".into(), 1.0)]);
    assert!(approx(basis, 70.0), "{}", basis);
    assert!(approx(a.held_cost("ANT261204P00083000"), 70.0), "{}", a.held_cost("ANT261204P00083000"));

    // a butterfly, closing one wing: group cash in, less today's value of the legs that stay open
    let pos = |s: &str, q: f64, avg: f64, px: f64| json!({"symbol": s, "asset_class": "us_option", "qty": q.to_string(), "avg_entry_price": avg.to_string(),
        "current_price": px.to_string(), "market_value": (q * px * 100.0).to_string(), "cost_basis": (q * avg * 100.0).to_string()});
    let acts = vec![
        json!({"activity_type": "CSD", "date": "2026-11-02", "net_amount": "10000"}),
        fill("2026-11-25T15:00:00Z", "ANT261218C00080000", "buy", 1.0, 5.0, Some("a")),
        fill("2026-11-25T15:00:00Z", "ANT261218C00085000", "sell", 2.0, 3.0, Some("b")),
        fill("2026-11-25T15:00:00Z", "ANT261218C00090000", "buy", 1.0, 2.0, Some("c")),
    ];
    let b = json!({"activities": acts, "positions": [pos("ANT261218C00080000", 1.0, 5.0, 6.0), pos("ANT261218C00085000", -2.0, 3.0, 3.5), pos("ANT261218C00090000", 1.0, 2.0, 1.0)]});
    let a = alpaca_engine::analysis::run(alpaca_engine::bundle_from_json(&b), &[], 120.0, None, 0.0);
    let wing = a.close_basis(&[("ANT261218C00090000".into(), 1.0)]);
    assert!(approx(wing, 200.0), "{}", wing); // $100 in, the rest of the fly worth −$100 now
    let all = a.close_basis(&[("ANT261218C00080000".into(), 1.0), ("ANT261218C00085000".into(), -2.0), ("ANT261218C00090000".into(), 1.0)]);
    assert!(approx(all, 100.0), "{}", all);
    let held: f64 = ["ANT261218C00080000", "ANT261218C00085000", "ANT261218C00090000"].iter().map(|s| a.held_cost(s)).sum();
    assert!(approx(held, 100.0), "{}", held);
}

#[test]
fn strategies_follow_orders_not_timing() {
    let l = ledger_of(vec![
        // three separate single-leg orders seconds apart: three strategies
        fill("2026-01-05T15:00:00Z", "ABC260116P00050000", "buy", 1.0, 1.0, Some("s1")),
        fill("2026-01-05T15:00:20Z", "ABC260123P00048000", "buy", 1.0, 1.5, Some("s2")),
        fill("2026-01-05T15:01:30Z", "ABC260116C00049000", "buy", 1.0, 0.8, Some("s3")),
        // one multi-leg order: its legs fill at the same instant, each under its own leg order id
        fill("2026-01-05T15:02:00Z", "ABC260130C00055000", "buy", 1.0, 0.6, Some("m1a")),
        fill("2026-01-05T15:02:00Z", "ABC260130C00057000", "sell", 1.0, 0.3, Some("m1b")),
        // a later partial fill of the first order joins its strategy
        fill("2026-01-05T15:03:00Z", "ABC260116P00050000", "buy", 1.0, 1.1, Some("s1")),
    ]);
    assert_eq!(l.combos.len(), 4);
    assert_eq!(l.combos[0].legs.len(), 1);
    assert!(approx(l.combos[0].legs["ABC260116P00050000"], 2.0));
    assert_eq!(l.combos[1].legs.len(), 1);
    assert_eq!(l.combos[2].legs.len(), 1);
    assert_eq!(l.combos[3].legs.len(), 2);
}

/// An open option position is valued at the price the Pricing setting picks (`value_at`), else at the quote mid.
#[test]
fn open_option_valued_at_pricing_price() {
    let acts = vec![
        json!({"activity_type": "CSD", "date": "2026-11-02", "net_amount": "10000"}),
        fill("2026-11-20T15:00:00Z", "XYZ261218P00095000", "buy", 1.0, 2.00, Some("a")),
    ];
    let b = json!({"activities": acts,
                   "positions": [{"symbol": "XYZ261218P00095000", "asset_class": "us_option", "qty": "1", "avg_entry_price": "2.00",
                                  "current_price": "1.00", "market_value": "100", "cost_basis": "200"}],
                   "option_snapshots": {"XYZ261218P00095000": {"latestQuote": {"bp": 1.0, "ap": 3.0}}}});
    let a = alpaca_engine::analysis::run(alpaca_engine::bundle_from_json(&b), &[], 120.0, None, 0.0);
    assert!(approx(a.unrealized(), 0.0), "{}", a.unrealized());
    let mut bundle = alpaca_engine::bundle_from_json(&b);
    bundle.value_at.insert("XYZ261218P00095000".into(), 1.5);
    let a = alpaca_engine::analysis::run(bundle, &[], 120.0, None, 0.0);
    assert!(approx(a.unrealized(), -50.0), "{}", a.unrealized());
    assert!(approx(a.combos.iter().find(|r| r.is_open).unwrap().unrealized_pnl, -50.0));
}

#[test]
fn peak_capital_is_net_cash_paid() {
    use alpaca_engine::analysis::peak_capital;
    // a debit put spread: 2.00 paid, 1.20 received, so 0.80 x 100 at risk
    let l = ledger_of(vec![
        fill("2025-01-06T15:00:00Z", "XYZ250117P00050000", "buy", 1.0, 2.0, Some("a")),
        fill("2025-01-06T15:00:00Z", "XYZ250117P00045000", "sell", 1.0, 1.2, Some("a")),
    ]);
    assert!(approx(peak_capital(&l, None)["XYZ"], 80.0));
    // a credit call spread: a net credit counts as nothing paid
    let l = ledger_of(vec![
        fill("2025-01-06T15:00:00Z", "XYZ250117C00050000", "sell", 1.0, 2.5, Some("a")),
        fill("2025-01-06T15:00:00Z", "XYZ250117C00055000", "buy", 1.0, 1.0, Some("a")),
    ]);
    assert!(approx(peak_capital(&l, None).get("XYZ").copied().unwrap_or(0.0), 0.0));
    // a covered call opened at once: share cost less the premium
    let l = ledger_of(vec![
        fill("2025-01-06T15:00:00Z", "XYZ", "buy", 100.0, 40.0, Some("a")),
        fill("2025-01-06T15:00:00Z", "XYZ250117C00045000", "sell", 1.0, 1.0, Some("b")),
    ]);
    assert!(approx(peak_capital(&l, None)["XYZ"], 3900.0));
    // shares bought and sold in the same instant never count as held at once
    let l = ledger_of(vec![
        fill("2025-01-06T15:00:00Z", "XYZ", "buy", 10.0, 40.0, Some("a")),
        fill("2025-01-07T15:00:00Z", "XYZ", "buy", 10.0, 41.0, Some("b")),
        fill("2025-01-07T15:00:00Z", "XYZ", "sell", 20.0, 41.0, Some("c")),
    ]);
    assert!(approx(peak_capital(&l, None)["XYZ"], 400.0));
}

#[test]
fn ignored_symbols_and_trades_never_happened() {
    use alpaca_engine::analysis::{run, Ignore};
    let acts = vec![
        json!({"activity_type": "CSD", "date": "2025-01-02", "net_amount": "10000"}),
        fill("2025-01-06T15:00:00Z", "XYZ", "buy", 10.0, 40.0, Some("a")),
        fill("2025-01-07T15:00:00Z", "XYZ", "sell", 4.0, 42.0, Some("b")),
        fill("2025-01-08T15:00:00Z", "XYZ", "sell", 6.0, 39.0, Some("c")),
        fill("2025-01-06T15:00:00Z", "ABC250117C00050000", "buy", 1.0, 2.0, Some("d")),
        fill("2025-01-08T15:00:00Z", "ABC250117C00050000", "sell", 1.0, 3.0, Some("e")),
    ];
    let b = json!({"activities": acts});
    let all = run(alpaca_engine::bundle_from_json(&b), &[], 120.0, None, 0.0);
    assert_eq!(all.trades.len(), 3);
    // the whole underlying: its option contracts go too
    let mut bd = alpaca_engine::bundle_from_json(&b);
    bd.ignore = Ignore { symbols: ["ABC".to_string()].into(), ..Default::default() };
    let a = run(bd, &[], 120.0, None, 0.0);
    assert!(a.trades.iter().all(|t| t.underlying == "XYZ") && a.trades.len() == 2);
    // one closed trade: the other one from the same buy stays, at its own quantity and P&L
    let key = all.trades.iter().find(|t| t.symbol == "XYZ" && approx(t.qty, 4.0)).unwrap().key.clone();
    let mut bd = alpaca_engine::bundle_from_json(&b);
    bd.ignore = Ignore { trades: [key].into(), ..Default::default() };
    let a = run(bd, &[], 120.0, None, 0.0);
    let x: Vec<_> = a.trades.iter().filter(|t| t.symbol == "XYZ").collect();
    assert_eq!(x.len(), 1);
    assert!(approx(x[0].qty, 6.0) && approx(x[0].pnl, -6.0), "{} {}", x[0].qty, x[0].pnl);
    assert!(a.ledger.open_lots.is_empty());
}

#[test]
fn ignored_fills_never_happened() {
    use alpaca_engine::analysis::{run, Ignore};
    let mut sell = fill("2025-01-07T15:00:00Z", "XYZ", "sell", 4.0, 42.0, Some("b"));
    sell["id"] = json!("act-2");
    let acts = vec![
        json!({"activity_type": "CSD", "date": "2025-01-02", "net_amount": "10000"}),
        fill("2025-01-06T15:00:00Z", "XYZ", "buy", 10.0, 40.0, Some("a")),
        sell,
    ];
    let b = json!({"activities": acts});
    let mut bd = alpaca_engine::bundle_from_json(&b);
    bd.ignore = Ignore { fills: ["act-2".to_string()].into(), ..Default::default() };
    let a = run(bd, &[], 120.0, None, 0.0);
    // the sell is gone: no closed trade, and all ten shares are still open
    assert!(a.trades.is_empty());
    assert!(approx(a.ledger.open_lots.values().flatten().map(|l| l.qty).sum::<f64>(), 10.0));
}

#[test]
fn ignored_share_delivery_never_happened() {
    use alpaca_engine::analysis::{run, Ignore};
    let acts = vec![
        json!({"activity_type": "CSD", "date": "2025-01-02", "net_amount": "10000"}),
        json!({"activity_type": "OPTRD", "date": "2025-01-06", "symbol": "XYZ", "qty": "100", "price": "40", "net_amount": "-4000", "id": "act-1"}),
        fill("2025-01-07T15:00:00Z", "XYZ", "buy", 5.0, 41.0, Some("a")),
    ];
    let b = json!({"activities": acts});
    let mut bd = alpaca_engine::bundle_from_json(&b);
    bd.ignore = Ignore { fills: ["act-1".to_string()].into(), ..Default::default() };
    let a = run(bd, &[], 120.0, None, 0.0);
    // the delivery of 100 shares is gone: only the 5 bought are held
    assert!(approx(a.ledger.open_lots.values().flatten().map(|l| l.qty).sum::<f64>(), 5.0));
}
