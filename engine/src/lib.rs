//! Analysis engine for the Alpaca trade-history web app.
//!
//! JavaScript fetches the account data, hands it over as one JSON document shaped like an on-disk
//! bundle, and gets back both the full and the shareable report HTML (see ``build_reports``).

pub mod analysis;
pub mod backtest;
pub mod factors;
pub mod fairvalue;
pub mod forecast;
pub mod fillodds;
pub mod fullypaid;
pub mod glossary;
pub mod hours;
pub mod interpret;
pub mod jv;
pub mod kalman;
pub mod ledger;
pub mod metrics;
pub mod occ;
pub mod optmath;
pub mod orders;
pub mod pricing;
pub mod reinvest;
pub mod reprice;
pub mod report;
pub mod share;
pub mod stockmodel;
pub mod util;

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use chrono::{Duration, NaiveDate};
use serde_json::{json, Value};

use analysis::Bundle;

pub fn bundle_from_json(d: &Value) -> Bundle {
    let arr = |k: &str| jv::arr(d.get(k)).to_vec();
    let obj_or_empty = |k: &str| match d.get(k) {
        Some(Value::Object(o)) => Value::Object(o.clone()),
        _ => Value::Object(Default::default()),
    };
    let opt = |k: &str| match d.get(k) {
        Some(Value::Null) | None => None,
        Some(v) => Some(v.clone()),
    };
    let mut prices = indexmap::IndexMap::new();
    if let Some(Value::Object(o)) = d.get("prices") {
        for (k, v) in o {
            if let Some(x) = jv::float_of(v) {
                prices.insert(k.clone(), x);
            }
        }
    }
    Bundle {
        activities: arr("activities"),
        portfolio_history: opt("portfolio_history"),
        positions: arr("positions"),
        account: opt("account"),
        bars: obj_or_empty("bars"),
        raw_bars: opt("raw_bars").unwrap_or(Value::Null),
        option_bars: obj_or_empty("option_bars"),
        intraday: obj_or_empty("intraday"),
        trend_bars: obj_or_empty("trend_bars"),
        prices,
        option_snapshots: obj_or_empty("option_snapshots"),
        option_indicative: d.get("option_feed").and_then(|v| v.as_str()) == Some("indicative"),
        orders: arr("orders"),
        stock_snapshots: obj_or_empty("stock_snapshots"),
        clock: opt("clock"),
        last_trades: obj_or_empty("last_trades"),
        day_range: obj_or_empty("day_range"),
        value_at: Default::default(),
        ignore: Default::default(),
        closes_cache: Default::default(),
        mleg_parents: d.get("mleg_parents").and_then(|m| m.as_object()).map(|m| m.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect()).unwrap_or_default(),
    }
}

/// What the last call worked out from its account data, kept for the next call while that data is the same (the
/// web app keeps one engine running, so switching Pricing or redrawing does only the work that depends on it):
/// the analysis at quote mids, the one at model values (with the values it was run with), and the shareable report
/// (at mids, so the same at either Pricing; for the minute it was generated in).
struct Cache {
    key: u64,
    a: Rc<analysis::Analysis>,
    model: Option<(Vec<(String, u64)>, Rc<analysis::Analysis>)>,
    share: Option<(String, String)>,
}

thread_local! {
    static CACHE: RefCell<Option<Cache>> = const { RefCell::new(None) };
    /// The last account data as read from its JSON, by the JSON's hash: a run with the same data and other options
    /// (the Ignore popup's Apply) starts from a copy instead of reading it again.
    static BUNDLE: RefCell<Option<(u64, analysis::Bundle)>> = const { RefCell::new(None) };
}

/// ``now``: the current instant; ``tz_offset_min``: the viewer's offset from UTC in minutes (east
/// positive) for the "generated" stamp.
pub fn build_reports(bundle_json: &str, options_json: &str, now: util::Ts, tz_offset_min: i64) -> Result<String, String> {
    let mut opts: Value = serde_json::from_str(if options_json.trim().is_empty() { "{}" } else { options_json }).map_err(|e| format!("bad options JSON: {}", e))?;
    let pricing = reprice::Pricing::parse(&jv::opt_s(&opts, "pricing").unwrap_or_default());
    // the header's Model setting, and the Kalman filters the app saved (see ``kalman``)
    // (the 3- and 5-factor models price options as the Kalman filter does, and take the stock's pace from its
    // factors, see ``factors``)
    let model_id = jv::opt_s(&opts, "model").unwrap_or_default();
    let factor_k = factors::model_k(&model_id);
    let kalman = model_id == "kalman" || factor_k.is_some();
    kalman::merge(opts.get("kf"));
    factors::load(opts.get("factors"));
    factors::set_active(factor_k);
    // the account data and every option but Pricing and Model: what the analysis depends on
    if let Some(o) = opts.as_object_mut() {
        o.remove("pricing");
        o.remove("model");
        o.remove("kf");
        o.remove("factors");
    }
    // only the report at the Pricing asked for (see ``alt`` below)
    let only = opts.get("only").and_then(|v| v.as_bool()).unwrap_or(false);
    if let Some(o) = opts.as_object_mut() {
        o.remove("only");
    }
    let key = {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        bundle_json.hash(&mut h);
        opts.to_string().hash(&mut h);
        h.finish()
    };
    let mut cache = CACHE.with(|c| c.borrow_mut().take()).filter(|c| c.key == key);
    let mut benchmarks: Vec<String> = jv::arr(opts.get("benchmarks")).iter().filter_map(|v| v.as_str().map(String::from)).collect();
    if benchmarks.is_empty() {
        benchmarks = analysis::default_benchmarks();
    }
    let window = jv::f(&opts, "combo_window").unwrap_or(120.0);
    let start = jv::opt_s(&opts, "start").and_then(|s| NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok());
    let notional = jv::f(&opts, "notional").unwrap_or(10_000.0);
    let a = match &cache {
        Some(c) => c.a.clone(),
        None => {
            let bkey = {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                bundle_json.hash(&mut h);
                h.finish()
            };
            let mut b = match BUNDLE.with(|c| c.borrow().as_ref().filter(|(k, _)| *k == bkey).map(|(_, b)| b.clone())) {
                Some(b) => b,
                None => {
                    let d: Value = serde_json::from_str(bundle_json).map_err(|e| format!("bad bundle JSON: {}", e))?;
                    let b = bundle_from_json(&d);
                    BUNDLE.with(|c| *c.borrow_mut() = Some((bkey, b.clone())));
                    b
                }
            };
            // what the reader chose to ignore (the page's Ignore popup)
            let ig = opts.get("ignore");
            let set = |k: &str| -> std::collections::HashSet<String> { jv::arr(ig.and_then(|i| i.get(k))).iter().filter_map(|v| v.as_str().map(String::from)).collect() };
            b.ignore = analysis::Ignore { symbols: set("symbols"), trades: set("trades"), fills: set("fills") };
            if b.activities.is_empty() {
                return Err("This account has no activity yet - nothing to analyze.".into());
            }
            let a = Rc::new(analysis::run(b, &benchmarks, window, start, 0.0));
            cache = Some(Cache { key, a: a.clone(), model: None, share: None });
            a
        }
    };
    let c = cache.as_mut().unwrap();
    let local = now.naive_utc() + Duration::minutes(tz_offset_min);
    let generated = local.format("%Y-%m-%d %H:%M").to_string();
    // the market state every report here reads (quotes, implied vols, the Kalman filters): the same for each of them
    // but for its Pricing, so it's worked out once
    let base_market = {
        let mut rep = report::Report::new(&a, now, generated.clone());
        rep.pricing = reprice::Pricing::Auto;
        rep.kalman = kalman;
        rep.market().cloned()
    };
    fn new_report<'x>(af: &'x analysis::Analysis, p: reprice::Pricing, now: util::Ts, generated: &str, kalman: bool, base: Option<&reprice::Market>) -> report::Report<'x> {
        let mut rep = report::Report::new(af, now, generated.to_string());
        rep.pricing = p;
        rep.kalman = kalman;
        if let Some(m) = base {
            let mut m = m.clone();
            m.pricing = p;
            rep.market = Some(m);
            rep.market_ready = true;
        }
        rep
    }
    // the full report at each Pricing (the app switches between them with no new run): open option positions at
    // quote mids, and at their model values (the analysis is run again with them, once for the same values); the
    // shareable one stays at mids. Auto is one of the two: the model while the market is closed.
    let mut render = |p: reprice::Pricing| -> (String, Option<Value>) {
        let value_at = new_report(&a, p, now, &generated, kalman, base_market.as_ref()).position_values();
        let am = if value_at.is_empty() {
            None
        } else {
            let mut sig: Vec<(String, u64)> = value_at.iter().map(|(k, v)| (k.clone(), v.to_bits())).collect();
            sig.sort();
            match &c.model {
                Some((s, m)) if *s == sig => Some(m.clone()),
                _ => {
                    let mut b = a.bundle.clone();
                    b.value_at = value_at;
                    let m = Rc::new(analysis::run(b, &benchmarks, window, start, 0.0));
                    c.model = Some((sig, m.clone()));
                    Some(m)
                }
            }
        };
        let af: &analysis::Analysis = am.as_deref().unwrap_or(&a);
        let full = new_report(af, p, now, &generated, kalman, base_market.as_ref()).to_html();
        let summary = af.stats.as_ref().map(|s| {
            json!({"equity": report::jf(s.ending_equity), "pnl": report::jf(s.pnl), "twr": report::jf(s.total_return), "max_dd": report::jf(s.max_dd), "unrealized": report::jf(af.unrealized()),
                   "start": util::iso_date(s.start), "end": util::iso_date(s.end)})
        });
        (full, summary)
    };
    // what Auto picks now: the model while the market is closed
    let auto_model = base_market.as_ref().map(|m| {
        let mut m = m.clone();
        m.pricing = reprice::Pricing::Auto;
        m.use_model()
    }).unwrap_or(false);
    let use_model = match pricing {
        reprice::Pricing::Mid => false,
        reprice::Pricing::Model => true,
        reprice::Pricing::Auto => auto_model,
    };
    let at = |m: bool| if m { reprice::Pricing::Model } else { reprice::Pricing::Mid };
    // the report at the Pricing asked for, and the other one for switching to (Auto is one of the two); with
    // ``only``, the one asked for alone (the app asks for the other with the next call, which finds the analysis kept)
    let (full, summary) = render(at(use_model));
    let alt_side = if only { None } else { Some(render(at(!use_model))) };
    let side = |m: bool| if m { "model" } else { "mid" };
    let alt = match alt_side {
        Some((alt_full, alt_summary)) => json!({"pricing": side(!use_model), "full": alt_full, "summary": alt_summary}),
        None => Value::Null,
    };
    let shared = match &c.share {
        Some((g, h)) if *g == generated => h.clone(),
        _ => {
            let sh = share::make_shareable(&a, notional);
            let h = report::Report::new(&sh, now, generated.clone()).to_html();
            c.share = Some((generated, h.clone()));
            h
        }
    };
    // what today's purchases and open orders require at today's close, for the order popup's Reg T warning
    let today = util::ny_date(&now);
    let due_today = fullypaid::by_day(&a.ledger.events, &a.bundle.positions).into_iter().find(|d| d.date == Some(today)).map(|d| d.required()).unwrap_or(0.0);
    let (open_need, _, _) = fullypaid::open_order_need(&a.bundle.orders, &a.bundle.option_snapshots, &a.open_positions, &a.bundle.positions);
    let fully_paid = json!({"due_today": report::jf(due_today), "open_need": report::jf(open_need)});
    // the option contracts held now, by the order that opened them, for the Strategy explorer's open positions
    let open_groups: Vec<Value> = a.open_groups().into_iter().map(|(id, und, legs)| json!({"id": id, "und": und,
        "legs": legs.into_iter().map(|(s, q, c)| json!({"symbol": s, "qty": q, "cost": report::jf(c)})).collect::<Vec<_>>()})).collect();
    let out = json!({"full": full, "share": shared, "summary": summary, "pricing": side(use_model), "auto": side(auto_model), "alt": alt, "warnings": a.warnings, "alerts": a.alerts, "fully_paid": fully_paid, "open_groups": open_groups, "kf": kalman::saved(&now)}).to_string();
    CACHE.with(|cc| *cc.borrow_mut() = cache);
    Ok(out)
}

// ------------------------------------------------------------------------------- wasm interface
// A tiny C-style ABI so the page needs no generated glue: JS copies two UTF-8 strings into memory
// allocated with ``aa_alloc``, calls ``aa_run`` and reads the JSON result back with ``aa_out_ptr``
// / ``aa_out_len``. A panic aborts the call; its message is kept for ``aa_panic_ptr``/``aa_panic_len``.

use std::sync::Mutex;

static OUT: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static PANIC: Mutex<Vec<u8>> = Mutex::new(Vec::new());

#[no_mangle]
pub extern "C" fn aa_alloc(n: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(n.max(1));
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// # Safety
/// ``p`` must come from ``aa_alloc(n)`` and not be freed twice.
#[no_mangle]
pub unsafe extern "C" fn aa_free(p: *mut u8, n: usize) {
    drop(Vec::from_raw_parts(p, 0, n.max(1)));
}

/// # Safety
/// The pointers must reference ``*_len`` initialized bytes allocated with ``aa_alloc``.
#[no_mangle]
pub unsafe extern "C" fn aa_run(bp: *const u8, bl: usize, op: *const u8, ol: usize, now_ms: f64, tz_offset_min: f64) -> i32 {
    std::panic::set_hook(Box::new(|info| {
        if let Ok(mut p) = PANIC.lock() {
            *p = info.to_string().into_bytes();
        }
    }));
    let b = std::str::from_utf8(std::slice::from_raw_parts(bp, bl)).unwrap_or("");
    let o = std::str::from_utf8(std::slice::from_raw_parts(op, ol)).unwrap_or("{}");
    let now = chrono::DateTime::from_timestamp_millis(now_ms as i64).unwrap_or_default();
    let (code, out) = match build_reports(b, o, now, tz_offset_min as i64) {
        Ok(s) => (0, s),
        Err(e) => (1, json!({"error": e}).to_string()),
    };
    *OUT.lock().unwrap() = out.into_bytes();
    code
}

/// The Strategy explorer's Kalman filters (see ``kalman::chain``): ``p``/``n`` hold the request JSON, the answer is
/// read back like ``aa_run``'s. Returns 0, or 1 for a bad request (the answer then holds {error}).
///
/// # Safety
/// As for ``aa_run``.
#[no_mangle]
pub unsafe extern "C" fn aa_kf(p: *const u8, n: usize) -> i32 {
    let s = std::str::from_utf8(std::slice::from_raw_parts(p, n)).unwrap_or("");
    let (code, out) = match serde_json::from_str::<Value>(s) {
        Ok(v) => (0, kalman::chain(&v).to_string()),
        Err(e) => (1, json!({"error": e.to_string()}).to_string()),
    };
    *OUT.lock().unwrap() = out.into_bytes();
    code
}

/// The Strategy explorer's "Breaking from their group" list (see ``factors::request``): the request JSON at ``p``,
/// ``n`` bytes; its answer is read back like ``aa_run``'s. Returns 0, or 1 for a bad request (the answer then holds
/// {error}).
///
/// # Safety
/// As for ``aa_run``.
#[no_mangle]
pub unsafe extern "C" fn aa_factors(p: *const u8, n: usize) -> i32 {
    let s = std::str::from_utf8(std::slice::from_raw_parts(p, n)).unwrap_or("");
    let (code, out) = match serde_json::from_str::<Value>(s) {
        Ok(v) => (0, factors::request(&v).to_string()),
        Err(e) => (1, json!({"error": e.to_string()}).to_string()),
    };
    *OUT.lock().unwrap() = out.into_bytes();
    code
}

/// The Backtesting tab: a JSON request at ``p``, ``n`` bytes, for ``backtest::forecast`` (``which`` 0) or
/// ``backtest::score`` (1); its answer (or ``{"error"}``) is read with ``aa_out_ptr``/``aa_out_len``.
///
/// # Safety
/// As for ``aa_run``.
#[no_mangle]
pub unsafe extern "C" fn aa_backtest(which: i32, p: *const u8, n: usize) -> i32 {
    let s = std::str::from_utf8(std::slice::from_raw_parts(p, n)).unwrap_or("");
    let (code, out) = match serde_json::from_str::<Value>(s) {
        Ok(v) => (0, if which == 0 { backtest::forecast(&v) } else { backtest::score(&v) }.to_string()),
        Err(e) => (1, json!({"error": e.to_string()}).to_string()),
    };
    *OUT.lock().unwrap() = out.into_bytes();
    code
}

// ------------------------------------------------------------------------------------- pricing
// The pricing core (``pricing``) for the web app's own JavaScript (the Strategy explorer and the payoff charts), so
// they price with exactly the engine's math. Plain numbers in and out: ``right`` is 1 for a call and 0 for a put; a
// smile is ``n`` (strike, iv) pairs of f64 at ``p`` (written with ``aa_alloc``); NaN means none.

fn right_of(call: i32) -> char {
    if call != 0 { 'C' } else { 'P' }
}

/// ``pricing::R``, the interest rate every price is computed at.
#[no_mangle]
pub extern "C" fn aa_rate() -> f64 {
    pricing::R
}

/// ``pricing::ncdf``, the standard normal distribution function.
#[no_mangle]
pub extern "C" fn aa_ncdf(x: f64) -> f64 {
    pricing::ncdf(x)
}

/// ``pricing::bs``.
#[no_mangle]
pub extern "C" fn aa_bs(s: f64, k: f64, t: f64, iv: f64, call: i32) -> f64 {
    pricing::bs(s, k, t, iv, right_of(call))
}

/// ``pricing::vega``.
#[no_mangle]
pub extern "C" fn aa_vega(s: f64, k: f64, t: f64, iv: f64) -> f64 {
    pricing::vega(s, k, t, iv)
}

/// ``pricing::implied_vol``; NaN for none.
#[no_mangle]
pub extern "C" fn aa_iv(price: f64, s: f64, k: f64, t: f64, call: i32) -> f64 {
    pricing::implied_vol(price, s, k, t, right_of(call)).unwrap_or(f64::NAN)
}

/// ``pricing::years`` from ``now_ms`` (milliseconds since 1970) to the close of the expiration ``ymd`` (20261218).
#[no_mangle]
pub extern "C" fn aa_years(now_ms: f64, ymd: i32) -> f64 {
    let Some(d) = chrono::NaiveDate::from_ymd_opt(ymd / 10000, (ymd / 100 % 100) as u32, (ymd % 100) as u32) else { return f64::NAN };
    let Some(now) = chrono::DateTime::from_timestamp_millis(now_ms as i64) else { return f64::NAN };
    pricing::years(&now, d)
}

/// # Safety
/// ``p`` points to ``n`` pairs of f64 (or ``n`` is 0).
unsafe fn smile_at<'a>(p: *const f64, n: usize) -> Vec<(f64, f64)> {
    if n == 0 || p.is_null() {
        return vec![];
    }
    std::slice::from_raw_parts(p, 2 * n).chunks(2).map(|c| (c[0], c[1])).collect()
}

/// ``pricing::smile_cdf``.
///
/// # Safety
/// ``p`` points to ``n`` (strike, iv) pairs of f64.
#[no_mangle]
pub unsafe extern "C" fn aa_smile_cdf(p: *const f64, n: usize, spot: f64, t: f64, x: f64, mu: f64) -> f64 {
    pricing::smile_cdf(&smile_at(p, n), spot, t, x, mu)
}

/// ``pricing::vol_at``; NaN for an empty smile.
///
/// # Safety
/// As for ``aa_smile_cdf``.
#[no_mangle]
pub unsafe extern "C" fn aa_vol_at(p: *const f64, n: usize, x: f64) -> f64 {
    pricing::vol_at(&smile_at(p, n), x).unwrap_or(f64::NAN)
}

/// ``pricing::fit_iv``; NaN for none.
///
/// # Safety
/// As for ``aa_smile_cdf``.
#[no_mangle]
pub unsafe extern "C" fn aa_fit_iv(p: *const f64, n: usize, spot: f64, k: f64) -> f64 {
    pricing::fit_iv(&smile_at(p, n), spot, k).unwrap_or(f64::NAN)
}

#[no_mangle]
pub extern "C" fn aa_out_ptr() -> *const u8 {
    OUT.lock().unwrap().as_ptr()
}

#[no_mangle]
pub extern "C" fn aa_out_len() -> usize {
    OUT.lock().unwrap().len()
}

#[no_mangle]
pub extern "C" fn aa_panic_ptr() -> *const u8 {
    PANIC.lock().map(|p| p.as_ptr()).unwrap_or(std::ptr::null())
}

#[no_mangle]
pub extern "C" fn aa_panic_len() -> usize {
    PANIC.lock().map(|p| p.len()).unwrap_or(0)
}
