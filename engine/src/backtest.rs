//! The Backtesting tab: the header Model's stock model (``stockmodel``), replayed bar by bar over a past stretch of
//! the stock's bars, against what the price then did. Each forecast comes from nothing later than the bar it is made
//! at: the bars the app would have had then (its download window) and the daily closes before that day.

use chrono::{Duration, NaiveDate};
use serde_json::{json, Value};

use crate::hours;
use crate::jv;
use crate::stockmodel::{self, Seen};
use crate::reprice as rp;
use crate::util::{ny_date, to_ny, Ts};

/// The timeframes a stock model can read, by id: each one's bar in minutes and bars in a regular session. A model
/// says which it reads (``StockModel::timeframes``).
pub const TIMEFRAMES: [(&str, i64, f64); 3] = [("5m", 5, 78.0), ("15m", 15, 26.0), ("1h", 60, 6.5)];
/// The forecasts ahead the error-by-horizon chart compares, in bars.
pub const AHEAD_MAX: usize = 12;
/// How many draws of the stock's move each forecast takes (fewer than the chance of profit's 4000: the band's
/// quantiles are all it reads, at every bar of the stretch).
const DRAWS: usize = 2000;
/// The quantiles of a normal distribution at -2, -1, 0, 1 and 2 standard deviations: the bands' edges and the center.
const QS: [f64; 5] = [0.022_750_13, 0.158_655_25, 0.5, 0.841_344_75, 0.977_249_87];

/// One forecast's distribution: its log moves' quantiles at ``QS``.
fn band(moves: &[f64]) -> Option<[f64; 5]> {
    if moves.is_empty() {
        return None;
    }
    let q = |p: f64| moves[((p * moves.len() as f64) as usize).min(moves.len() - 1)];
    Some([q(QS[0]), q(QS[1]), q(QS[2]), q(QS[3]), q(QS[4])])
}

/// A time as New York wall-clock text, for the charts' axes.
fn ny(t: &Ts) -> String {
    to_ny(t).format("%Y-%m-%d %H:%M").to_string()
}

/// The forecasts of a stock model over a stretch of the stock's bars (the slow part: the model runs again at every
/// bar, on what it would have seen then). ``req``:
/// * ``model``: the header's Model (``stockmodel::model``); ``tf``: one of its timeframes (its first when left out)
/// * ``bars``: the stock's bars on ``tf`` ([{t, c}], any order), from ``window_days`` before ``from`` to ``to``
/// * ``daily``: its daily closes ([{t, c}]), from far enough back for a model's daily inputs
/// * ``window_days``: how many days of bars the app downloads for the model live (``INTRADAY_DAYS``)
/// * ``from``, ``to``: the stretch (instants): forecasts are made at the close of each regular-hours bar starting in it
///
/// Its answer: the model's timeframes (``tfs``), the one used (``tf``), and each forecast (``points``: the bar's start
/// ``t``, the price ``s``, and ``q``: the quantiles at ``QS`` of the log move to 1 to ``AHEAD_MAX`` bars ahead and to
/// the session's close, by "1".."12" and "close"); for a model that can't be replayed, ``unavailable`` (why) instead.
pub fn forecast(req: &Value) -> Value {
    forecast_(req).unwrap_or_else(|e| json!({"error": e}))
}

/// The bars of ``req``'s ``key`` ([{t, c}], any order), oldest first.
fn closes_of(req: &Value, key: &str) -> Vec<(Ts, f64)> {
    let mut all: Vec<(Ts, f64)> = jv::arr(req.get(key)).iter().filter_map(|b| Some((rp::ts(&jv::s(b, "t"))?, jv::fpos(b, "c")?))).collect();
    all.sort_by_key(|p| p.0);
    all.dedup_by_key(|p| p.0);
    all
}

fn timeframe(req: &Value) -> Result<(String, i64, f64), String> {
    let tf = jv::s(req, "tf");
    let &(_, mins, per_day) = TIMEFRAMES.iter().find(|t| t.0 == tf).ok_or(format!("no {} bars", tf))?;
    Ok((tf, mins, per_day))
}

fn forecast_(req: &Value) -> Result<Value, String> {
    let m = stockmodel::model(&jv::s(req, "model")).ok_or("no such model")?;
    let tfs = m.timeframes();
    if let Some(why) = m.not_replayable() {
        return Ok(json!({"tfs": tfs, "unavailable": why}));
    }
    let tf = Some(jv::s(req, "tf")).filter(|t| tfs.contains(&t.as_str())).or_else(|| tfs.first().map(|t| t.to_string())).ok_or("the model reads no bars")?;
    let (tf, mins, per_day) = timeframe(&json!({"tf": tf}))?;
    let from = rp::ts(&jv::s(req, "from")).ok_or("no start for the backtest")?;
    let to = rp::ts(&jv::s(req, "to")).ok_or("no end for the backtest")?;
    let window = Duration::days(req.get("window_days").and_then(|v| v.as_f64()).unwrap_or(14.0) as i64);
    // every bar goes to the model (which sessions it reads is its own business); the forecasts are made at regular-
    // hours bars, and their time ahead counted in trading days as the app counts time to expiration
    let all = closes_of(req, "bars");
    let mut daily: Vec<(NaiveDate, f64)> = closes_of(req, "daily").into_iter().map(|(t, c)| (ny_date(&t), c)).collect();
    daily.dedup_by_key(|d| d.0);
    let bar = Duration::minutes(mins);
    let (mut lo, mut hi) = (0, 0);
    let mut points = vec![];
    for &(t, spot) in all.iter().filter(|p| p.0 >= from && p.0 < to && hours::in_regular_hours(&p.0)) {
        let made = t + bar;
        // the bars the app would have had at ``made``: its download window, up to this bar
        while all[lo].0 + window <= made {
            lo += 1;
        }
        while hi < all.len() && all[hi].0 <= t {
            hi += 1;
        }
        let day = ny_date(&t);
        let mut closes: Vec<f64> = daily.iter().filter(|d| d.0 < day).map(|d| d.1).collect();
        closes.push(spot);
        let Some(o) = m.outlook(&Seen { tf: &tf, closes: &all[lo..hi], daily: &closes }) else { continue };
        let q = |n: f64| band(&o.moves(n / per_day, DRAWS)).map(|q| q.iter().map(|x| (x * 1e7).round() / 1e7).collect::<Vec<f64>>());
        let mut out = serde_json::Map::new();
        for h in 1..=AHEAD_MAX {
            out.insert(h.to_string(), json!(q(h as f64)));
        }
        let left = (hours::session_close(day) - made).num_minutes() as f64 / mins as f64;
        if left >= 1.0 {
            out.insert("close".into(), json!(q(left)));
        }
        points.push(json!({"t": t.to_rfc3339(), "s": spot, "q": out}));
    }
    Ok(json!({"tf": tf, "tfs": tfs, "points": points}))
}

struct Fc {
    made: Ts,
    at: Ts,
    spot: f64,
    actual: f64,
    q: [f64; 5],
}

/// How the forecasts (``forecast``'s ``points``, gathered over the stretch) did. ``req``: ``tf``, ``points``,
/// ``bars`` (the stock's bars on ``tf`` over the stretch and after it, [{t, c}]), ``ahead`` (bars, or "close").
/// Its answer, for the Backtesting tab's tiles and charts (prices as dollars, errors as log moves):
/// * ``closes``: the regular-hours closes from the first forecast on ([time, close], New York time)
/// * ``fc``: each forecast whose outcome is in the bars: when made, the time it aims at, the price then and at that
///   time, and its quantiles at ``QS`` as prices; ``z``: each one's error in its own standard deviations
/// * ``stats``: the share of outcomes inside ±1σ and ±2σ, the errors' mean (bias) and spread (band size, in σ), the
///   root mean square error of the center and of no move, and the share of called moves with the right direction
/// * ``by_ahead``: [bars ahead, RMS error of the center, of no move] for 1 to ``AHEAD_MAX`` bars
/// * ``rolling``: [time, share inside ±1σ, inside ±2σ] over the last session's worth of forecasts (fewer at first)
pub fn score(req: &Value) -> Value {
    score_(req).unwrap_or_else(|e| json!({"error": e}))
}

fn score_(req: &Value) -> Result<Value, String> {
    let (tf, mins, per_day) = timeframe(req)?;
    let bar = Duration::minutes(mins);
    let pts: Vec<(Ts, f64)> = closes_of(req, "bars").into_iter().filter(|p| hours::in_regular_hours(&p.0)).collect();
    let ahead = req.get("ahead").cloned().unwrap_or(Value::Null);
    let to_close = ahead.as_str() == Some("close");
    let key = if to_close { "close".to_string() } else { ahead.as_u64().unwrap_or(6).max(1).to_string() };
    let q5 = |v: Option<&Value>| -> Option<[f64; 5]> {
        let a = jv::arr(v);
        (a.len() == 5).then(|| [0, 1, 2, 3, 4].map(|k| a[k].as_f64().unwrap_or(f64::NAN))).filter(|q| q.iter().all(|x| x.is_finite()))
    };
    let mut fcs: Vec<Fc> = vec![];
    let mut by_ahead: Vec<(f64, f64, usize)> = vec![(0.0, 0.0, 0); AHEAD_MAX];
    let mut first: Option<Ts> = None;
    for p in jv::arr(req.get("points")) {
        let (Some(t), Some(spot)) = (rp::ts(&jv::s(p, "t")), jv::fpos(p, "s")) else { continue };
        let Ok(i) = pts.binary_search_by_key(&t, |x| x.0) else { continue };
        first = Some(first.map_or(t, |f| f.min(t)));
        let qs = p.get("q");
        for h in 1..=AHEAD_MAX {
            let (Some(&(_, actual)), Some(q)) = (pts.get(i + h), q5(qs.and_then(|o| o.get(h.to_string())))) else { continue };
            let e = (actual / spot).ln();
            let s = &mut by_ahead[h - 1];
            s.0 += (e - q[2]).powi(2);
            s.1 += e * e;
            s.2 += 1;
        }
        let Some(q) = q5(qs.and_then(|o| o.get(&key))) else { continue };
        let target = if to_close {
            // the session's last bar, whose close is the session's
            let day = ny_date(&t);
            let close = hours::session_close(day);
            pts[i + 1..].iter().take_while(|x| ny_date(&x.0) == day).find(|x| x.0 + bar == close).copied()
        } else {
            pts.get(i + key.parse::<usize>().unwrap_or(1)).copied()
        };
        if let Some((at, actual)) = target {
            fcs.push(Fc { made: t + bar, at: at + bar, spot, actual, q });
        }
    }
    if fcs.is_empty() {
        return Err("no forecast whose outcome is in the bars yet".into());
    }
    // each forecast's error in its own standard deviations (half the ±1σ band's width, in log terms)
    let z: Vec<f64> = fcs
        .iter()
        .map(|f| {
            let sd = (f.q[3] - f.q[1]) / 2.0;
            let e = (f.actual / f.spot).ln() - f.q[2];
            if sd > 0.0 { e / sd } else { 0.0 }
        })
        .collect();
    let inside = |f: &Fc, a: usize, b: usize| {
        let e = (f.actual / f.spot).ln();
        e >= f.q[a] && e <= f.q[b]
    };
    let n = fcs.len() as f64;
    let in1 = fcs.iter().filter(|f| inside(f, 1, 3)).count() as f64 / n;
    let in2 = fcs.iter().filter(|f| inside(f, 0, 4)).count() as f64 / n;
    let bias = z.iter().sum::<f64>() / n;
    let size = (z.iter().map(|x| (x - bias).powi(2)).sum::<f64>() / n).sqrt();
    let rms = (fcs.iter().map(|f| ((f.actual / f.spot).ln() - f.q[2]).powi(2)).sum::<f64>() / n).sqrt();
    let rms0 = (fcs.iter().map(|f| (f.actual / f.spot).ln().powi(2)).sum::<f64>() / n).sqrt();
    // the direction: of the forecasts that call a move, the share whose move has the right sign
    let called: Vec<&Fc> = fcs.iter().filter(|f| f.q[2] != 0.0 && f.actual != f.spot).collect();
    let right = called.iter().filter(|f| (f.q[2] > 0.0) == (f.actual > f.spot)).count();
    // the bands' coverage over the last session's worth of forecasts (those so far, at the start)
    let w = (per_day as usize).max(1);
    let rolling: Vec<Value> = (0..fcs.len())
        .map(|k| {
            let s = &fcs[(k + 1).saturating_sub(w)..=k];
            let m = s.len() as f64;
            json!([ny(&fcs[k].made), s.iter().filter(|f| inside(f, 1, 3)).count() as f64 / m, s.iter().filter(|f| inside(f, 0, 4)).count() as f64 / m])
        })
        .collect();
    let r6 = |x: f64| (x * 1e6).round() / 1e6;
    let from = first.unwrap_or(pts[0].0);
    Ok(json!({
        "tf": tf,
        "closes": pts.iter().filter(|p| p.0 >= from).map(|p| json!([ny(&(p.0 + bar)), p.1])).collect::<Vec<_>>(),
        "fc": fcs.iter().map(|f| json!({"made": ny(&f.made), "at": ny(&f.at), "spot": f.spot, "actual": f.actual,
            "q": f.q.iter().map(|x| r6(f.spot * x.exp())).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        "z": z.iter().map(|x| r6(*x)).collect::<Vec<_>>(),
        "stats": {"n": fcs.len(), "in1": in1, "in2": in2, "bias": bias, "size": size, "rms": rms, "rms0": rms0,
            "dir": if called.is_empty() { Value::Null } else { json!(right as f64 / called.len() as f64) }, "called": called.len()},
        "by_ahead": by_ahead.iter().enumerate().filter(|(_, s)| s.2 > 0)
            .map(|(h, s)| json!([h + 1, (s.0 / s.2 as f64).sqrt(), (s.1 / s.2 as f64).sqrt()])).collect::<Vec<_>>(),
        "rolling": rolling,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{from_ny, Rng};

    /// Made-up 5-minute bars, regular hours, over ``days`` weekdays from Nov 2, 2026, and daily closes before them.
    fn bars(days: usize) -> (Value, Value) {
        let mut rng = Rng::new(3);
        let (mut p, mut out, mut d, mut n) = (50.0_f64, vec![], crate::util::date_ymd(2026, 11, 2), 0);
        while n < days {
            if hours::is_trading_day(d) {
                for k in 0..78 {
                    p *= (0.002 * rng.normal()).exp();
                    let t = from_ny(d, 9, 30, 0) + Duration::minutes(5 * k);
                    out.push(json!({"t": t.to_rfc3339(), "c": p}));
                }
                n += 1;
            }
            d = d.succ_opt().unwrap();
        }
        let daily: Vec<Value> = (0..120).map(|k| json!({"t": (from_ny(crate::util::date_ymd(2026, 6, 1), 0, 0, 0) + Duration::days(k)).to_rfc3339(), "c": 50.0 + k as f64 * 0.01})).collect();
        (json!(out), json!(daily))
    }

    #[test]
    fn forecasts_then_scores_cover_the_stretch() {
        let (b, d) = bars(15);
        let from = from_ny(crate::util::date_ymd(2026, 11, 19), 9, 30, 0);
        let to = from + Duration::days(1);
        let f = forecast(&json!({"bars": b, "daily": d, "window_days": 14, "from": from.to_rfc3339(), "to": to.to_rfc3339(), "model": "kalman"}));
        assert!(f.get("error").is_none(), "{}", f);
        assert_eq!(jv::s(&f, "tf"), "5m");
        let pts = jv::arr(f.get("points"));
        assert_eq!(pts.len(), 78);
        let q = jv::arr(pts[0]["q"].get("6"));
        assert!(q.windows(2).all(|w| w[0].as_f64() <= w[1].as_f64()));
        for ahead in [json!(6), json!(12), json!("close")] {
            let s = score(&json!({"tf": "5m", "bars": b, "points": f["points"], "ahead": ahead}));
            assert!(s.get("error").is_none(), "{}", s);
            let fc = jv::arr(s.get("fc"));
            assert!(fc.iter().all(|x| jv::s(x, "made") < jv::s(x, "at")));
            if ahead == json!("close") {
                assert!(fc.iter().all(|x| jv::s(x, "at").ends_with("16:00")));
            } else {
                assert!(fc.len() >= 78 - 12);
            }
            assert_eq!(jv::arr(s.get("by_ahead")).len(), AHEAD_MAX);
        }
    }

    #[test]
    #[ignore]
    fn timing_one_day() {
        let (b, d) = bars(15);
        let from = from_ny(crate::util::date_ymd(2026, 11, 19), 9, 30, 0);
        let t0 = std::time::Instant::now();
        let f = forecast(&json!({"bars": b, "daily": d, "window_days": 14, "from": from.to_rfc3339(), "to": (from + Duration::days(1)).to_rfc3339(), "model": "kalman"}));
        eprintln!("{} forecasts in {:?}", jv::arr(f.get("points")).len(), t0.elapsed());
    }

    #[test]
    fn a_model_that_cant_be_replayed_says_why() {
        let out = forecast(&json!({"model": "trade", "from": "2026-11-19T14:30:00Z"}));
        assert!(out.get("unavailable").is_some() && out.get("error").is_none());
        assert!(forecast(&json!({"model": "nope"})).get("error").is_some());
    }
}
