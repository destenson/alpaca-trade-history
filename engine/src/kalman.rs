//! Kalman filters (the ``kalman_filters`` crate) behind the header's Model setting at "Kalman filter":
//!
//! * Each contract's implied volatility, followed from update to update: every new quote mid and every new trade
//!   is a measurement of it, trusted by how tight it is (a quote's spread, turned into volatility through the
//!   contract's vega), and between measurements the volatility can drift (a random walk). The state is small and
//!   is kept between page loads by the web app.
//! * The smile of each expiration, smoothed across strikes: the contracts' filtered volatilities against
//!   log-moneyness, through a level-and-slope model (an integrated random walk, the Kalman form of a cubic
//!   smoothing spline) run forward and then back (Rauch-Tung-Striebel). Every strike reads its volatility off the
//!   smoothed smile, so a contract with no measurement of its own gets one from its neighbors, each weighted by
//!   how sure its own filter is.
//! * The stock's volatility from its 5-minute bars, through the crate's particle filter: each half hour's realized
//!   variance measures the variance, which drifts and can also jump (news, earnings), see ``stock_vol``.

use std::collections::{BTreeMap, HashMap};

use chrono::{Duration, NaiveDate, NaiveTime};
use kalman_filters::KalmanFilterBuilder;
use serde_json::{json, Value};

use crate::jv;
use crate::occ::parse_occ;
use crate::reprice::{self as rp, bs, expiry_time, implied_vol, years};
use crate::util::{ny_date, to_ny, Rng, Ts};

/// How fast a contract's volatility drifts on its own: relative, per square root of a trading year (about 6% of
/// its level a day).
pub const NU: f64 = 1.0;
/// The smallest error a measurement can have (in volatility, 0.3 points): even a one-cent spread isn't exact.
pub const MIN_SD: f64 = 0.003;
/// A trade's error when the contract has no quote to size it by (2 volatility points).
pub const TRADE_SD: f64 = 0.02;
/// The smile's stiffness: how fast its slope can change across log-moneyness (per unit of log-moneyness).
pub const SMILE_Q: f64 = 2.0;
/// The stock volatility filter's drift: variance of the log variance's change per half hour (besides its jumps).
pub const VOL_Q: f64 = 0.007;
/// The odds that a contract's volatility jumps (beyond its drift) in a trading day, and when a session opens (news
/// such as earnings lands overnight), and the jump's size (standard deviation, relative to the volatility).
pub const IV_JUMP_P: f64 = 0.02;
pub const IV_JUMP_P_OPEN: f64 = 0.1;
pub const IV_JUMP_SD: f64 = 0.3;
/// Contracts with no measurement for this long are dropped from the saved state.
pub const KEEP_DAYS: i64 = 10;

/// One contract's filter: volatility and its variance as of ``t``, and the times of the last quote and the last
/// trade it took in (milliseconds since 1970), so the same one is never counted twice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Track {
    pub iv: f64,
    pub var: f64,
    pub t: i64,
    pub tq: i64,
    pub tt: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Quote,
    Trade,
}

/// One measurement of a contract's volatility: at ``t`` (ms), with error variance ``r``.
#[derive(Clone, Debug)]
pub struct Obs {
    pub sym: String,
    pub t: i64,
    pub iv: f64,
    pub r: f64,
    pub kind: Kind,
}

pub type State = HashMap<String, Track>;

fn ms(t: &Ts) -> i64 {
    t.timestamp_millis()
}
fn from_ms(m: i64) -> Ts {
    chrono::DateTime::from_timestamp_millis(m).unwrap_or_default()
}

/// Volatility per volatility point: dPrice/dIV, numerically.
fn vega(s: f64, k: f64, t: f64, iv: f64, right: char) -> f64 {
    let h = 1e-3;
    (bs(s, k, t, iv + h, right) - bs(s, k, t, (iv - h).max(1e-4), right)) / (iv + h - (iv - h).max(1e-4))
}

/// The error variance, in volatility, of a price known to within ``half`` either side (a uniform spread).
fn spread_var(half: f64, vega: f64) -> f64 {
    let sd = if vega > 1e-9 { half / vega / 3f64.sqrt() } else { f64::INFINITY };
    sd.max(MIN_SD).powi(2)
}

/// A quote's measurement: the volatility its mid implies at the stock price ``s``, with the spread as its error.
pub fn quote_obs(sym: &str, bid: f64, ask: f64, s: f64, t: &Ts) -> Option<Obs> {
    let c = parse_occ(sym)?;
    if !(bid > 0.0 && ask >= bid && s > 0.0) || *t >= expiry_time(c.expiry) {
        return None;
    }
    let mid = (bid + ask) / 2.0;
    let yrs = years(t, c.expiry);
    let iv = implied_vol(mid, s, c.strike, yrs, c.right)?;
    let r = spread_var((ask - bid) / 2.0, vega(s, c.strike, yrs, iv, c.right));
    r.is_finite().then(|| Obs { sym: sym.into(), t: ms(t), iv, r, kind: Kind::Quote })
}

/// A trade's measurement: the volatility its price implies at the stock price ``s`` then; its error is the
/// contract's spread (``half``: half of it) when it has a quote, else ``TRADE_SD``.
pub fn trade_obs(sym: &str, p: f64, s: f64, t: &Ts, half: Option<f64>) -> Option<Obs> {
    let c = parse_occ(sym)?;
    if !(p > 0.0 && s > 0.0) || *t >= expiry_time(c.expiry) {
        return None;
    }
    let yrs = years(t, c.expiry);
    let iv = implied_vol(p, s, c.strike, yrs, c.right)?;
    let r = match half {
        Some(h) => spread_var(h, vega(s, c.strike, yrs, iv, c.right)),
        None => TRADE_SD * TRADE_SD,
    };
    r.is_finite().then(|| Obs { sym: sym.into(), t: ms(t), iv, r, kind: Kind::Trade })
}

/// The drift variance of a volatility ``iv`` from ``t0`` to ``t1`` (ms), on the trading-day clock.
fn drift(iv: f64, t0: i64, t1: i64) -> f64 {
    if t1 <= t0 {
        return 0.0;
    }
    let y = rp::trading_days(&from_ms(t0), &from_ms(t1)) / rp::TRADING_DAYS;
    (NU * iv).powi(2) * y
}

/// One scalar predict-and-update step, through the crate's linear filter.
fn step1(x: f64, p: f64, q: f64, z: f64, r: f64) -> Option<(f64, f64)> {
    let mut kf = KalmanFilterBuilder::new(1, 1)
        .initial_state(vec![x])
        .initial_covariance(vec![p])
        .transition_matrix(vec![1.0])
        .process_noise(vec![q.max(0.0)])
        .observation_matrix(vec![1.0])
        .measurement_noise(vec![r])
        .build()
        .ok()?;
    kf.predict();
    kf.update(&[z]).ok()?;
    let (x, p) = (kf.state()[0], kf.covariance()[0]);
    (x.is_finite() && p.is_finite() && p > 0.0).then_some((x, p))
}

/// The predict-and-update step with a possible jump: the volatility either drifts (variance ``q``) or also jumps
/// (variance ``q + jv``, with odds ``pj``). Each hypothesis is one ``step1``; they are weighed by how likely each
/// makes the measurement, and the mixture is collapsed back to one mean and variance. A measurement far from the
/// filter's volatility then moves it most of the way at once (an IV crush after earnings), while ordinary noise
/// moves it as before.
fn jump_step(x: f64, p: f64, q: f64, z: f64, r: f64, pj: f64, jv: f64) -> Option<(f64, f64)> {
    let a = step1(x, p, q, z, r)?;
    if !(pj > 0.0 && jv > 0.0) {
        return Some(a);
    }
    let b = step1(x, p, q + jv, z, r)?;
    let d = z - x;
    let like = |s: f64| (-d * d / (2.0 * s)).exp() / s.sqrt();
    let (l0, l1) = ((1.0 - pj) * like(p + q + r), pj * like(p + q + jv + r));
    let w = if l0 + l1 > 0.0 { l1 / (l0 + l1) } else { 1.0 };
    let m = (1.0 - w) * a.0 + w * b.0;
    let v = (1.0 - w) * (a.1 + (a.0 - m).powi(2)) + w * (b.1 + (b.0 - m).powi(2));
    (m.is_finite() && v.is_finite() && v > 0.0).then_some((m, v))
}

/// The odds that a contract's volatility jumped between two measurements (ms): ``IV_JUMP_P_OPEN`` when a session
/// opened in between (where earnings and other news land), else ``IV_JUMP_P`` a trading day, pro rata.
fn iv_jump_p(t0: i64, t1: i64) -> f64 {
    if t1 <= t0 {
        return 0.0;
    }
    let (a, b) = (from_ms(t0), from_ms(t1));
    let open = NaiveTime::from_hms_opt(9, 30, 0).unwrap();
    let opened = {
        let (da, db) = (ny_date(&a), ny_date(&b));
        let after_open = |t: &Ts| to_ny(t).time() >= open;
        (da != db && after_open(&b)) || (da == db && !after_open(&a) && after_open(&b)) || (db - da).num_days() > 1
    };
    if opened {
        IV_JUMP_P_OPEN
    } else {
        (IV_JUMP_P * rp::trading_days(&a, &b)).min(IV_JUMP_P_OPEN)
    }
}

/// Takes in new measurements, oldest first; one already taken in (by its time) is skipped. A measurement older
/// than the filter's latest is still used, without drift.
pub fn apply(state: &mut State, mut obs: Vec<Obs>) {
    obs.sort_by_key(|o| o.t);
    for o in obs {
        if !(o.iv.is_finite() && o.iv > 0.0 && o.r.is_finite() && o.r > 0.0) {
            continue;
        }
        match state.get_mut(&o.sym) {
            None => {
                let (tq, tt) = if o.kind == Kind::Quote { (o.t, 0) } else { (0, o.t) };
                state.insert(o.sym.clone(), Track { iv: o.iv, var: o.r, t: o.t, tq, tt });
            }
            Some(e) => {
                let seen = if o.kind == Kind::Quote { e.tq } else { e.tt };
                if o.t <= seen {
                    continue;
                }
                let q = drift(e.iv, e.t, o.t);
                let jv = (IV_JUMP_SD * e.iv).powi(2);
                if let Some((x, p)) = jump_step(e.iv, e.var, q, o.iv, o.r, iv_jump_p(e.t, o.t), jv) {
                    e.iv = x.max(1e-3);
                    e.var = p;
                }
                e.t = e.t.max(o.t);
                if o.kind == Kind::Quote { e.tq = o.t } else { e.tt = o.t }
            }
        }
    }
}

/// A contract's filtered volatility now, and its variance (grown by the drift since its last measurement).
pub fn now_est(e: &Track, now: &Ts) -> (f64, f64) {
    (e.iv, e.var + drift(e.iv, e.t, ms(now)))
}

/// Drops expired contracts and those with no measurement for ``KEEP_DAYS``.
pub fn prune(state: &mut State, now: &Ts) {
    let old = ms(&(*now - Duration::days(KEEP_DAYS)));
    state.retain(|sym, e| e.t >= old && parse_occ(sym).map(|c| expiry_time(c.expiry) > *now).unwrap_or(false));
}

/// The saved form: {symbol: [iv, var, t, tq, tt]}.
pub fn state_json(state: &State) -> Value {
    let mut m = serde_json::Map::new();
    let mut keys: Vec<&String> = state.keys().collect();
    keys.sort();
    for k in keys {
        let e = &state[k];
        m.insert(k.clone(), json!([e.iv, e.var, e.t, e.tq, e.tt]));
    }
    Value::Object(m)
}

pub fn state_from_json(v: Option<&Value>) -> State {
    let mut out = State::new();
    if let Some(Value::Object(o)) = v {
        for (k, a) in o {
            let a = jv::arr(Some(a));
            let f = |i: usize| a.get(i).and_then(|x| x.as_f64());
            if let (Some(iv), Some(var), Some(t)) = (f(0), f(1), f(2)) {
                if iv.is_finite() && iv > 0.0 && var.is_finite() && var > 0.0 {
                    out.insert(k.clone(), Track { iv, var, t: t as i64, tq: f(3).unwrap_or(0.0) as i64, tt: f(4).unwrap_or(0.0) as i64 });
                }
            }
        }
    }
    out
}

// ------------------------------------------------------------------------------------- smile
/// Smooths one smile: ``pts`` (log-moneyness, volatility, variance) in any order; returns (volatility, standard
/// error) at each of ``xs``. A level-and-slope state across log-moneyness (an integrated random walk), filtered
/// forward with the crate's linear filter, then smoothed back (Rauch-Tung-Striebel). None with no points.
pub fn smooth_smile(pts: &[(f64, f64, f64)], xs: &[f64]) -> Option<Vec<(f64, f64)>> {
    let pts: Vec<_> = pts.iter().copied().filter(|p| p.0.is_finite() && p.1.is_finite() && p.2.is_finite() && p.2 > 0.0).collect();
    if pts.is_empty() {
        return None;
    }
    // every node: its x, and the measurements there
    let mut nodes: BTreeMap<i64, (f64, Vec<(f64, f64)>)> = BTreeMap::new();
    let key = |x: f64| (x * 1e9).round() as i64;
    for &(x, v, r) in &pts {
        nodes.entry(key(x)).or_insert((x, vec![])).1.push((v, r));
    }
    for &x in xs {
        if x.is_finite() {
            nodes.entry(key(x)).or_insert((x, vec![]));
        }
    }
    let nodes: Vec<(f64, Vec<(f64, f64)>)> = nodes.into_values().collect();
    let mean = pts.iter().map(|p| p.1).sum::<f64>() / pts.len() as f64;
    let mut kf = KalmanFilterBuilder::new(2, 1)
        .initial_state(vec![mean, 0.0])
        .initial_covariance(vec![1.0, 0.0, 0.0, 4.0])
        .transition_matrix(vec![1.0, 0.0, 0.0, 1.0])
        .process_noise(vec![0.0, 0.0, 0.0, 0.0])
        .observation_matrix(vec![1.0, 0.0])
        .measurement_noise(vec![1.0])
        .build()
        .ok()?;
    // forward: (predicted x, P), (filtered x, P) at each node
    let n = nodes.len();
    let mut pred: Vec<([f64; 2], [f64; 4])> = Vec::with_capacity(n);
    let mut filt: Vec<([f64; 2], [f64; 4])> = Vec::with_capacity(n);
    let mut fs: Vec<f64> = Vec::with_capacity(n); // the step to each node
    let mut prev_x: Option<f64> = None;
    for (x, ms) in &nodes {
        let d = prev_x.map(|p| x - p).unwrap_or(0.0);
        prev_x = Some(*x);
        fs.push(d);
        kf.F = vec![1.0, d, 0.0, 1.0];
        let q = SMILE_Q;
        kf.Q = vec![q * d.powi(3) / 3.0, q * d * d / 2.0, q * d * d / 2.0, q * d];
        kf.predict();
        pred.push(([kf.x[0], kf.x[1]], [kf.P[0], kf.P[1], kf.P[2], kf.P[3]]));
        for &(v, r) in ms {
            kf.R = vec![r];
            kf.update(&[v]).ok()?;
        }
        filt.push(([kf.x[0], kf.x[1]], [kf.P[0], kf.P[1], kf.P[2], kf.P[3]]));
    }
    // back: x_s = x_f + C (x_s' - x_p'), P_s = P_f + C (P_s' - P_p') C^T, C = P_f F'^T P_p'^-1
    let mut sm = filt.clone();
    for i in (0..n.saturating_sub(1)).rev() {
        let (xf, pf) = filt[i];
        let (xp, pp) = pred[i + 1];
        let (xs, ps) = sm[i + 1];
        let d = fs[i + 1];
        // P_f F^T with F = [1 d; 0 1]: F^T = [1 0; d 1]
        let a = [pf[0] + pf[1] * d, pf[1], pf[2] + pf[3] * d, pf[3]];
        let det = pp[0] * pp[3] - pp[1] * pp[2];
        if !(det.abs() > 1e-300) {
            continue;
        }
        let inv = [pp[3] / det, -pp[1] / det, -pp[2] / det, pp[0] / det];
        let c = [a[0] * inv[0] + a[1] * inv[2], a[0] * inv[1] + a[1] * inv[3], a[2] * inv[0] + a[3] * inv[2], a[2] * inv[1] + a[3] * inv[3]];
        let dx = [xs[0] - xp[0], xs[1] - xp[1]];
        let x = [xf[0] + c[0] * dx[0] + c[1] * dx[1], xf[1] + c[2] * dx[0] + c[3] * dx[1]];
        let dp = [ps[0] - pp[0], ps[1] - pp[1], ps[2] - pp[2], ps[3] - pp[3]];
        // C dp C^T
        let m = [c[0] * dp[0] + c[1] * dp[2], c[0] * dp[1] + c[1] * dp[3], c[2] * dp[0] + c[3] * dp[2], c[2] * dp[1] + c[3] * dp[3]];
        let cpc = [m[0] * c[0] + m[1] * c[1], m[0] * c[2] + m[1] * c[3], m[2] * c[0] + m[3] * c[1], m[2] * c[2] + m[3] * c[3]];
        sm[i] = (x, [pf[0] + cpc[0], pf[1] + cpc[1], pf[2] + cpc[2], pf[3] + cpc[3]]);
    }
    let at: HashMap<i64, (f64, f64)> = nodes.iter().zip(&sm).map(|((x, _), (s, p))| (key(*x), (s[0], p[0].max(0.0).sqrt()))).collect();
    Some(xs.iter().map(|x| at.get(&key(*x)).copied().unwrap_or((f64::NAN, f64::NAN))).collect())
}

/// Each of ``syms``' volatility now and its standard error, read off its expiration's smoothed smile (every
/// tracked contract of that expiration taking part, each weighted by how sure its own filter is now).
/// ``spots``: underlying -> stock price now. A contract whose expiration has no tracked contract gets nothing.
pub fn estimates(state: &State, syms: &[String], spots: &HashMap<String, f64>, now: &Ts) -> HashMap<String, (f64, f64)> {
    let mut by_exp: HashMap<(String, NaiveDate), Vec<(f64, f64, f64)>> = HashMap::new();
    for (sym, e) in state {
        let Some(c) = parse_occ(sym) else { continue };
        let Some(&s) = spots.get(&c.underlying).filter(|s| **s > 0.0) else { continue };
        if expiry_time(c.expiry) <= *now {
            continue;
        }
        let (iv, var) = now_est(e, now);
        by_exp.entry((c.underlying, c.expiry)).or_default().push(((c.strike / s).ln(), iv, var));
    }
    let mut want: HashMap<(String, NaiveDate), Vec<(String, f64)>> = HashMap::new();
    for sym in syms {
        let Some(c) = parse_occ(sym) else { continue };
        let Some(&s) = spots.get(&c.underlying).filter(|s| **s > 0.0) else { continue };
        want.entry((c.underlying, c.expiry)).or_default().push((sym.clone(), (c.strike / s).ln()));
    }
    let mut out = HashMap::new();
    for (k, qs) in want {
        let Some(pts) = by_exp.get(&k) else { continue };
        let xs: Vec<f64> = qs.iter().map(|q| q.1).collect();
        let Some(v) = smooth_smile(pts, &xs) else { continue };
        for ((sym, _), (iv, sd)) in qs.into_iter().zip(v) {
            if iv.is_finite() && iv > 1e-3 && sd.is_finite() {
                out.insert(sym, (iv, sd));
            }
        }
    }
    out
}

/// Fair value from a filtered volatility: the Black-Scholes value at stock price ``s`` and its error (vega times
/// the volatility's standard error).
pub fn fair_value(sym: &str, s: f64, at: &Ts, iv: f64, sd: f64) -> Option<(f64, f64)> {
    let c = parse_occ(sym)?;
    let t = years(at, c.expiry);
    let v = bs(s, c.strike, t, iv, c.right);
    let band = vega(s, c.strike, t, iv, c.right) * sd;
    (v.is_finite() && band.is_finite()).then_some((v, band))
}

// ----------------------------------------------------------------------------- stock volatility
/// The stock's annualized volatility now from its 5-minute bars ([{t, c}], any order; regular sessions only), and
/// its relative standard error, through a particle filter (the crate's, seeded, so the same bars always give the
/// same answer). The state is the log variance of a 5-minute return. Each half hour's squared returns (the move
/// since the previous session's last bar counted in its session's first half hour) measure it with their exact
/// chi-square likelihood. Between half hours it drifts (a random walk), and it can also jump (``JUMP_SD``): with
/// odds ``JUMP_P`` each half hour and ``JUMP_P_OPEN`` at each session's open, where news such as earnings lands,
/// so a sudden change of pace is taken up at once instead of being averaged in slowly.
pub fn stock_vol(bars: &Value) -> Option<(f64, f64)> {
    let open = NaiveTime::from_hms_opt(9, 30, 0).unwrap();
    let close = NaiveTime::from_hms_opt(16, 0, 0).unwrap();
    let mut pts: Vec<(Ts, f64)> = jv::arr(Some(bars))
        .iter()
        .filter_map(|b| Some((rp::ts(&jv::s(b, "t"))?, jv::fpos(b, "c")?)))
        .filter(|(t, _)| {
            let n = to_ny(t).time();
            n >= open && n < close
        })
        .collect();
    pts.sort_by_key(|p| p.0);
    if pts.len() < 21 {
        return None;
    }
    // (session day, half hour) -> (sum of squared returns, count)
    let mut blocks: BTreeMap<(NaiveDate, u32), (f64, usize)> = BTreeMap::new();
    for w in pts.windows(2) {
        let r = (w[1].1 / w[0].1).ln();
        if !r.is_finite() {
            continue;
        }
        let t = to_ny(&w[1].0);
        let mins = (t.time() - open).num_minutes().max(0) as u32;
        let b = blocks.entry((ny_date(&w[1].0), mins / 30)).or_insert((0.0, 0));
        b.0 += r * r;
        b.1 += 1;
    }
    // each half hour: (a new session, mean squared return, count)
    let mut obs: Vec<(bool, f64, f64)> = vec![];
    let mut last_day = None;
    for ((day, _), (ss, n)) in blocks {
        if n == 0 || !(ss > 0.0) {
            continue;
        }
        obs.push((last_day.map(|d| d != day).unwrap_or(false), ss / n as f64, n as f64));
        last_day = Some(day);
    }
    let first = obs.first()?.1;
    let mut pf = kalman_filters::ParticleFilterBuilder::<f64>::new(1, PARTICLES)
        .initial_mean(vec![first.ln()])
        .initial_std(vec![1.0])
        .process_noise_std(vec![VOL_Q.sqrt()])
        .measurement_noise_std(vec![1.0])
        .dt(1.0)
        .seed(SEED)
        .build()
        .ok()?;
    // the jumps' own draws (the crate's process noise is Gaussian only): a fixed sequence, like the filter's seed
    let rng = std::cell::RefCell::new(Rng::new(SEED ^ 0x9e37_79b9_7f4a_7c15));
    for (i, &(new_day, m, n)) in obs.iter().enumerate() {
        if i > 0 {
            let p = if new_day { JUMP_P_OPEN } else { JUMP_P };
            pf.predict(|x, _| {
                let mut r = rng.borrow_mut();
                if r.u01() < p {
                    vec![x[0] + JUMP_SD * r.normal()]
                } else {
                    x.to_vec()
                }
            });
        }
        // n * m / e^h is chi-square with n degrees of freedom: the log likelihood of h, less its peak (at h = ln m)
        pf.update(&[m], |x, z| {
            let d = x[0] - z[0].ln();
            let ll = -(n / 2.0) * (d + (-d).exp() - 1.0);
            ll.exp()
        })
        .ok()?;
        if pf.effective_sample_size() < PARTICLES as f64 / 2.0 {
            pf.resample().ok()?;
        }
    }
    let (h, var) = (pf.mean()[0], pf.covariance()[0]);
    const PER_DAY: f64 = 78.0; // 5-minute returns in a session
    let vol = (h.exp() * PER_DAY * rp::TRADING_DAYS).sqrt();
    let rel = (var.max(0.0).sqrt() / 2.0).min(10.0);
    (vol.is_finite() && vol > 0.0).then_some((vol, rel))
}

thread_local! {
    /// ``stock_vol``'s answers by symbol, with the bars they came from (their count and last time): the engine
    /// builds the market several times a run, and the bars only change on a full refresh.
    static VOLS: std::cell::RefCell<HashMap<String, ((usize, String), Option<(f64, f64)>)>> = std::cell::RefCell::new(HashMap::new());
}

/// ``stock_vol`` for ``symbol``'s bars, worked out once for the same bars.
pub fn stock_vol_of(symbol: &str, bars: &Value) -> Option<(f64, f64)> {
    let a = jv::arr(Some(bars));
    let key = (a.len(), a.last().map(|b| jv::s(b, "t")).unwrap_or_default());
    if let Some(v) = VOLS.with(|c| c.borrow().get(symbol).filter(|(k, _)| *k == key).map(|(_, v)| *v)) {
        return v;
    }
    let v = stock_vol(bars);
    VOLS.with(|c| c.borrow_mut().insert(symbol.to_string(), (key, v)));
    v
}

/// The particle filter's size, and its seed.
const PARTICLES: usize = 1000;
const SEED: u64 = 20_261_207;
/// The odds that the stock's pace jumps in a half hour, at a session's open, and the jump's size (standard
/// deviation of the log variance's change: about a 1.6-fold change of volatility).
pub const JUMP_P: f64 = 0.01;
pub const JUMP_P_OPEN: f64 = 0.08;
pub const JUMP_SD: f64 = 1.0;

// ------------------------------------------------------------------------------- the engine's run
thread_local! {
    /// The filters, kept between runs of the engine (the web app keeps one running) and handed back to the app to
    /// save (``merge``, ``saved``).
    static STATE: std::cell::RefCell<State> = std::cell::RefCell::new(State::new());
}

/// Takes in filters the app saved: each contract's newer one (by the time of its last measurement) is kept.
pub fn merge(v: Option<&Value>) {
    let incoming = state_from_json(v);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        for (k, e) in incoming {
            match s.get(&k) {
                Some(cur) if cur.t >= e.t => {}
                _ => {
                    s.insert(k, e);
                }
            }
        }
    });
}

/// The filters to save, expired and long-unmeasured contracts dropped.
pub fn saved(now: &Ts) -> Value {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        prune(&mut s, now);
        state_json(&s)
    })
}

/// Feeds every new quote (``snapshots``: contract -> Alpaca snapshot) and trade (``trades``: contract -> {p, t},
/// with the stock's 1-minute ``bars`` for its price then, as for ``rp::trade_ivs``) into the filters, and returns
/// each of ``want``'s volatility now with its standard error (see ``estimates``). A quote counts only when it
/// is from within a few minutes of the stock price it is solved at (now while the market is open, the close after).
pub fn run(m: &rp::Market, snapshots: &Value, bars: &Value, trades: &Value, want: &[String], now: &Ts) -> HashMap<String, (f64, f64)> {
    let mut obs = vec![];
    let mut half: HashMap<String, f64> = HashMap::new();
    if let Some(o) = snapshots.as_object() {
        for (sym, snap) in o {
            let Some(c) = parse_occ(sym) else { continue };
            let Some(u) = m.underlyings.get(&c.underlying) else { continue };
            let q = snap.get("latestQuote").unwrap_or(&Value::Null);
            let (Some(b), Some(a), Some(t)) = (jv::fpos(q, "bp"), jv::fpos(q, "ap"), rp::ts(&jv::s(q, "t"))) else { continue };
            if a < b {
                continue;
            }
            half.insert(sym.clone(), (a - b) / 2.0);
            let at = if m.is_open { Some(m.asof) } else { u.close_time };
            let Some(s) = u.refp else { continue };
            if at.map(|x| (x - t).num_minutes().abs() > 15).unwrap_or(true) {
                continue;
            }
            obs.extend(quote_obs(sym, b, a, s, &t));
        }
    }
    for (sym, _, tp) in rp::trade_prices(m, bars, trades) {
        if let Some((t, p, s0)) = tp {
            obs.extend(trade_obs(&sym, p, s0, &t, half.get(&sym).copied()));
        }
    }
    let spots: HashMap<String, f64> = m.underlyings.iter().filter_map(|(k, u)| Some((k.clone(), u.spot?))).collect();
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        apply(&mut s, obs);
        estimates(&s, want, &spots, now)
    })
}

/// The Strategy explorer's request: {now: ms, spots: {underlying: price}, quotes: [[contract, bid, ask, time, stock
/// price]], trades: [[contract, price, time, stock price then]], want: [contract], kf: saved filters}. The
/// measurements go into the filters (this page's own, merged with ``kf``); the answer is {est: {contract: [iv,
/// standard error]}, kf: the filters to save}.
pub fn chain(req: &Value) -> Value {
    merge(req.get("kf"));
    let now = req.get("now").and_then(|v| v.as_f64()).map(|m| from_ms(m as i64)).unwrap_or_default();
    let mut half: HashMap<String, f64> = HashMap::new();
    let mut obs = vec![];
    for q in jv::arr(req.get("quotes")) {
        let a = jv::arr(Some(q));
        let (Some(sym), Some(b), Some(k), Some(t), Some(s)) = (a.first().and_then(|v| v.as_str()), a.get(1).and_then(|v| v.as_f64()), a.get(2).and_then(|v| v.as_f64()), a.get(3).and_then(|v| v.as_str()).and_then(rp::ts), a.get(4).and_then(|v| v.as_f64())) else { continue };
        if k >= b {
            half.insert(sym.to_string(), (k - b) / 2.0);
        }
        obs.extend(quote_obs(sym, b, k, s, &t));
    }
    for q in jv::arr(req.get("trades")) {
        let a = jv::arr(Some(q));
        let (Some(sym), Some(p), Some(t), Some(s)) = (a.first().and_then(|v| v.as_str()), a.get(1).and_then(|v| v.as_f64()), a.get(2).and_then(|v| v.as_str()).and_then(rp::ts), a.get(3).and_then(|v| v.as_f64())) else { continue };
        obs.extend(trade_obs(sym, p, s, &t, half.get(sym).copied()));
    }
    let spots: HashMap<String, f64> = jv::obj(req.get("spots")).map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_f64()?))).collect()).unwrap_or_default();
    let want: Vec<String> = jv::arr(req.get("want")).iter().filter_map(|v| v.as_str().map(String::from)).collect();
    let est = STATE.with(|s| {
        let mut s = s.borrow_mut();
        apply(&mut s, obs);
        estimates(&s, &want, &spots, &now)
    });
    let est: serde_json::Map<String, Value> = est.into_iter().map(|(k, (iv, sd))| (k, json!([iv, sd]))).collect();
    json!({"est": est, "kf": saved(&now)})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::from_ny;
    use crate::util::date_ymd;

    fn sym(k: f64, r: char) -> String {
        format!("XYZ270115{}{:08}", r, (k * 1000.0).round() as i64)
    }

    #[test]
    fn quote_error_follows_spread() {
        let t = from_ny(date_ymd(2026, 12, 1), 12, 0, 0);
        let s = 100.0;
        let k = 100.0;
        let p = bs(s, k, years(&t, date_ymd(2027, 1, 15)), 0.3, 'C');
        let tight = quote_obs(&sym(k, 'C'), p - 0.05, p + 0.05, s, &t).unwrap();
        let wide = quote_obs(&sym(k, 'C'), p - 1.0, p + 1.0, s, &t).unwrap();
        assert!((tight.iv - 0.3).abs() < 1e-3, "{}", tight.iv);
        assert!(wide.r > 100.0 * tight.r);
    }

    #[test]
    fn tight_quotes_outweigh_wide_ones() {
        let t0 = from_ny(date_ymd(2026, 12, 1), 10, 0, 0);
        let mut st = State::new();
        let s = sym(100.0, 'C');
        let mk = |m: i64, iv: f64, sd: f64| Obs { sym: s.clone(), t: ms(&(t0 + Duration::minutes(m))), iv, r: sd * sd, kind: Kind::Quote };
        apply(&mut st, vec![mk(0, 0.30, 0.005), mk(1, 0.50, 0.10), mk(2, 0.30, 0.005)]);
        let e = st[&s];
        assert!((e.iv - 0.30).abs() < 0.01, "{}", e.iv);
        // the same quote again is not counted twice
        let before = st[&s];
        apply(&mut st, vec![mk(2, 0.30, 0.005)]);
        assert_eq!(st[&s], before);
        // the state round-trips
        assert_eq!(state_from_json(Some(&state_json(&st)))[&s], st[&s]);
    }

    #[test]
    fn iv_follows_a_crush_at_the_open() {
        // days of wide quotes at 40%, then the next session's first quotes at 25% (after earnings): the jump-aware
        // filter is most of the way there after a few, where drift alone would still be far off
        let s = sym(100.0, 'C');
        let mut obs = vec![];
        for d in 1..=4u32 {
            for h in 10..16 {
                obs.push(Obs { sym: s.clone(), t: ms(&from_ny(date_ymd(2026, 11, d + 1), h, 0, 0)), iv: 0.40, r: 0.05f64.powi(2), kind: Kind::Quote });
            }
        }
        let mut st = State::new();
        apply(&mut st, obs);
        let crush: Vec<Obs> = (0..3).map(|m| Obs { sym: s.clone(), t: ms(&from_ny(date_ymd(2026, 11, 6), 9, 31 + m, 0)), iv: 0.25, r: 0.05f64.powi(2), kind: Kind::Quote }).collect();
        apply(&mut st, crush.clone());
        let jumped = st[&s].iv;
        assert!(jumped < 0.31, "{}", jumped);
        // the same quotes without jumps: a plain Kalman filter lags well behind
        let mut x = (0.40, 0.0004);
        for o in &crush {
            x = step1(x.0, x.1, drift(x.0, 0, 3_600_000 * 17), o.iv, o.r).unwrap();
        }
        assert!(x.0 > jumped + 0.03, "{} vs {}", x.0, jumped);
        // ordinary noise around a level barely moves it
        let mut st2 = State::new();
        apply(&mut st2, vec![Obs { sym: s.clone(), t: ms(&from_ny(date_ymd(2026, 12, 1), 10, 0, 0)), iv: 0.30, r: 1e-4, kind: Kind::Quote }]);
        apply(&mut st2, vec![Obs { sym: s.clone(), t: ms(&from_ny(date_ymd(2026, 12, 1), 10, 1, 0)), iv: 0.33, r: 0.05f64.powi(2), kind: Kind::Quote }]);
        assert!((st2[&s].iv - 0.30).abs() < 0.005, "{}", st2[&s].iv);
    }

    #[test]
    fn smile_fills_a_gap() {
        let pts: Vec<(f64, f64, f64)> = [-0.2, -0.1, 0.1, 0.2].iter().map(|&x: &f64| (x, 0.3 - 0.2 * x, 1e-4)).collect();
        let v = smooth_smile(&pts, &[0.0, -0.1]).unwrap();
        assert!((v[0].0 - 0.3).abs() < 0.01, "{:?}", v);
        assert!((v[1].0 - 0.32).abs() < 0.01, "{:?}", v);
        assert!(v[0].1 > 0.0 && v[0].1 < 0.05);
    }

    #[test]
    fn stock_vol_recovers_a_known_level() {
        // 10 sessions of 5-minute bars with returns of a known size: alternating up and down
        let sd = 0.25 / (78.0 * 252.0f64).sqrt();
        let mut bars = vec![];
        let mut p = 100.0;
        let mut sign = 1.0;
        for d in 1..=12u32 {
            let day = date_ymd(2026, 11, d + 2);
            if !rp::is_trading_day(day) {
                continue;
            }
            for i in 0..78 {
                let t = from_ny(day, 9, 30, 0) + Duration::minutes(5 * i);
                p *= (sign * sd).exp();
                sign = -sign;
                bars.push(json!({"t": t.to_rfc3339(), "c": p}));
            }
        }
        let (v, _) = stock_vol(&Value::Array(bars.clone())).unwrap();
        assert!((v - 0.25).abs() < 0.25 * 0.1, "{}", v);
        // the same bars give the same answer (the filter is seeded)
        assert_eq!(stock_vol(&Value::Array(bars)).unwrap().0, v);
    }

    #[test]
    fn stock_vol_follows_a_jump_at_the_open() {
        // sessions at 20% volatility, then the first hour of one at 60%: the estimate has moved most of the way
        // already (without the jumps, a random walk alone, it gets about a third of the way)
        let mut bars = vec![];
        let mut p = 100.0;
        let mut sign = 1.0;
        let days: Vec<_> = (1..=12u32).map(|d| date_ymd(2026, 11, d + 2)).filter(|d| rp::is_trading_day(*d)).collect();
        for (k, day) in days.iter().enumerate() {
            let vol = if k + 1 == days.len() { 0.60 } else { 0.20 };
            let sd = vol / (78.0 * 252.0f64).sqrt();
            for i in 0..if k + 1 == days.len() { 12 } else { 78 } {
                let t = from_ny(*day, 9, 30, 0) + Duration::minutes(5 * i);
                p *= (sign * sd).exp();
                sign = -sign;
                bars.push(json!({"t": t.to_rfc3339(), "c": p}));
            }
        }
        let (v, _) = stock_vol(&Value::Array(bars)).unwrap();
        assert!(v > 0.45 && v < 0.65, "{}", v);
    }
}
