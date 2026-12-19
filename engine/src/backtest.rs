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

/// The timeframes a model can be backtested on, by id, each one's bar in minutes (0: a bar a session). Their bars
/// are made from the bars the model reads (``StockModel::timeframes``, its first), starting at each regular session's
/// open (the session's last one shorter when the bar doesn't fit it), so a model is replayed on what it reads live
/// whatever the timeframe; only where its forecasts are made, and how far ahead they look, change.
pub const TIMEFRAMES: [(&str, i64); 6] = [("5m", 5), ("15m", 15), ("1h", 60), ("2h", 120), ("4h", 240), ("1d", 0)];
/// The forecasts ahead the error-by-horizon chart compares, in bars.
pub const AHEAD_MAX: usize = 12;
/// The fewest forecasts the rolling band coverage takes: a whole number of sessions, one at least.
const ROLLING_MIN: usize = 20;
/// How many draws of the stock's move each forecast takes (fewer than the chance of profit's 4000: the band's
/// quantiles are all it reads, at every bar of the stretch).
const DRAWS: usize = 2000;
/// The quantiles of a normal distribution at -2, -1, 0, 1 and 2 standard deviations: the bands' edges and the center.
const QS: [f64; 5] = [0.022_750_13, 0.158_655_25, 0.5, 0.841_344_75, 0.977_249_87];
/// A full regular session, in minutes.
const SESSION_MINS: f64 = 390.0;
/// The band levels the calibration chart checks, as the share of outcomes a well-sized band of that level holds.
const LEVELS: [f64; 11] = [0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 0.95, 0.98];
/// The width of the time-of-day chart's slices of the session, in minutes (every timeframe's bars end on one).
const SLICE_MINS: i64 = 30;

/// The standard normal quantile at ``p`` (0 < p < 1), by bisection on the distribution function.
fn nquantile(p: f64) -> f64 {
    let (mut lo, mut hi) = (-8.0, 8.0);
    for _ in 0..60 {
        let m = 0.5 * (lo + hi);
        if crate::pricing::ncdf(m) < p { lo = m } else { hi = m }
    }
    0.5 * (lo + hi)
}

/// Where the log move ``e`` falls in a forecast's distribution, in σ: through its quantiles at ``QS`` (-2σ to 2σ),
/// straight between them and on past the outer ones, so it is within ±1 exactly when ``e`` is inside the ±1σ band,
/// and within ±2 inside the ±2σ band.
fn sigmas(q: &[f64; 5], e: f64) -> f64 {
    let k = if e < q[1] { 0 } else if e < q[2] { 1 } else if e < q[3] { 2 } else { 3 };
    let w = q[k + 1] - q[k];
    if w > 0.0 { k as f64 - 2.0 + (e - q[k]) / w } else if e < q[k] { -2.0 } else { 2.0 }
}

/// One forecast's distribution: its log moves' quantiles at ``QS``.
fn band(moves: &[f64]) -> Option<[f64; 5]> {
    if moves.is_empty() {
        return None;
    }
    let q = |p: f64| moves[((p * moves.len() as f64) as usize).min(moves.len() - 1)];
    Some([q(QS[0]), q(QS[1]), q(QS[2]), q(QS[3]), q(QS[4])])
}

/// A time as New York wall-clock text, for the charts' axes (the date alone on a bar a session).
fn ny(t: &Ts, mins: i64) -> String {
    to_ny(t).format(if mins == 0 { "%Y-%m-%d" } else { "%Y-%m-%d %H:%M" }).to_string()
}

/// The forecasts of a stock model over a stretch of the stock's bars (the slow part: the model runs again at every
/// bar, on what it would have seen then). ``req``:
/// * ``model``: the header's Model (``stockmodel::model``); ``tf``: one of ``TIMEFRAMES`` (the model's own when left out)
/// * ``bars``: the stock's bars on the timeframe the model reads (``bars_tf`` in the answer; [{t, c}], any order),
///   from ``window_days`` before ``from`` to ``to``
/// * ``daily``: its daily closes ([{t, c}]), from far enough back for a model's daily inputs
/// * ``window_days``: how many days of bars the app downloads for the model live (``INTRADAY_DAYS``)
/// * ``from``, ``to``: the stretch (instants): forecasts are made at the end of each of ``tf``'s bars starting in it
///
/// Its answer: the timeframes the model can be backtested on (``tfs``), the one used (``tf``), the bars it reads
/// (``bars_tf``), and each forecast (``points``: the bar's start ``t``, the price ``s``, and ``q``: the quantiles at
/// ``QS`` of the log move to 1 to ``AHEAD_MAX`` bars ahead and to the session's close, by "1".."12" and "close");
/// for a model that can't be replayed, ``unavailable`` (why) instead.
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

/// The bar of timeframe id ``tf``, in minutes (0: a session).
fn minutes(tf: &str) -> Result<i64, String> {
    TIMEFRAMES.iter().find(|t| t.0 == tf).map(|t| t.1).ok_or(format!("no {} bars", tf))
}

/// The timeframes a model reading ``src``'s bars can be backtested on: those whose bars are made of whole ``src`` bars.
fn timeframes_from(src: Option<&str>) -> Vec<&'static str> {
    let Some(m) = src.and_then(|s| minutes(s).ok()) else { return vec![] };
    TIMEFRAMES.iter().filter(|t| t.1 == 0 || (t.1 >= m && t.1 % m == 0)).map(|t| t.0).collect()
}

/// One bar of a backtest timeframe: when it starts and ends, and its close.
#[derive(Clone, Copy)]
struct Bar {
    start: Ts,
    end: Ts,
    c: f64,
}

/// ``mins``' bars (0: a session's) from the closes of bars of ``src`` minutes, oldest first: regular hours only, each
/// starting at its session's open plus a whole number of bars and ending at the next or the session's close, its
/// close the last of the bars in it; only those the bars reach the end of.
fn bars_of(src: &[(Ts, f64)], src_mins: i64, mins: i64) -> Vec<Bar> {
    let reach = src.last().map(|p| p.0 + Duration::minutes(src_mins));
    let mut out: Vec<Bar> = vec![];
    for &(t, c) in src {
        let day = ny_date(&t);
        let close = hours::session_close(day);
        if !hours::in_regular_hours(&t) || !hours::is_trading_day(day) || t >= close {
            continue;
        }
        let open = hours::regular_open(day);
        let (start, end) = if mins == 0 {
            (open, close)
        } else {
            let k = (t - open).num_minutes() / mins;
            let s = open + Duration::minutes(k * mins);
            (s, (s + Duration::minutes(mins)).min(close))
        };
        match out.last_mut() {
            Some(b) if b.start == start => b.c = c,
            _ => out.push(Bar { start, end, c }),
        }
    }
    out.retain(|b| reach.is_some_and(|r| r >= b.end));
    out
}

/// The ends of the ``n`` bars of ``mins`` minutes (0: a session) after the one ending at ``end``, across sessions as
/// they're laid out (``bars_of``).
fn next_ends(end: Ts, mins: i64, n: usize) -> Vec<Ts> {
    let mut out = Vec::with_capacity(n);
    let mut t = end;
    while out.len() < n {
        let mut d = ny_date(&t);
        if !hours::is_trading_day(d) || t >= hours::session_close(d) {
            d = hours::next_trading_day(d);
            t = hours::regular_open(d);
        }
        let close = hours::session_close(d);
        let e = if mins == 0 { close } else { (t + Duration::minutes(mins)).min(close) };
        out.push(e);
        t = e;
    }
    out
}

/// A timeframe's bars in a full session.
fn per_session(mins: i64) -> usize {
    if mins == 0 { 1 } else { ((SESSION_MINS as i64 + mins - 1) / mins) as usize }
}

fn forecast_(req: &Value) -> Result<Value, String> {
    let m = stockmodel::model(&jv::s(req, "model")).ok_or("no such model")?;
    let src = m.timeframes().first().copied();
    let tfs = timeframes_from(src);
    if let Some(why) = m.not_replayable() {
        return Ok(json!({"tfs": tfs, "unavailable": why}));
    }
    let src = src.ok_or("the model reads no bars")?;
    let tf = Some(jv::s(req, "tf")).filter(|t| tfs.contains(&t.as_str())).unwrap_or_else(|| src.to_string());
    let (mins, src_mins) = (minutes(&tf)?, minutes(src)?);
    let from = rp::ts(&jv::s(req, "from")).ok_or("no start for the backtest")?;
    let to = rp::ts(&jv::s(req, "to")).ok_or("no end for the backtest")?;
    let window = Duration::days(req.get("window_days").and_then(|v| v.as_f64()).unwrap_or(14.0) as i64);
    // every bar goes to the model (which sessions it reads is its own business); the forecasts are made at the end
    // of each of the timeframe's bars, and the time ahead is the sessions' trading time and the breaks between them
    // that it spans (``hours::span``), as the app counts the time to an expiration
    let all = closes_of(req, "bars");
    let mut daily: Vec<(NaiveDate, f64)> = closes_of(req, "daily").into_iter().map(|(t, c)| (ny_date(&t), c)).collect();
    daily.dedup_by_key(|d| d.0);
    let sbar = Duration::minutes(src_mins);
    let (mut lo, mut hi) = (0, 0);
    let mut points = vec![];
    for b in bars_of(&all, src_mins, mins).into_iter().filter(|b| b.start >= from && b.start < to) {
        let made = b.end;
        // the bars the app would have had at ``made``: its download window, up to this bar
        while all[lo].0 + window <= made {
            lo += 1;
        }
        while hi < all.len() && all[hi].0 + sbar <= made {
            hi += 1;
        }
        let day = ny_date(&b.start);
        let mut closes: Vec<f64> = daily.iter().filter(|d| d.0 < day).map(|d| d.1).collect();
        closes.push(b.c);
        let Some(o) = m.outlook(&Seen { tf: src, closes: &all[lo..hi], daily: &closes }) else { continue };
        let q = |at: Ts| band(&o.moves(&hours::span(&made, &at), DRAWS)).map(|q| q.iter().map(|x| (x * 1e7).round() / 1e7).collect::<Vec<f64>>());
        let mut out = serde_json::Map::new();
        for (h, at) in next_ends(made, mins, AHEAD_MAX).into_iter().enumerate() {
            out.insert((h + 1).to_string(), json!(q(at)));
        }
        let close = hours::session_close(day);
        if close > made {
            out.insert("close".into(), json!(q(close)));
        }
        points.push(json!({"t": b.start.to_rfc3339(), "s": b.c, "q": out}));
    }
    Ok(json!({"tf": tf, "tfs": tfs, "bars_tf": src, "points": points}))
}

struct Fc {
    made: Ts,
    at: Ts,
    spot: f64,
    actual: f64,
    q: [f64; 5],
    /// The forecast's quantiles at each bar's end on the way to ``at`` (``at`` the last), for drawing it from when it was made.
    path: Vec<(Ts, [f64; 5])>,
}

/// How the forecasts (``forecast``'s ``points``, gathered over the stretch) did. ``req``: ``tf``, ``points``,
/// ``bars`` (the stock's bars on ``bars_tf``, the timeframe the model reads, over the stretch and after it, [{t, c}]),
/// ``ahead`` (bars of ``tf``, or "close").
/// Its answer, for the Backtesting tab's tiles and charts (prices as dollars, errors as log moves):
/// * ``closes``: the regular-hours closes from the first forecast on ([time, close], New York time)
/// * ``fc``: each forecast whose outcome is in the bars: when made, the time it aims at, the price then and at that
///   time, its quantiles at ``QS`` as prices, and ``path``: [time, quantiles as prices] at the end of each bar on the
///   way there (empty for forecasts of the session's close); ``z``: each one's error in its own standard deviations
/// * ``pending``: the forecasts some bars ahead whose outcome isn't in the bars yet (the latest bars'): when made, the
///   price then, and ``path`` as in ``fc``, running past the last bar
/// * ``stats``: the share of outcomes inside ±1σ and ±2σ, the errors' mean (bias) and spread (band size, in σ), the
///   root mean square error of the center and of no move, and the share of called moves with the right direction
/// * ``by_ahead``: [bars ahead, RMS error of the center, of no move] for 1 to ``AHEAD_MAX`` bars
/// * ``cov_ahead``: [bars ahead, share inside ±1σ, inside ±2σ, how many] for 1 to ``AHEAD_MAX`` bars
/// * ``calib``: [level, share inside] for each of ``LEVELS``, the band between the forecast's quantiles (``sigmas``)
/// * ``by_time``: [the end of a ``SLICE_MINS`` slice of the session (New York), inside ±1σ, ±2σ, how many] by the
///   slice each forecast was made in (empty on daily bars)
/// * ``by_vol``: [Calm, Normal or Busy, inside ±1σ, ±2σ, how many, the third's least and greatest σ] in thirds by
///   the forecasts' own σ (log terms)
/// * ``by_break``: [within a session or across a night, inside ±1σ, ±2σ, how many, band size] by whether the
///   forecast's target is in the session it is made in
/// * ``rolling``: [time, share inside ±1σ, inside ±2σ] over the last ``rolling_sessions`` sessions' worth of
///   forecasts (fewer at first): one session, or as many as make at least ``ROLLING_MIN`` forecasts
pub fn score(req: &Value) -> Value {
    score_(req).unwrap_or_else(|e| json!({"error": e}))
}

fn score_(req: &Value) -> Result<Value, String> {
    let tf = jv::s(req, "tf");
    let mins = minutes(&tf)?;
    let src = Some(jv::s(req, "bars_tf")).filter(|s| !s.is_empty()).unwrap_or_else(|| "5m".into());
    let pts = bars_of(&closes_of(req, "bars"), minutes(&src)?, mins);
    let ahead = req.get("ahead").cloned().unwrap_or(Value::Null);
    let to_close = ahead.as_str() == Some("close");
    let key = if to_close { "close".to_string() } else { ahead.as_u64().unwrap_or(6).max(1).to_string() };
    let q5 = |v: Option<&Value>| -> Option<[f64; 5]> {
        let a = jv::arr(v);
        (a.len() == 5).then(|| [0, 1, 2, 3, 4].map(|k| a[k].as_f64().unwrap_or(f64::NAN))).filter(|q| q.iter().all(|x| x.is_finite()))
    };
    let mut fcs: Vec<Fc> = vec![];
    let mut pending: Vec<(Ts, f64, Vec<(Ts, [f64; 5])>)> = vec![];
    let mut by_ahead: Vec<(f64, f64, usize)> = vec![(0.0, 0.0, 0); AHEAD_MAX];
    // the forecasts inside ±1σ and ±2σ, by bars ahead
    let mut cov_ahead: Vec<(usize, usize)> = vec![(0, 0); AHEAD_MAX];
    let mut first: Option<Ts> = None;
    for p in jv::arr(req.get("points")) {
        let (Some(t), Some(spot)) = (rp::ts(&jv::s(p, "t")), jv::fpos(p, "s")) else { continue };
        let Ok(i) = pts.binary_search_by_key(&t, |x| x.start) else { continue };
        first = Some(first.map_or(t, |f| f.min(t)));
        let qs = p.get("q");
        for h in 1..=AHEAD_MAX {
            let (Some(&Bar { c: actual, .. }), Some(q)) = (pts.get(i + h), q5(qs.and_then(|o| o.get(h.to_string())))) else { continue };
            let e = (actual / spot).ln();
            let s = &mut by_ahead[h - 1];
            s.0 += (e - q[2]).powi(2);
            s.1 += e * e;
            s.2 += 1;
            let c = &mut cov_ahead[h - 1];
            c.0 += (e >= q[1] && e <= q[3]) as usize;
            c.1 += (e >= q[0] && e <= q[4]) as usize;
        }
        let Some(q) = q5(qs.and_then(|o| o.get(&key))) else { continue };
        let target = if to_close {
            // the session's last bar, whose close is the session's
            let day = ny_date(&t);
            let close = hours::session_close(day);
            pts[i + 1..].iter().take_while(|x| ny_date(&x.start) == day).find(|x| x.end == close).copied()
        } else {
            pts.get(i + key.parse::<usize>().unwrap_or(1)).copied()
        };
        // the path to the target, through each bar's end as they're laid out (``next_ends``), past the bars for a
        // forecast whose outcome isn't in yet
        let path: Vec<(Ts, [f64; 5])> = if to_close {
            vec![]
        } else {
            let n = key.parse::<usize>().unwrap_or(1);
            next_ends(pts[i].end, mins, n).into_iter().enumerate().filter_map(|(h, at)| Some((at, q5(qs.and_then(|o| o.get((h + 1).to_string())))?))).collect()
        };
        match target {
            Some(b) => fcs.push(Fc { made: pts[i].end, at: b.end, spot, actual: b.c, q, path }),
            None if !to_close => pending.push((pts[i].end, spot, path)),
            None => {}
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
    // the bands' coverage over the last whole sessions' worth of at least ROLLING_MIN forecasts (those so far, at the start)
    let per = per_session(mins);
    let sessions = ROLLING_MIN.div_ceil(per).max(1);
    let w = sessions * per;
    let rolling: Vec<Value> = (0..fcs.len())
        .map(|k| {
            let s = &fcs[(k + 1).saturating_sub(w)..=k];
            let m = s.len() as f64;
            json!([ny(&fcs[k].made, mins), s.iter().filter(|f| inside(f, 1, 3)).count() as f64 / m, s.iter().filter(|f| inside(f, 0, 4)).count() as f64 / m])
        })
        .collect();
    // the share of outcomes inside each level's band, taking the band between the forecast's quantiles (``sigmas``)
    let u: Vec<f64> = fcs.iter().map(|f| sigmas(&f.q, (f.actual / f.spot).ln())).collect();
    let calib: Vec<Value> = LEVELS.iter().map(|&p| {
        let k = nquantile(0.5 + p / 2.0);
        json!([p, u.iter().filter(|x| x.abs() <= k).count() as f64 / n])
    }).collect();
    // coverage of a group of forecasts (by index): [share inside ±1σ, inside ±2σ, how many, band size]
    let cover = |ix: &[usize]| -> (f64, f64, usize, f64) {
        let m = ix.len() as f64;
        let mean = ix.iter().map(|&i| z[i]).sum::<f64>() / m;
        (ix.iter().filter(|&&i| inside(&fcs[i], 1, 3)).count() as f64 / m, ix.iter().filter(|&&i| inside(&fcs[i], 0, 4)).count() as f64 / m, ix.len(),
            (ix.iter().map(|&i| (z[i] - mean).powi(2)).sum::<f64>() / m).sqrt())
    };
    // by the slice of the session each forecast was made in (named by the time the slice ends), on intraday bars
    let mut slices: std::collections::BTreeMap<i64, Vec<usize>> = Default::default();
    if mins > 0 {
        for (i, f) in fcs.iter().enumerate() {
            let k = ((f.made - hours::regular_open(ny_date(&f.made))).num_minutes() + SLICE_MINS - 1) / SLICE_MINS;
            slices.entry(k).or_default().push(i);
        }
    }
    let open0 = hours::regular_open(crate::util::date_ymd(2026, 12, 1));
    let by_time: Vec<Value> = slices.iter().map(|(k, ix)| {
        let c = cover(ix);
        json!([to_ny(&(open0 + Duration::minutes(k * SLICE_MINS))).format("%H:%M").to_string(), c.0, c.1, c.2])
    }).collect();
    // in thirds by the forecasts' own spread (half the ±1σ band's width, in log terms): calm, normal, busy
    let mut by_sd: Vec<usize> = (0..fcs.len()).collect();
    by_sd.sort_by(|&a, &b| (fcs[a].q[3] - fcs[a].q[1]).total_cmp(&(fcs[b].q[3] - fcs[b].q[1])));
    let by_vol: Vec<Value> = if fcs.len() < 3 { vec![] } else {
        ["Calm", "Normal", "Busy"].iter().enumerate().map(|(j, name)| {
            let ix = &by_sd[j * fcs.len() / 3..(j + 1) * fcs.len() / 3];
            let c = cover(ix);
            let sd = |i: usize| (fcs[i].q[3] - fcs[i].q[1]) / 2.0;
            json!([name, c.0, c.1, c.2, sd(ix[0]), sd(ix[ix.len() - 1])])
        }).collect()
    };
    // within the session they're made in, and across the break into a later one
    let (within, across): (Vec<usize>, Vec<usize>) = (0..fcs.len()).partition(|&i| ny_date(&fcs[i].made) == ny_date(&fcs[i].at));
    let by_break: Vec<Value> = [("Within a session", within), ("Across a night", across)].into_iter().filter(|g| !g.1.is_empty())
        .map(|(name, ix)| { let c = cover(&ix); json!([name, c.0, c.1, c.2, c.3]) }).collect();
    let r6 = |x: f64| (x * 1e6).round() / 1e6;
    let from = first.unwrap_or(pts[0].start);
    Ok(json!({
        "tf": tf,
        "closes": pts.iter().filter(|p| p.start >= from).map(|p| json!([ny(&p.end, mins), p.c])).collect::<Vec<_>>(),
        "fc": fcs.iter().map(|f| json!({"made": ny(&f.made, mins), "at": ny(&f.at, mins), "spot": f.spot, "actual": f.actual,
            "q": f.q.iter().map(|x| r6(f.spot * x.exp())).collect::<Vec<_>>(),
            "path": f.path.iter().map(|(t, q)| json!([ny(t, mins), q.iter().map(|x| r6(f.spot * x.exp())).collect::<Vec<_>>()])).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        "z": z.iter().map(|x| r6(*x)).collect::<Vec<_>>(),
        "pending": pending.iter().map(|(made, spot, path)| json!({"made": ny(made, mins), "spot": spot,
            "path": path.iter().map(|(t, q)| json!([ny(t, mins), q.iter().map(|x| r6(spot * x.exp())).collect::<Vec<_>>()])).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        "stats": {"n": fcs.len(), "in1": in1, "in2": in2, "bias": bias, "size": size, "rms": rms, "rms0": rms0,
            "dir": if called.is_empty() { Value::Null } else { json!(right as f64 / called.len() as f64) }, "called": called.len()},
        "by_ahead": by_ahead.iter().enumerate().filter(|(_, s)| s.2 > 0)
            .map(|(h, s)| json!([h + 1, (s.0 / s.2 as f64).sqrt(), (s.1 / s.2 as f64).sqrt()])).collect::<Vec<_>>(),
        "cov_ahead": cov_ahead.iter().zip(&by_ahead).enumerate().filter(|(_, (_, s))| s.2 > 0)
            .map(|(h, (c, s))| json!([h + 1, c.0 as f64 / s.2 as f64, c.1 as f64 / s.2 as f64, s.2])).collect::<Vec<_>>(),
        "calib": calib,
        "by_time": by_time,
        "by_vol": by_vol,
        "by_break": by_break,
        "rolling": rolling,
        "rolling_sessions": sessions,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{from_ny, Rng};
    use chrono::Datelike;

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
            assert_eq!(jv::arr(s.get("cov_ahead")).len(), AHEAD_MAX);
            // every breakdown covers every scored forecast once
            let n = s["stats"]["n"].as_u64().unwrap();
            for key in ["by_time", "by_vol", "by_break"] {
                assert_eq!(jv::arr(s.get(key)).iter().map(|r| r[3].as_u64().unwrap()).sum::<u64>(), n, "{}", key);
            }
            let calib = jv::arr(s.get("calib"));
            assert_eq!(calib.len(), LEVELS.len());
            assert!(calib.windows(2).all(|w| w[0][1].as_f64() <= w[1][1].as_f64()));
            if ahead == json!("close") {
                assert_eq!(jv::arr(s.get("by_break")).len(), 1);
            }
        }
    }

    #[test]
    fn sigmas_run_through_the_quantiles() {
        let q = [-0.02, -0.01, 0.0, 0.01, 0.03];
        assert_eq!(sigmas(&q, 0.0), 0.0);
        assert_eq!(sigmas(&q, -0.01), -1.0);
        assert!((sigmas(&q, 0.02) - 1.5).abs() < 1e-12);
        assert!((sigmas(&q, 0.05) - 3.0).abs() < 1e-12);
        assert!((sigmas(&q, -0.03) + 3.0).abs() < 1e-12);
        assert!((nquantile(0.841_344_75) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn the_last_bars_forecasts_run_past_the_bars() {
        // the stretch ends with the bars: the last 6 forecasts' outcomes aren't in yet
        let (b, d) = bars(15);
        let from = from_ny(crate::util::date_ymd(2026, 11, 20), 9, 30, 0);
        let f = forecast(&json!({"bars": b, "daily": d, "window_days": 14, "from": from.to_rfc3339(), "to": (from + Duration::days(1)).to_rfc3339(), "model": "kalman", "tf": "1h"}));
        let s = score(&json!({"tf": "1h", "bars_tf": "5m", "bars": b, "points": f["points"], "ahead": 6}));
        let (fc, pend) = (jv::arr(s.get("fc")), jv::arr(s.get("pending")));
        assert_eq!(fc.len() + pend.len(), 7);
        assert_eq!(pend.len(), 6);
        // the last one, made at the Friday's close, aims at Monday's sixth hour
        let last = jv::arr(pend.last().unwrap().get("path"));
        assert_eq!(last.len(), 6);
        assert_eq!(last[5][0].as_str().unwrap(), "2026-11-23 15:30");
        assert!(score(&json!({"tf": "1h", "bars_tf": "5m", "bars": b, "points": f["points"], "ahead": "close"}))["pending"].as_array().unwrap().is_empty());
    }

    #[test]
    fn longer_timeframes_are_made_from_the_models_bars() {
        let (b, d) = bars(15);
        let from = from_ny(crate::util::date_ymd(2026, 11, 16), 9, 30, 0);
        let to = from + Duration::days(5);
        // a session: 7 hours (the last half an hour), 4 two hours, 2 four hours (the last two and a half), 1 day
        for (tf, per, last) in [("1h", 7, "16:00"), ("2h", 4, "16:00"), ("4h", 2, "16:00"), ("1d", 1, "")] {
            let f = forecast(&json!({"bars": b, "daily": d, "window_days": 14, "from": from.to_rfc3339(), "to": to.to_rfc3339(), "model": "kalman", "tf": tf}));
            assert!(f.get("error").is_none(), "{}", f);
            assert_eq!(jv::s(&f, "tf"), tf);
            assert_eq!(jv::s(&f, "bars_tf"), "5m");
            assert_eq!(jv::arr(f.get("tfs")).len(), TIMEFRAMES.len());
            let pts = jv::arr(f.get("points"));
            assert_eq!(pts.len(), 5 * per, "{}", tf);
            // a day's forecast a day ahead spans as much as a session's bars ahead
            let day = |p: &Value| jv::arr(p["q"].get(per.to_string().as_str())).iter().map(|x| x.as_f64().unwrap()).collect::<Vec<f64>>();
            assert!(day(&pts[0])[4] > day(&pts[0])[0]);
            assert_eq!(pts[0]["q"].get("close").is_none(), tf == "1d");
            let s = score(&json!({"tf": tf, "bars_tf": "5m", "bars": b, "points": f["points"], "ahead": 1}));
            assert!(s.get("error").is_none(), "{}", s);
            let fc = jv::arr(s.get("fc"));
            assert!(fc.iter().all(|x| jv::s(x, "made") < jv::s(x, "at")));
            if tf == "1d" {
                assert!(fc.iter().all(|x| jv::s(x, "made").len() == 10));
            } else {
                assert!(fc.iter().any(|x| jv::s(x, "at").ends_with(last)));
            }
            assert!(jv::arr(s.get("rolling")).len() == fc.len() && s["rolling_sessions"].as_u64().unwrap() * per as u64 >= ROLLING_MIN as u64);
        }
    }

    #[test]
    fn bars_ahead_count_the_sessions_short_last_bar() {
        // a 4-hour bar made at 13:30 aims at the session's close (2.5 hours), then at the next session's first 4 hours
        let at = |d: u32, h: u32, m: u32| from_ny(crate::util::date_ymd(2026, 11, d), h, m, 0);
        assert_eq!(next_ends(at(19, 13, 30), 240, 3), vec![at(19, 16, 0), at(20, 13, 30), at(20, 16, 0)]);
        // a Friday's daily bar: the next is Monday's session
        assert_eq!(next_ends(at(20, 16, 0), 0, 2), vec![at(23, 16, 0), at(24, 16, 0)]);
    }

    #[test]
    fn forecasts_across_the_close_take_in_the_gap() {
        // the sessions' bars with a 2% gap at every open: the forecast a bar ahead from the close is far wider than
        // one a bar ahead within the session
        let (b, d) = bars(15);
        let mut gap = 1.0;
        let b: Vec<Value> = jv::arr(Some(&b)).iter().map(|x| {
            let t = rp::ts(&jv::s(x, "t")).unwrap();
            if to_ny(&t).format("%H:%M").to_string() == "09:30" {
                gap *= if ny_date(&t).day0() % 2 == 0 { 1.02 } else { 1.0 / 1.02 };
            }
            json!({"t": x["t"], "c": jv::fpos(x, "c").unwrap() * gap})
        }).collect();
        let from = from_ny(crate::util::date_ymd(2026, 11, 19), 9, 30, 0);
        let f = forecast(&json!({"bars": b, "daily": d, "window_days": 14, "from": from.to_rfc3339(), "to": (from + Duration::days(1)).to_rfc3339(), "model": "kalman"}));
        let pts = jv::arr(f.get("points"));
        let sd = |p: &Value| { let q = jv::arr(p["q"].get("1")); (q[3].as_f64().unwrap() - q[1].as_f64().unwrap()) / 2.0 };
        let (mid, last) = (sd(&pts[40]), sd(pts.last().unwrap()));
        assert!(last > 5.0 * mid, "{} {}", mid, last);
        assert!(last > 0.01 && last < 0.03, "{}", last);
    }

    #[test]
    #[ignore]
    fn timing_one_day() {
        let (b, d) = bars(15);
        let from = from_ny(crate::util::date_ymd(2026, 11, 19), 9, 30, 0);
        let t0 = std::time::Instant::now();
        let f = forecast(&json!({"bars": b, "daily": d, "window_days": 14, "from": from.to_rfc3339(), "to": (from + Duration::days(1)).to_rfc3339(), "model": "kalman"}));
        eprintln!("{} forecasts in {:?}", jv::arr(f.get("points")).len(), t0.elapsed());
        let t0 = std::time::Instant::now();
        let f = forecast(&json!({"bars": b, "daily": d, "window_days": 14, "from": from.to_rfc3339(), "to": (from + Duration::days(1)).to_rfc3339(), "model": "kalman", "tf": "1d"}));
        eprintln!("{} daily forecasts in {:?}", jv::arr(f.get("points")).len(), t0.elapsed());
    }

    #[test]
    fn a_model_that_cant_be_replayed_says_why() {
        let out = forecast(&json!({"model": "trade", "from": "2026-11-19T14:30:00Z"}));
        assert!(out.get("unavailable").is_some() && out.get("error").is_none());
        assert!(forecast(&json!({"model": "nope"})).get("error").is_some());
    }
}
