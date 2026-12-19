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
//! * Each expiration's whole smile, through the crate's ensemble Kalman filter (``Smile``): a quote at one strike
//!   moves its neighbors too, and every contract reads its volatility off it.
//! * The stock's volatility from its 5-minute bars, through the crate's particle filter: each half hour's realized
//!   variance measures the variance, which drifts and can also jump (news, earnings), see ``stock_vol``.

use std::collections::{BTreeMap, HashMap};

use chrono::{Duration, NaiveDate};
use kalman_filters::{EnsembleKalmanFilter, EnsembleKalmanFilterBuilder, KalmanFilterBuilder, NonlinearSystem};
use serde_json::{json, Value};

use crate::hours;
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
/// How much each new quote counts in a contract's half spread and its quotes' surprise (an exponential average).
pub const QUOTE_W: f64 = 0.1;
/// Contracts with no measurement for this long are dropped from the saved state.
pub const KEEP_DAYS: i64 = 10;

/// One contract's filter: volatility and its variance as of ``t``, and the times of the last quote and the last
/// trade it took in (milliseconds since 1970), so the same one is never counted twice. And how its quotes move:
/// its half spread (dollars, ``hs``) and how far its quotes' mids stray from the filter (``wv``: the variance, in
/// volatility, of a quote's surprise), both followed from quote to quote (``QUOTE_W``); 0 before any quote.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Track {
    pub iv: f64,
    pub var: f64,
    pub t: i64,
    pub tq: i64,
    pub tt: i64,
    pub hs: f64,
    pub wv: f64,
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
    /// a quote's half spread (dollars); 0 for a trade
    pub half: f64,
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
use crate::reprice::vega;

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
    let r = spread_var((ask - bid) / 2.0, vega(s, c.strike, yrs, iv));
    r.is_finite().then(|| Obs { sym: sym.into(), t: ms(t), iv, r, half: (ask - bid) / 2.0, kind: Kind::Quote })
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
        Some(h) => spread_var(h, vega(s, c.strike, yrs, iv)),
        None => TRADE_SD * TRADE_SD,
    };
    r.is_finite().then(|| Obs { sym: sym.into(), t: ms(t), iv, r, half: 0.0, kind: Kind::Trade })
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
    let open = hours::open_time();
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
/// than the filter's latest is still used, without drift. Returns the measurements taken in.
pub fn apply(state: &mut State, mut obs: Vec<Obs>) -> Vec<Obs> {
    obs.sort_by_key(|o| o.t);
    let mut taken = vec![];
    for o in obs {
        if !(o.iv.is_finite() && o.iv > 0.0 && o.r.is_finite() && o.r > 0.0) {
            continue;
        }
        match state.get_mut(&o.sym) {
            None => {
                let (tq, tt) = if o.kind == Kind::Quote { (o.t, 0) } else { (0, o.t) };
                let (hs, wv) = if o.kind == Kind::Quote { (o.half, o.r) } else { (0.0, 0.0) };
                state.insert(o.sym.clone(), Track { iv: o.iv, var: o.r, t: o.t, tq, tt, hs, wv });
                taken.push(o);
            }
            Some(e) => {
                let seen = if o.kind == Kind::Quote { e.tq } else { e.tt };
                if o.t <= seen {
                    continue;
                }
                let q = drift(e.iv, e.t, o.t);
                if o.kind == Kind::Quote {
                    let w = if e.tq == 0 { 1.0 } else { QUOTE_W };
                    e.hs += w * (o.half - e.hs);
                    e.wv += w * ((o.iv - e.iv).powi(2) - e.wv);
                }
                let jv = (IV_JUMP_SD * e.iv).powi(2);
                if let Some((x, p)) = jump_step(e.iv, e.var, q, o.iv, o.r, iv_jump_p(e.t, o.t), jv) {
                    e.iv = x.max(1e-3);
                    e.var = p;
                }
                e.t = e.t.max(o.t);
                if o.kind == Kind::Quote { e.tq = o.t } else { e.tt = o.t }
                taken.push(o);
            }
        }
    }
    taken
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

/// The saved form: {symbol: [iv, var, t, tq, tt, hs, wv]} (the last two newer: an older save has none).
pub fn state_json(state: &State) -> Value {
    let mut m = serde_json::Map::new();
    let mut keys: Vec<&String> = state.keys().collect();
    keys.sort();
    for k in keys {
        let e = &state[k];
        m.insert(k.clone(), json!([e.iv, e.var, e.t, e.tq, e.tt, e.hs, e.wv]));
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
                    out.insert(k.clone(), Track { iv, var, t: t as i64, tq: f(3).unwrap_or(0.0) as i64, tt: f(4).unwrap_or(0.0) as i64, hs: f(5).unwrap_or(0.0), wv: f(6).unwrap_or(0.0) });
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

// ------------------------------------------------------------------------------ the whole smile
/// One expiration's smile followed as a whole, through the crate's ensemble Kalman filter: the state is the
/// volatility at each of its strikes, and each ensemble member is one possible smile, smooth across strikes (a
/// level, a slope and a little of each strike's own), so a quote at one strike moves its neighbors too, more the
/// nearer they are (the update is localized in log-moneyness, ``SMILE_LOC``), and they stay moved. Between
/// measurements every member drifts as a contract's filter does (``NU``), again smoothly across strikes. It is
/// started from the contracts' own filters (``smooth_smile``) and kept for as long as the page is open.
pub struct Smile {
    ks: Vec<f64>,
    enkf: EnsembleKalmanFilter<f64, AtStrike>,
    t: i64,
    rng: Rng,
}

/// The ensemble filter's system: ``n`` strikes, the volatility unchanged by the forecast (the drift is added to
/// the members directly, smoothly across strikes), and a measurement of the strike at index ``at``.
pub struct AtStrike {
    n: usize,
    at: usize,
}

impl NonlinearSystem<f64> for AtStrike {
    fn state_transition(&self, s: &[f64], _: Option<&[f64]>, _: f64) -> Vec<f64> {
        s.to_vec()
    }
    fn measurement(&self, s: &[f64]) -> Vec<f64> {
        vec![s[self.at]]
    }
    fn state_jacobian(&self, _: &[f64], _: Option<&[f64]>, _: f64) -> Vec<f64> {
        (0..self.n * self.n).map(|i| if i % (self.n + 1) == 0 { 1.0 } else { 0.0 }).collect()
    }
    fn measurement_jacobian(&self, _: &[f64]) -> Vec<f64> {
        (0..self.n).map(|i| if i == self.at { 1.0 } else { 0.0 }).collect()
    }
    fn state_dim(&self) -> usize {
        self.n
    }
    fn measurement_dim(&self) -> usize {
        1
    }
}

/// The ensemble's size, how far a measurement reaches across strikes (in log-moneyness, where its pull reaches
/// zero), and the share of a member's spread that is each strike's own rather than the smile's level and slope.
pub const SMILE_MEMBERS: usize = 48;
pub const SMILE_LOC: f64 = 0.3;
const SMILE_OWN: f64 = 0.35;

/// A smooth random shape across log-moneyness ``xs``: unit variance at every point, mostly a common level and
/// slope (``SMILE_OWN`` of each point's own), for the members' spread and drift.
fn smooth_noise(xs: &[f64], rng: &mut Rng) -> Vec<f64> {
    let (a, b) = (rng.normal(), rng.normal());
    let lev = 1.0 - SMILE_OWN * SMILE_OWN;
    xs.iter()
        .map(|x| {
            let s = x / SMILE_LOC;
            let raw = lev.sqrt() * (a + b * s) + SMILE_OWN * rng.normal();
            raw / (lev * (1.0 + s * s) + SMILE_OWN * SMILE_OWN).sqrt()
        })
        .collect()
}

impl Smile {
    /// A smile at strikes ``ks`` (in order) with volatility ``mean`` and standard error ``sd`` there, as of ``t``.
    fn new(ks: Vec<f64>, mean: &[f64], sd: &[f64], spot: f64, t: i64, seed: u64) -> Option<Smile> {
        let n = ks.len();
        if n == 0 {
            return None;
        }
        let mut enkf = EnsembleKalmanFilterBuilder::new(AtStrike { n, at: 0 })
            .initial_mean(mean.to_vec())
            .initial_spread(vec![0.0; n])
            .ensemble_size(SMILE_MEMBERS)
            .process_noise(vec![0.0; n * n])
            .measurement_noise(vec![1.0])
            .inflation_factor(1.0)
            .localization_radius(SMILE_LOC)
            .dt(1.0)
            .seed(seed)
            .build()
            .ok()?;
        let mut rng = Rng::new(seed ^ 0x5eed);
        let xs: Vec<f64> = ks.iter().map(|k| (k / spot).ln()).collect();
        for j in 0..SMILE_MEMBERS {
            let z = smooth_noise(&xs, &mut rng);
            for i in 0..n {
                enkf.ensemble[i * SMILE_MEMBERS + j] = (mean[i] + sd[i] * z[i]).max(1e-3);
            }
        }
        Some(Smile { ks, enkf, t, rng })
    }

    /// Every member's volatility at strike ``k``: straight between the strikes either side, flat beyond them.
    fn member_at(&self, j: usize, k: f64) -> f64 {
        let m = SMILE_MEMBERS;
        let at = |i: usize| self.enkf.ensemble[i * m + j];
        let i = self.ks.partition_point(|x| *x < k);
        if i == 0 {
            return at(0);
        }
        if i >= self.ks.len() {
            return at(self.ks.len() - 1);
        }
        let (k0, k1) = (self.ks[i - 1], self.ks[i]);
        let w = if k1 > k0 { (k - k0) / (k1 - k0) } else { 0.0 };
        at(i - 1) * (1.0 - w) + at(i) * w
    }

    /// Adds strikes it doesn't have yet, each member read across from its neighbors.
    fn add_strikes(&mut self, more: &[f64], spot: f64) {
        let mut ks = self.ks.clone();
        ks.extend(more.iter().copied().filter(|k| !self.ks.iter().any(|x| (x - k).abs() < 1e-9)));
        if ks.len() == self.ks.len() {
            return;
        }
        ks.sort_by(|a, b| a.total_cmp(b));
        ks.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
        let n = ks.len();
        let m = SMILE_MEMBERS;
        let mut ens = vec![0.0; n * m];
        for (i, k) in ks.iter().enumerate() {
            for j in 0..m {
                ens[i * m + j] = self.member_at(j, *k);
            }
        }
        let mean: Vec<f64> = (0..n).map(|i| ens[i * m..(i + 1) * m].iter().sum::<f64>() / m as f64).collect();
        let seed = self.rng.u64();
        if let Some(mut s) = Smile::new(ks, &mean, &vec![0.0; n], spot, self.t, seed) {
            s.enkf.ensemble = ens;
            s.rng = std::mem::replace(&mut self.rng, Rng::new(0));
            *self = s;
        }
    }

    /// Lets every member drift on to ``t1`` (ms).
    fn drift_to(&mut self, t1: i64, spot: f64) {
        if t1 <= self.t {
            return;
        }
        let y = rp::trading_days(&from_ms(self.t), &from_ms(t1)) / rp::TRADING_DAYS;
        self.t = t1;
        if !(y > 0.0) {
            return;
        }
        let xs: Vec<f64> = self.ks.iter().map(|k| (k / spot).ln()).collect();
        let m = SMILE_MEMBERS;
        for j in 0..m {
            let z = smooth_noise(&xs, &mut self.rng);
            for (i, zi) in z.iter().enumerate() {
                let v = &mut self.enkf.ensemble[i * m + j];
                *v = (*v * (1.0 + NU * y.sqrt() * zi)).max(1e-3);
            }
        }
    }

    /// Takes in one measurement of the volatility at strike ``k``.
    fn take(&mut self, k: f64, o: &Obs, spot: f64) {
        let Some(i) = self.ks.iter().position(|x| (x - k).abs() < 1e-9) else { return };
        self.drift_to(o.t, spot);
        let xs: Vec<f64> = self.ks.iter().map(|k| (k / spot).ln()).collect();
        self.enkf.system.at = i;
        self.enkf.R = vec![o.r];
        if self.enkf.update_localized(&[o.iv], &xs, &[xs[i]]).is_ok() {
            for v in self.enkf.ensemble.iter_mut() {
                *v = v.max(1e-3);
            }
        }
    }

    /// The volatility at strike ``k`` as of ``now`` and its standard error (the members' spread, grown by the
    /// drift since the last measurement).
    fn at(&self, k: f64, now: &Ts) -> Option<(f64, f64)> {
        let m = SMILE_MEMBERS;
        let v: Vec<f64> = (0..m).map(|j| self.member_at(j, k)).collect();
        let mean = v.iter().sum::<f64>() / m as f64;
        let var = v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (m - 1) as f64;
        let sd = (var + drift(mean, self.t, ms(now))).sqrt();
        (mean.is_finite() && mean > 1e-3 && sd.is_finite()).then_some((mean, sd))
    }
}

type SmileKey = (String, NaiveDate);

thread_local! {
    /// Each expiration's smile (see ``Smile``), for as long as the page is open.
    static SMILES: std::cell::RefCell<HashMap<SmileKey, Smile>> = std::cell::RefCell::new(HashMap::new());
}

/// A smile started from the contracts' own filters of that expiration (``smooth_smile``), at their strikes and
/// ``more``; None when none of them is tracked.
fn smile_from_tracks(state: &State, key: &SmileKey, more: &[f64], spot: f64) -> Option<Smile> {
    let mut t0 = 0;
    let mut tracked: Vec<(f64, &Track)> = vec![];
    for (sym, e) in state {
        let Some(c) = parse_occ(sym) else { continue };
        if c.underlying == key.0 && c.expiry == key.1 {
            tracked.push((c.strike, e));
            t0 = t0.max(e.t);
        }
    }
    if tracked.is_empty() {
        return None;
    }
    let at = from_ms(t0);
    let pts: Vec<(f64, f64, f64)> = tracked.iter().map(|(k, e)| {
        let (iv, var) = now_est(e, &at);
        ((k / spot).ln(), iv, var)
    }).collect();
    let mut ks: Vec<f64> = tracked.iter().map(|t| t.0).chain(more.iter().copied()).collect();
    ks.sort_by(|a, b| a.total_cmp(b));
    ks.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    let xs: Vec<f64> = ks.iter().map(|k| (k / spot).ln()).collect();
    let v = smooth_smile(&pts, &xs)?;
    let ok = |x: f64| x.is_finite() && x > 0.0;
    let fallback = pts.iter().map(|p| p.1).sum::<f64>() / pts.len() as f64;
    let mean: Vec<f64> = v.iter().map(|p| if ok(p.0) { p.0 } else { fallback }).collect();
    let sd: Vec<f64> = v.iter().map(|p| if ok(p.1) { p.1 } else { 0.05 }).collect();
    let seed = u64::from_str_radix(&crate::util::sha1_hex(&format!("{} {}", key.0, key.1))[..12], 16).unwrap_or(SEED);
    Smile::new(ks, &mean, &sd, spot, t0, seed)
}

/// Takes ``obs`` into the contracts' filters (``apply``) and each expiration's smile (``Smile``), and returns each
/// of ``syms``' volatility now and its standard error, read off its expiration's smile. ``spots``: underlying ->
/// stock price now. A contract whose expiration has no tracked contract gets nothing.
pub fn update(state: &mut State, obs: Vec<Obs>, syms: &[String], spots: &HashMap<String, f64>, now: &Ts) -> HashMap<String, (f64, f64)> {
    let spot_of = |u: &str| spots.get(u).copied().filter(|s| *s > 0.0);
    // the strikes wanted or measured in each expiration
    let mut strikes: HashMap<SmileKey, Vec<f64>> = HashMap::new();
    for sym in syms.iter().chain(obs.iter().map(|o| &o.sym)) {
        if let Some(c) = parse_occ(sym) {
            if expiry_time(c.expiry) > *now {
                strikes.entry((c.underlying, c.expiry)).or_default().push(c.strike);
            }
        }
    }
    SMILES.with(|sm| {
        let mut sm = sm.borrow_mut();
        // a smile not followed yet starts from the filters as they were before these measurements
        for (key, ks) in &strikes {
            let Some(s) = spot_of(&key.0) else { continue };
            if !sm.contains_key(key) {
                if let Some(x) = smile_from_tracks(state, key, ks, s) {
                    sm.insert(key.clone(), x);
                }
            } else if let Some(x) = sm.get_mut(key) {
                x.add_strikes(ks, s);
            }
        }
        let had: std::collections::HashSet<SmileKey> = sm.keys().cloned().collect();
        let taken = apply(state, obs);
        for o in &taken {
            let Some(c) = parse_occ(&o.sym) else { continue };
            let (Some(s), Some(x)) = (spot_of(&c.underlying), sm.get_mut(&(c.underlying.clone(), c.expiry))) else { continue };
            x.take(c.strike, o, s);
        }
        // an expiration seen for the first time starts from the filters these measurements started
        for (key, ks) in &strikes {
            let Some(s) = spot_of(&key.0) else { continue };
            if !had.contains(key) {
                if let Some(x) = smile_from_tracks(state, key, ks, s) {
                    sm.insert(key.clone(), x);
                }
            }
        }
        sm.retain(|k, _| expiry_time(k.1) > *now);
        let mut out = HashMap::new();
        for sym in syms {
            let Some(c) = parse_occ(sym) else { continue };
            if let Some(v) = sm.get(&(c.underlying, c.expiry)).and_then(|x| x.at(c.strike, now)) {
                out.insert(sym.clone(), v);
            }
        }
        out
    })
}

/// Fair value from a filtered volatility: the Black-Scholes value at stock price ``s`` and its error (vega times
/// the volatility's standard error).
pub fn fair_value(sym: &str, s: f64, at: &Ts, iv: f64, sd: f64) -> Option<(f64, f64)> {
    let c = parse_occ(sym)?;
    let t = years(at, c.expiry);
    let v = bs(s, c.strike, t, iv, c.right);
    let band = vega(s, c.strike, t, iv) * sd;
    (v.is_finite() && band.is_finite()).then_some((v, band))
}

// ----------------------------------------------------------------------------- stock volatility
/// The stock's half hours from its 5-minute bars ([{t, c}], any order; regular sessions only): each one's mean
/// squared return over its time of day's usual share of the day's pace, its count, and whether it opens a session;
/// and the gaps between sessions (``Gap``), which the half hours leave out. None with too few bars.
fn half_hours(bars: &Value) -> Option<(Vec<(bool, f64, f64)>, Vec<Gap>, Vec<f64>)> {
    half_hours_of(&regular_closes(bars))
}

/// A gap between sessions in the bars: the squared log move from a session's last close to the next one's first, and
/// whether the break was a weekend or holiday.
type Gap = (f64, bool);

/// The regular-hours closes of 5-minute bars ([{t, c}], any order), oldest first: what the stock filter reads.
pub fn regular_closes(bars: &Value) -> Vec<(Ts, f64)> {
    let mut pts: Vec<(Ts, f64)> = jv::arr(Some(bars))
        .iter()
        .filter_map(|b| Some((rp::ts(&jv::s(b, "t"))?, jv::fpos(b, "c")?)))
        .filter(|(t, _)| hours::in_regular_hours(t))
        .collect();
    pts.sort_by_key(|p| p.0);
    pts
}

/// ``half_hours`` from regular-hours closes, oldest first (``regular_closes``).
fn half_hours_of(pts: &[(Ts, f64)]) -> Option<(Vec<(bool, f64, f64)>, Vec<Gap>, Vec<f64>)> {
    let open = hours::open_time();
    if pts.len() < 21 {
        return None;
    }
    // (session day, half hour) -> (sum of squared returns, count)
    let mut blocks: BTreeMap<(NaiveDate, u32), (f64, usize)> = BTreeMap::new();
    let mut gaps: Vec<Gap> = vec![];
    for w in pts.windows(2) {
        let r = (w[1].1 / w[0].1).ln();
        if !r.is_finite() {
            continue;
        }
        // the move across a break between sessions is the gap's, not the session's pace
        let (d0, d1) = (ny_date(&w[0].0), ny_date(&w[1].0));
        if d0 != d1 {
            gaps.push((r * r, hours::next_trading_day(d0) != d1 || (d1 - d0).num_days() > 1));
            continue;
        }
        let t = to_ny(&w[1].0);
        let mins = (t.time() - open).num_minutes().max(0) as u32;
        let b = blocks.entry((ny_date(&w[1].0), mins / 30)).or_insert((0.0, 0));
        b.0 += r * r;
        b.1 += 1;
    }
    // the time of day's own pace: each half hour's mean squared return over the days, over all half hours' (the open
    // and the close busier, midday quieter), shrunk toward 1 where few days show it; each
    // half hour is measured against it, so the filter follows the stock's pace and not the clock
    let mut by_slot: BTreeMap<u32, (f64, f64)> = BTreeMap::new();
    for ((_, slot), (ss, n)) in &blocks {
        if *n > 0 {
            let e = by_slot.entry(*slot).or_insert((0.0, 0.0));
            e.0 += ss / *n as f64;
            e.1 += 1.0;
        }
    }
    let all = by_slot.values().map(|x| x.0).sum::<f64>() / by_slot.values().map(|x| x.1).sum::<f64>().max(1.0);
    let factor = |slot: u32| -> f64 {
        match by_slot.get(&slot) {
            Some(&(sum, k)) if all > 0.0 => ((sum + SLOT_SHRINK * all) / (k + SLOT_SHRINK) / all).clamp(0.2, 5.0),
            _ => 1.0,
        }
    };
    let mut obs: Vec<(bool, f64, f64)> = vec![];
    let mut last_day = None;
    for ((day, slot), (ss, n)) in blocks {
        if n == 0 || !(ss > 0.0) {
            continue;
        }
        obs.push((last_day.map(|d| d != day).unwrap_or(false), ss / n as f64 / factor(slot), n as f64));
        last_day = Some(day);
    }
    // the forecasts' time of day: each part of the session's (``hours::tod_edges``) mean squared 5-minute return over
    // the days, over all half hours' (``all``), shrunk toward 1 as the half hours' are, then scaled so a whole
    // session's averages 1
    let mut parts: BTreeMap<(NaiveDate, usize), (f64, usize)> = BTreeMap::new();
    for w in pts.windows(2) {
        let (d0, d1) = (ny_date(&w[0].0), ny_date(&w[1].0));
        let r = (w[1].1 / w[0].1).ln();
        if d0 != d1 || !r.is_finite() {
            continue;
        }
        let o = hours::regular_open(d1);
        let len = (hours::session_close(d1) - o).num_minutes();
        let b = parts.entry((d1, hours::tod_slot((w[1].0 - o).num_minutes(), len))).or_insert((0.0, 0));
        b.0 += r * r;
        b.1 += 1;
    }
    let mut by_part = [(0.0, 0.0); hours::TOD_SLOTS];
    for ((_, k), (ss, n)) in &parts {
        if *n > 0 {
            by_part[*k].0 += ss / *n as f64;
            by_part[*k].1 += 1.0;
        }
    }
    let edges = hours::tod_edges((hours::REGULAR_HOURS * 60.0) as i64);
    let mut tod: Vec<f64> = by_part.iter().map(|&(sum, k)| if all > 0.0 { ((sum + SLOT_SHRINK * all) / (k + SLOT_SHRINK) / all).clamp(0.1, 10.0) } else { 1.0 }).collect();
    // the open's first 5 minutes fall in the gap from the last close to the first bar's (``gap_var``), so they have
    // no returns of their own: they take the next 5 minutes' pace
    if by_part[0].1 == 0.0 {
        tod[0] = tod[1];
    }
    let width = |k: usize| (edges[k + 1] - edges[k]) as f64;
    let m = tod.iter().enumerate().map(|(k, f)| f * width(k)).sum::<f64>() / edges[hours::TOD_SLOTS] as f64;
    if m > 0.0 {
        tod.iter_mut().for_each(|f| *f /= m);
    }
    (!obs.is_empty()).then_some((obs, gaps, tod))
}

/// The stock's usual pace: the log of its half hours' mean squared return (a mean, not a median: with fat tails the
/// typical half hour is calmer than the average one, and the average is what a move over days adds up).
fn usual(obs: &[(bool, f64, f64)]) -> f64 {
    let (s, n) = obs.iter().fold((0.0, 0.0), |a, o| (a.0 + o.1 * o.2, a.1 + o.2));
    if n > 0.0 { (s / n).ln() } else { f64::NAN }
}

/// The particle filter of the stock's pace over its half hours: the state is the log variance of a 5-minute return
/// (and, with ``regime``, a calm 0 or volatile 1 regime). Each half hour's squared returns measure it with their
/// exact chi-square likelihood. Between half hours it drifts (a random walk, ``VOL_Q``), and it can also jump
/// (``JUMP_SD``): with odds ``JUMP_P`` each half hour and ``JUMP_P_OPEN`` at each session's open, where news such
/// as earnings lands, so a sudden change of pace is taken up at once instead of being averaged in slowly. With
/// ``regime`` the regime also switches now and then (``SWITCH_P``, ``SWITCH_P_OPEN``), and the log variance is
/// pulled (``KAPPA``) toward its regime's level: the stock's usual pace (the half hours' median) when calm,
/// ``REGIME_GAP`` above it when volatile.
fn pace_filter(obs: &[(bool, f64, f64)], regime: bool) -> Option<kalman_filters::ParticleFilter<f64>> {
    let first = obs.first()?.1;
    let base = usual(obs);
    let dim = if regime { 2 } else { 1 };
    let mut pf = kalman_filters::ParticleFilterBuilder::<f64>::new(dim, PARTICLES)
        .initial_mean(if regime { vec![first.ln(), 0.5] } else { vec![first.ln()] })
        .initial_std(if regime { vec![1.0, 0.0] } else { vec![1.0] })
        .process_noise_std(if regime { vec![VOL_Q.sqrt(), 0.0] } else { vec![VOL_Q.sqrt()] })
        .measurement_noise_std(vec![1.0])
        .dt(1.0)
        .seed(SEED)
        .build()
        .ok()?;
    // the jumps' and switches' own draws (the crate's process noise is Gaussian only): seeded, like the filter
    let rng = std::cell::RefCell::new(Rng::new(SEED ^ 0x9e37_79b9_7f4a_7c15));
    for (i, &(new_day, m, n)) in obs.iter().enumerate() {
        if i > 0 {
            let (p, ps) = if new_day { (JUMP_P_OPEN, SWITCH_P_OPEN) } else { (JUMP_P, SWITCH_P) };
            pf.predict(|x, _| {
                let mut r = rng.borrow_mut();
                let mut h = x[0];
                if r.u01() < p {
                    h += JUMP_SD * r.normal();
                }
                if !regime {
                    return vec![h];
                }
                // the regime: undecided at first (half each), then switching now and then
                let mut g = if x[1] == 0.5 { (r.u01() < 0.5) as u8 as f64 } else { x[1] };
                if r.u01() < ps {
                    g = 1.0 - g;
                }
                h += KAPPA * (base + g * REGIME_GAP - h);
                vec![h, g]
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
    Some(pf)
}

/// What the stock's 5-minute bars say about its pace now (see ``pace_filter``): its annualized volatility and that
/// volatility's relative standard error, the particles' log variances (equally likely, for ``moves``), and the
/// chance that it is in its volatile regime.
#[derive(Clone, Debug)]
pub struct Pace {
    /// the annualized volatility from close to close: the sessions' pace and the gaps between them
    pub vol: f64,
    pub rel: f64,
    pub hs: Vec<f64>,
    pub volatile: Option<f64>,
    /// the usual pace: the half hours' median log variance
    pub base: f64,
    /// the annualized volatility within sessions alone (the particles' pace)
    pub intra: f64,
    /// the variance of the log move across an overnight break between weekdays (``gap_var``)
    pub gap: f64,
    /// each part of the session's pace (``hours::tod_edges``) against the session's average (``half_hours``; empty: even)
    pub tod: Vec<f64>,
}

/// A gap's variance relative to a session's usual variance, where the stock's own gaps are few (``gap_var``), and how
/// many gaps of its own this guess counts as. Across 12 liquid stocks in late 2026, the gap from the close to the open
/// carried 0.8 of a session's variance at the median (0.35 to 1.5).
pub const GAP_PRIOR: f64 = 0.8;
pub const GAP_PRIOR_N: f64 = 10.0;
/// A break over a weekend or holiday's variance, in overnight gaps. Daily bars over 2025 to 2026 put it at 0.95 for
/// the same stocks and the late 2026 bars at about 1.5; between the two.
pub const WEEKEND_GAP: f64 = 1.2;

/// The variance of the stock's log move across an overnight break: its own gaps in the bars (a weekend's counted as
/// ``WEEKEND_GAP`` of them), shrunk toward ``GAP_PRIOR`` of a session at its usual pace (``base``) as if
/// ``GAP_PRIOR_N`` gaps showed that.
fn gap_var(gaps: &[Gap], base: f64) -> f64 {
    let prior = GAP_PRIOR * base.exp() * PER_DAY;
    let (s, n) = gaps.iter().fold((0.0, 0.0), |a, &(r2, wk)| (a.0 + if wk { r2 / WEEKEND_GAP } else { r2 }, a.1 + 1.0));
    let v = (s + GAP_PRIOR_N * prior) / (n + GAP_PRIOR_N);
    if v.is_finite() { v } else { 0.0 }
}

/// 5-minute returns in a session, and half hours.
pub(crate) const PER_DAY: f64 = 78.0;
/// How many days of its own a time of day's pace counts as against the stock's overall one (see ``half_hours``).
const SLOT_SHRINK: f64 = 2.0;
const HALF_HOURS: f64 = 13.0;

/// The stock's pace from its 5-minute bars (see ``Pace``); the filters are seeded, so the same bars always give
/// the same answer.
pub fn pace(bars: &Value) -> Option<Pace> {
    let (obs, gaps, tod) = half_hours(bars)?;
    pace_from(&obs, &gaps, tod, true)
}

/// ``pace`` from regular-hours closes, oldest first (``regular_closes``); without ``regime``, ``volatile`` is left
/// out (it takes a second filter, and only the explorer's regime note reads it).
pub fn pace_of_closes(pts: &[(Ts, f64)], regime: bool) -> Option<Pace> {
    let (obs, gaps, tod) = half_hours_of(pts)?;
    pace_from(&obs, &gaps, tod, regime)
}

fn pace_from(obs: &[(bool, f64, f64)], gaps: &[Gap], tod: Vec<f64>, regime: bool) -> Option<Pace> {
    let mut pf = pace_filter(&obs, false)?;
    let (h, var) = (pf.mean()[0], pf.covariance()[0]);
    let base = usual(obs);
    let gap = gap_var(gaps, base);
    let intra = (h.exp() * PER_DAY * rp::TRADING_DAYS).sqrt();
    let vol = ((h.exp() * PER_DAY + gap) * rp::TRADING_DAYS).sqrt();
    let rel = (var.max(0.0).sqrt() / 2.0).min(10.0);
    if !(vol.is_finite() && vol > 0.0) {
        return None;
    }
    pf.resample().ok()?;
    let hs = pf.particles.iter().map(|p| p.state[0]).filter(|h| h.is_finite()).collect();
    let volatile = if regime { pace_filter(&obs, true).map(|r| r.mean()[1]).filter(|p| p.is_finite()) } else { None };
    Some(Pace { vol, rel, hs, volatile, base, intra, gap, tod })
}

/// The stock's annualized volatility now and its relative standard error (see ``pace``).
pub fn stock_vol(bars: &Value) -> Option<(f64, f64)> {
    pace(bars).map(|p| (p.vol, p.rel))
}

impl Pace {
    /// One path's starting log variance: a particle, at random.
    pub fn draw(&self, rng: &mut Rng) -> f64 {
        self.hs[((rng.u01() * self.hs.len() as f64) as usize).min(self.hs.len() - 1)]
    }
    /// A path's log variance ``h`` moved on by ``days`` trading days (its drift, and a jump at a session's open
    /// when ``open``, as the filter has it, and a pull back toward the usual pace, ``REVERT`` a day, which the
    /// filter's own nowcast doesn't need but a forecast of weeks does); returns the variance of the log price over that time (at the pace
    /// halfway through). ``z``: the draw of the drift, which the price's own move leans on (``LEVERAGE``).
    pub fn step(&self, h: &mut f64, days: f64, open: bool, z: f64, rng: &mut Rng) -> f64 {
        let h0 = *h;
        *h += REVERT.min(1.0) * days.min(1.0) * (self.base - *h) + (VOL_Q * HALF_HOURS * days).sqrt() * z;
        if (open && rng.u01() < JUMP_P_OPEN) || rng.u01() < JUMP_P * HALF_HOURS * days {
            *h += JUMP_SD * rng.normal();
        }
        ((h0 + *h) / 2.0).exp() * PER_DAY * days
    }
    /// One path's log move over ``days`` trading days (a session a step), unscaled: it starts at a particle's pace
    /// and lets it drift and jump as the filter does, and the price leans against its pace's moves (``LEVERAGE``).
    fn path(&self, days: f64, rng: &mut Rng) -> f64 {
        let mut h = self.draw(rng);
        let (mut left, mut x, mut first) = (days.max(0.0), 0.0, true);
        while left > 1e-9 {
            let d = left.min(1.0);
            let z = rng.normal();
            let v = self.step(&mut h, d, !first, z, rng);
            x += Pace::lean(v.sqrt(), z, rng);
            left -= d;
            first = false;
        }
        x
    }
    /// A price move of standard deviation ``sd`` that leans against its pace's own move ``z``.
    pub fn lean(sd: f64, z: f64, rng: &mut Rng) -> f64 {
        sd * (LEVERAGE * z + (1.0 - LEVERAGE * LEVERAGE).sqrt() * rng.normal())
    }
    /// The paces' spread makes the paths' spread a little wider than the filtered volatility's: what to scale a
    /// path's moves by over ``days`` trading days of sessions so it matches the pace within sessions (``intra``),
    /// and only the shape (the tails, the lean) differs from a lognormal at that volatility.
    pub fn scale(&self, days: f64, seed: u64) -> f64 {
        let mut rng = Rng::new(seed);
        let xs: Vec<f64> = (0..2000).map(|_| self.path(days, &mut rng)).collect();
        let k = xs.len() as f64;
        let mean = xs.iter().sum::<f64>() / k;
        let sd = (xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (k - 1.0)).sqrt();
        let want = self.intra * (days.max(0.0) / rp::TRADING_DAYS).sqrt();
        if sd > 0.0 && want > 0.0 { want / sd } else { 1.0 }
    }
    /// The span's trading time weighted by the pace of the parts of the session it covers (``tod``): the busy open
    /// and close count for more than a quiet midday; the span's plain ``days`` where either side doesn't split it.
    pub fn busy_days(&self, s: &hours::Span) -> f64 {
        let split: f64 = s.slots.iter().sum();
        if self.tod.len() != s.slots.len() || !(split > 0.0) {
            return s.days;
        }
        s.slots.iter().zip(&self.tod).map(|(d, f)| d * f).sum::<f64>() * s.days / split
    }
    /// The variance of the gaps across the breaks a span crosses (``hours::Span``), a weekend's ``WEEKEND_GAP``
    /// overnight ones.
    pub fn gap_over(&self, s: &hours::Span) -> f64 {
        self.gap * (s.nights + WEEKEND_GAP * s.weekends)
    }
    /// ``n`` draws of the stock's log move over the span ``s`` (``hours::span``), sorted: over its sessions, fat-tailed
    /// and skewed to the downside at the filtered pace (see ``path``, ``scale``), and across each break between them,
    /// the gap (``gap_over``); no drift (their mean price is the one now).
    pub fn moves(&self, s: &hours::Span, n: usize, seed: u64) -> Vec<f64> {
        let days = self.busy_days(s);
        let k = self.scale(days, seed ^ 0x5ca1e);
        let gap = self.gap_over(s).sqrt();
        let mut rng = Rng::new(seed);
        let mut out: Vec<f64> = (0..n).map(|_| k * self.path(days, &mut rng) + gap * rng.normal()).collect();
        let m = (out.iter().map(|x| x.exp()).sum::<f64>() / n.max(1) as f64).ln();
        for x in out.iter_mut() {
            *x -= m;
        }
        out.sort_by(|a, b| a.total_cmp(b));
        out
    }
}

thread_local! {
    /// ``pace``'s answers by symbol, with the bars they came from (their count and last time): the engine builds
    /// the market several times a run, and the bars only change on a full refresh.
    static PACES: std::cell::RefCell<HashMap<String, ((usize, String), Option<std::rc::Rc<Pace>>)>> = std::cell::RefCell::new(HashMap::new());
}

/// The share of the gap between the stock's price and its hidden fair value (``fair_gap``) that closes in a trading
/// day: the gap decays by 0.95 a day, so about half of it is gone after 14 trading days.
pub const FAIR_REVERT: f64 = 0.05;
/// The share of a day's move that moves the fair value itself (permanent); the rest opens or widens the gap, which
/// closes again (``FAIR_REVERT``).
pub const FAIR_PERMANENT: f64 = 0.8;
/// The fewest daily closes ``fair_gap`` takes.
pub const FAIR_MIN_DAYS: usize = 30;

/// The log gap from the stock's price to its hidden fair value, from its daily closes (``bars``: [{t, c}], any
/// order); see ``fair_gap_of``.
pub fn fair_gap(bars: &Value) -> Option<f64> {
    let mut c: Vec<(String, f64)> = jv::arr(Some(bars)).iter().filter_map(|b| Some((jv::s(b, "t"), jv::fpos(b, "c")?))).collect();
    c.sort_by(|a, b| a.0.cmp(&b.0));
    c.dedup_by(|a, b| a.0 == b.0);
    fair_gap_of(&c.iter().map(|x| x.1).collect::<Vec<f64>>())
}

/// ``fair_gap`` from daily closes, oldest first (the last may be the price now): a Kalman filter that reads each
/// log close as the sum of two hidden parts, the fair value, a random walk that takes ``FAIR_PERMANENT`` of a day's
/// variance, and the gap from it, which takes the rest and closes by ``FAIR_REVERT`` a day. Its answer is the fair
/// value less the last log close; None with fewer than ``FAIR_MIN_DAYS`` closes.
pub fn fair_gap_of(c: &[f64]) -> Option<f64> {
    if c.len() < FAIR_MIN_DAYS {
        return None;
    }
    // the variances' scale cancels out of the estimate (the closes are measured exactly), so a day's is 1
    let rho = 1.0 - FAIR_REVERT;
    let (q, qu) = (FAIR_PERMANENT, 1.0 - FAIR_PERMANENT);
    let mut m = [c[0].ln(), 0.0];
    // the fair value starts anywhere near the first close, the gap as wide as it usually is
    let mut p = [[1e4, 0.0], [0.0, qu / (1.0 - rho * rho)]];
    for x in &c[1..] {
        let z = x.ln();
        if !z.is_finite() {
            continue;
        }
        m = [m[0], rho * m[1]];
        p = [[p[0][0] + q, rho * p[0][1]], [rho * p[1][0], rho * rho * p[1][1] + qu]];
        // the close measures the sum of the two parts, exactly
        let s = p[0][0] + p[0][1] + p[1][0] + p[1][1];
        if !(s > 0.0) {
            return None;
        }
        let k = [(p[0][0] + p[0][1]) / s, (p[1][0] + p[1][1]) / s];
        let e = z - m[0] - m[1];
        m = [m[0] + k[0] * e, m[1] + k[1] * e];
        let h = [p[0][0] + p[1][0], p[0][1] + p[1][1]];
        p = [[p[0][0] - k[0] * h[0], p[0][1] - k[0] * h[1]], [p[1][0] - k[1] * h[0], p[1][1] - k[1] * h[1]]];
    }
    let g = m[0] - c[c.len() - 1].ln();
    g.is_finite().then_some(g)
}

/// The log move the stock's pull toward its fair value makes over ``days`` trading days, from a ``gap`` (``fair_gap``).
pub fn pull(gap: Option<f64>, days: f64) -> f64 {
    gap.unwrap_or(0.0) * (1.0 - (1.0 - FAIR_REVERT).powf(days.max(0.0)))
}

/// How fast the gap closes, per trading year (the gap left after ``t`` years is e^(−rate·t) of it): for the page.
pub fn pull_rate() -> f64 {
    -(1.0 - FAIR_REVERT).ln() * rp::TRADING_DAYS
}

/// The stock model's forecast at Model: Kalman filter, the one every figure takes it from (the explorer's moves, the
/// payoff charts' price shading, the Backtesting tab): ``n`` draws of the stock's log move over ``days`` trading days,
/// sorted: its pace's fat-tailed moves over the span ``s`` (``Pace::moves``) carried by its pull toward its fair value
/// (``pull`` over the span's trading days, from its ``gap``, ``fair_gap``).
pub fn stock_moves(p: &Pace, gap: Option<f64>, s: &hours::Span, n: usize, seed: u64) -> Vec<f64> {
    let mu = pull(gap, s.days);
    p.moves(s, n, seed).iter().map(|m| m + mu).collect()
}

thread_local! {
    /// ``fair_gap``'s answers by symbol, from the daily closes the Strategy explorer sent last.
    static GAPS: std::cell::RefCell<HashMap<String, f64>> = std::cell::RefCell::new(HashMap::new());
    /// ``reprice::realized_vol``'s answers by symbol, from the 5-minute bars the Strategy explorer sent last.
    static RVOLS: std::cell::RefCell<HashMap<String, f64>> = std::cell::RefCell::new(HashMap::new());
}

/// ``pace`` for ``symbol``'s bars, worked out once for the same bars.
pub fn pace_of(symbol: &str, bars: &Value) -> Option<std::rc::Rc<Pace>> {
    let a = jv::arr(Some(bars));
    let key = (a.len(), a.last().map(|b| jv::s(b, "t")).unwrap_or_default());
    if let Some(v) = PACES.with(|c| c.borrow().get(symbol).filter(|(k, _)| *k == key).map(|(_, v)| v.clone())) {
        return v;
    }
    let v = pace(bars).map(std::rc::Rc::new);
    PACES.with(|c| c.borrow_mut().insert(symbol.to_string(), (key, v.clone())));
    v
}

/// ``stock_vol`` for ``symbol``'s bars, worked out once for the same bars.
pub fn stock_vol_of(symbol: &str, bars: &Value) -> Option<(f64, f64)> {
    pace_of(symbol, bars).map(|p| (p.vol, p.rel))
}

/// The particle filter's size, and its seed.
const PARTICLES: usize = 1000;
const SEED: u64 = 20_261_207;
/// The odds that the stock's pace jumps in a half hour, at a session's open, and the jump's size (standard
/// deviation of the log variance's change: about a 1.6-fold change of volatility).
pub const JUMP_P: f64 = 0.01;
pub const JUMP_P_OPEN: f64 = 0.08;
pub const JUMP_SD: f64 = 1.0;
/// The regime filter: the odds of switching between calm and volatile in a half hour and at a session's open, how
/// far the volatile regime's log variance sits above the usual pace (twice the volatility), and how fast the log
/// variance is pulled toward its regime's level each half hour.
pub const SWITCH_P: f64 = 0.01;
pub const SWITCH_P_OPEN: f64 = 0.05;
pub const REGIME_GAP: f64 = 1.386;
pub const KAPPA: f64 = 0.15;
/// How fast a forecast's pace returns to the stock's usual pace, a trading day (a half-life of about a week).
pub const REVERT: f64 = 0.13;
/// How much the stock's moves lean against its pace's (the leverage effect: prices fall as volatility rises).
pub const LEVERAGE: f64 = -0.5;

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
    STATE.with(|s| update(&mut s.borrow_mut(), obs, want, &spots, now))
}

/// How many fat-tailed moves the explorer's answer is drawn from, and how many quantiles it sends of them.
const MOVE_DRAWS: usize = 4000;
pub(crate) const MOVE_QS: usize = 200;

/// ``n`` evenly spaced quantiles (at (i + ½) / n) of sorted ``xs``.
pub(crate) fn quantiles(xs: &[f64], n: usize) -> Vec<f64> {
    if xs.is_empty() {
        return vec![];
    }
    (0..n).map(|i| xs[(((i as f64 + 0.5) / n as f64) * xs.len() as f64) as usize % xs.len()]).collect()
}

/// How each of ``syms``' quotes move, from its filter: its half spread (dollars) and the standard deviation of a
/// quote's surprise (in volatility). Only contracts with a quote taken in.
pub fn quoting(syms: &[String]) -> HashMap<String, (f64, f64)> {
    STATE.with(|s| {
        let s = s.borrow();
        syms.iter().filter_map(|k| s.get(k).filter(|e| e.tq > 0 && e.hs > 0.0).map(|e| (k.clone(), (e.hs, e.wv.max(0.0).sqrt())))).collect()
    })
}

/// The Strategy explorer's request: {now: ms, spots: {underlying: price}, quotes: [[contract, bid, ask, time, stock
/// price]], trades: [[contract, price, time, stock price then]], want: [contract], kf: saved filters, und: the
/// underlying, bars: its 5-minute bars (optional), until: {key: ms, the instant each forecast of its moves aims at}}. The measurements go into the
/// filters (this page's own, merged with ``kf``); the answer is {est: {contract: [iv, standard error]}, kf: the
/// filters to save, pace: {vol, volatile: the chance it's in its volatile regime, moves: {expiration: quantiles of
/// its log move by each of ``until``'s instants, by its key}} or null, gap: the log gap from the stock's price to its
/// fair value (``fair_gap``) or null, pull_rate: how fast the gap closes (``pull_rate``), rv: its realized volatility
/// or null}.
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
    let est = STATE.with(|s| update(&mut s.borrow_mut(), obs, &want, &spots, &now));
    let est: serde_json::Map<String, Value> = est.into_iter().map(|(k, (iv, sd))| (k, json!([iv, sd]))).collect();
    // the stock's pace (from ``bars`` when sent, else the last ones sent for it): its regime, and its fat-tailed
    // moves to each of ``until``'s instants (``hours::span`` from now), as quantiles
    let und = jv::s(req, "und");
    // its realized volatility from the same 5-minute bars (``reprice::realized_vol``), kept for the requests without them
    if let Some(v) = req.get("bars").filter(|b| !jv::arr(Some(b)).is_empty()).and_then(rp::realized_vol) {
        RVOLS.with(|c| c.borrow_mut().insert(und.clone(), v));
    }
    let rv = RVOLS.with(|c| c.borrow().get(&und).copied());
    let pace = match req.get("bars").filter(|b| !jv::arr(Some(b)).is_empty()) {
        Some(b) => pace_of(&und, b),
        None => PACES.with(|c| c.borrow().get(&und).and_then(|(_, v)| v.clone())),
    };
    // and its gap to its fair value (``fair_gap``, from ``daily`` when sent, else the last ones sent for it), whose
    // pull the moves carry
    if let Some(g) = req.get("daily").filter(|b| !jv::arr(Some(b)).is_empty()).and_then(fair_gap) {
        GAPS.with(|c| c.borrow_mut().insert(und.clone(), g));
    }
    let gap = GAPS.with(|c| c.borrow().get(&und).copied());
    // at the 3- and 5-factor models: its pace from its factors and its own moves, and what they read (``factors``)
    crate::factors::load(req.get("factors"));
    crate::factors::remember(&und, req.get("bars"), req.get("daily"));
    let reading = crate::factors::model_k(&jv::s(req, "model")).and_then(|k| crate::factors::read_kept(&und, k, pace.as_ref().and_then(|p| p.volatile)));
    let pace = match reading.as_ref().and_then(|r| r.1.clone()) {
        Some(p) => Some(std::rc::Rc::new(p)),
        None => pace,
    };
    let pace = pace.map(|p| {
        let moves: serde_json::Map<String, Value> = jv::obj(req.get("until"))
            .map(|o| o.iter().filter_map(|(k, t)| {
                let t = from_ms(t.as_f64()? as i64);
                let mv = stock_moves(&p, gap, &hours::span(&now, &t), MOVE_DRAWS, 1);
                Some((k.clone(), json!(quantiles(&mv, MOVE_QS))))
            }).collect())
            .unwrap_or_default();
        json!({"vol": p.vol, "rel": p.rel, "volatile": p.volatile, "gap": gap, "moves": moves, "factors": reading.as_ref().map(|r| r.0.json())})
    });
    // the gap to the fair value and how fast it closes (per year), and the realized volatility, at either Model: the
    // chance of profit carries the pull, and the scanner's realized-volatility figures use the volatility
    json!({"est": est, "kf": saved(&now), "pace": pace, "gap": gap, "pull_rate": pull_rate(), "rv": rv})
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
        let mk = |m: i64, iv: f64, sd: f64| Obs { sym: s.clone(), t: ms(&(t0 + Duration::minutes(m))), iv, r: sd * sd, half: 0.0, kind: Kind::Quote };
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
                obs.push(Obs { sym: s.clone(), t: ms(&from_ny(date_ymd(2026, 11, d + 1), h, 0, 0)), iv: 0.40, r: 0.05f64.powi(2), half: 0.0, kind: Kind::Quote });
            }
        }
        let mut st = State::new();
        apply(&mut st, obs);
        let crush: Vec<Obs> = (0..3).map(|m| Obs { sym: s.clone(), t: ms(&from_ny(date_ymd(2026, 11, 6), 9, 31 + m, 0)), iv: 0.25, r: 0.05f64.powi(2), half: 0.0, kind: Kind::Quote }).collect();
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
        apply(&mut st2, vec![Obs { sym: s.clone(), t: ms(&from_ny(date_ymd(2026, 12, 1), 10, 0, 0)), iv: 0.30, r: 1e-4, half: 0.0, kind: Kind::Quote }]);
        apply(&mut st2, vec![Obs { sym: s.clone(), t: ms(&from_ny(date_ymd(2026, 12, 1), 10, 1, 0)), iv: 0.33, r: 0.05f64.powi(2), half: 0.0, kind: Kind::Quote }]);
        assert!((st2[&s].iv - 0.30).abs() < 0.005, "{}", st2[&s].iv);
    }

    #[test]
    fn a_quote_moves_its_neighbors() {
        let t0 = from_ny(date_ymd(2026, 12, 1), 10, 0, 0);
        let ks = [90.0, 95.0, 100.0, 105.0, 110.0];
        let syms: Vec<String> = ks.iter().map(|k| sym(*k, 'C')).collect();
        let spots: HashMap<String, f64> = [("XYZ".to_string(), 100.0)].into();
        let mut st = State::new();
        let first: Vec<Obs> = syms.iter().map(|s| Obs { sym: s.clone(), t: ms(&t0), iv: 0.30, r: 0.01f64.powi(2), half: 0.0, kind: Kind::Quote }).collect();
        let before = update(&mut st, first, &syms, &spots, &t0);
        assert!((before[&syms[1]].0 - 0.30).abs() < 0.02, "{:?}", before);
        // one tight quote at the middle strike, higher: its neighbors follow it part of the way, the far ones less
        let t1 = t0 + Duration::minutes(5);
        let after = update(&mut st, vec![Obs { sym: syms[2].clone(), t: ms(&t1), iv: 0.36, r: 0.003f64.powi(2), half: 0.0, kind: Kind::Quote }], &syms, &spots, &t1);
        let up = |i: usize| after[&syms[i]].0 - before[&syms[i]].0;
        assert!(up(2) > 0.03, "{:?}", after);
        assert!(up(1) > 0.01 && up(3) > 0.01, "{:?}", after);
        assert!(up(1) < up(2) && up(0) < up(1) + 0.01, "{:?}", after);
        // and they stay moved: asking again with nothing new gives the same
        let again = update(&mut st, vec![], &syms, &spots, &t1);
        assert!((again[&syms[1]].0 - after[&syms[1]].0).abs() < 1e-12);
    }

    /// 5-minute bars over the trading days of November 2026 from the 3rd, each day at ``vol(day index)``
    fn bars_at(vol: impl Fn(usize, usize) -> f64, last_bars: usize) -> Value {
        let mut bars = vec![];
        let mut p = 100.0;
        let mut sign = 1.0;
        let days: Vec<_> = (1..=12u32).map(|d| date_ymd(2026, 11, d + 2)).filter(|d| rp::is_trading_day(*d)).collect();
        for (k, day) in days.iter().enumerate() {
            let n = if k + 1 == days.len() { last_bars } else { 78 };
            for i in 0..n {
                let sd = vol(k, days.len()) / (78.0 * 252.0f64).sqrt();
                let t = from_ny(*day, 9, 30, 0) + Duration::minutes(5 * i as i64);
                p *= (sign * sd).exp();
                sign = -sign;
                bars.push(json!({"t": t.to_rfc3339(), "c": p}));
            }
        }
        Value::Array(bars)
    }

    #[test]
    fn regime_tells_calm_from_volatile() {
        let calm = pace(&bars_at(|_, _| 0.2, 78)).unwrap();
        assert!(calm.volatile.unwrap() < 0.3, "{:?}", calm.volatile);
        // the last two sessions at three times the pace
        let wild = pace(&bars_at(|k, n| if k + 2 >= n { 0.6 } else { 0.2 }, 78)).unwrap();
        assert!(wild.volatile.unwrap() > 0.7, "{:?}", wild.volatile);
    }

    #[test]
    fn moves_are_fat_tailed() {
        let p = pace(&bars_at(|_, _| 0.25, 78)).unwrap();
        let m = p.moves(&hours::Span { days: 20.0, ..Default::default() }, 20_000, 7);
        let n = m.len() as f64;
        let mean = m.iter().sum::<f64>() / n;
        let sd = (m.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n).sqrt();
        let kurt = m.iter().map(|x| ((x - mean) / sd).powi(4)).sum::<f64>() / n;
        let skew = m.iter().map(|x| ((x - mean) / sd).powi(3)).sum::<f64>() / n;
        // about the filtered volatility over 20 sessions (their trading time alone), with fatter tails than a normal's 3 and a lean down
        assert!((sd / (0.25 * (20.0f64 / 252.0).sqrt()) - 1.0).abs() < 0.1, "{}", sd);
        assert!(kurt > 3.2, "{}", kurt);
        assert!(skew < 0.0, "{}", skew);
        // without drift: the mean price is today's
        assert!((m.iter().map(|x| x.exp()).sum::<f64>() / n - 1.0).abs() < 1e-9);
        assert!(m.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn fair_value_takes_back_a_one_off_move() {
        // a steady price, then one day's jump of 10% that holds
        let mut c = vec![100.0; 60];
        c.push(110.0);
        let g = fair_gap_of(&c).unwrap();
        // most of the move is taken as permanent, and the rest is expected back: the fair value sits below the price
        assert!(g < -0.005 && g > -0.05, "{}", g);
        // the pull closes the gap over time, never past it
        assert!(pull(Some(g), 0.0) == 0.0);
        assert!(pull(Some(g), 6.0) < 0.0 && pull(Some(g), 6.0) > pull(Some(g), 60.0));
        assert!(pull(Some(g), 1000.0) >= g - 1e-12);
        // when the new price holds, the fair value catches up to it
        c.extend(std::iter::repeat(110.0).take(100));
        assert!(fair_gap_of(&c).unwrap().abs() < 1e-3);
        // a price that has never moved has no gap, and too few closes give none
        assert!(fair_gap_of(&[100.0; 60]).unwrap().abs() < 1e-12);
        assert!(fair_gap_of(&[100.0; 10]).is_none());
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
    fn forecasts_follow_the_time_of_days_pace() {
        // 10 sessions of 5-minute bars, three times as lively in the first hour as later
        let mut rng = Rng::new(5);
        let (mut bars, mut p) = (vec![], 100.0);
        for d in 1..=14u32 {
            let day = date_ymd(2026, 11, d + 2);
            if !rp::is_trading_day(day) {
                continue;
            }
            for i in 0..78 {
                let t = from_ny(day, 9, 30, 0) + Duration::minutes(5 * i);
                p *= ((if i < 12 { 0.003 } else { 0.001 }) * rng.normal()).exp();
                bars.push(json!({"t": t.to_rfc3339(), "c": p}));
            }
        }
        let pace = pace(&Value::Array(bars)).unwrap();
        assert_eq!(pace.tod.len(), hours::TOD_SLOTS);
        assert!(pace.tod[3] > 3.0 * pace.tod[12], "{:?}", pace.tod);
        // the same half hour of trading: at the open the forecast is far wider than in the afternoon
        let at = |h: u32, m: u32| from_ny(date_ymd(2026, 11, 23), h, m, 0);
        let sd = |a: Ts, b: Ts| { let m = pace.moves(&hours::span(&a, &b), 4000, 3); (m[(0.841 * 4000.0) as usize] - m[(0.159 * 4000.0) as usize]) / 2.0 };
        let (open, late) = (sd(at(9, 35), at(10, 5)), sd(at(14, 0), at(14, 30)));
        assert!(open > 2.0 * late, "{} {}", open, late);
        // a whole session takes the session's whole variance, as without the time of day
        let whole = hours::span(&at(9, 30), &at(16, 0));
        assert!((pace.busy_days(&whole) - whole.days).abs() < 0.02, "{}", pace.busy_days(&whole));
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
        // the pace within sessions; with no gaps in the bars, the gaps' variance is mostly the guess (``GAP_PRIOR``)
        let p = pace(&Value::Array(bars.clone())).unwrap();
        assert!((p.intra - 0.25).abs() < 0.25 * 0.1, "{}", p.intra);
        let session = 0.25f64.powi(2) / 252.0;
        assert!(p.gap > 0.5 * GAP_PRIOR * session && p.gap < GAP_PRIOR * session * 1.2, "{}", p.gap / session);
        assert!((p.vol.powi(2) / 252.0 - (p.intra.powi(2) / 252.0 + p.gap)).abs() < 1e-12);
        // the same bars give the same answer (the filter is seeded)
        assert_eq!(stock_vol(&Value::Array(bars)).unwrap().0, p.vol);
    }

    #[test]
    fn gaps_count_apart_from_the_sessions_pace() {
        // the same sessions, each opening 4% away from the last close: the pace within sessions is the same, the
        // gaps' variance takes up the moves, and a forecast across a break is wider than one within a session
        let gapped = |g: f64| {
            let mut out = vec![];
            let (mut p, mut sign, mut last) = (100.0, 1.0, None);
            let sd = 0.25 / (78.0 * 252.0f64).sqrt();
            for d in 1..=12u32 {
                let day = date_ymd(2026, 11, d + 2);
                if !rp::is_trading_day(day) {
                    continue;
                }
                if last.is_some() {
                    p *= (sign * g).exp();
                }
                for i in 0..78 {
                    p *= (sign * sd).exp();
                    sign = -sign;
                    out.push(json!({"t": (from_ny(day, 9, 30, 0) + Duration::minutes(5 * i)).to_rfc3339(), "c": p}));
                }
                last = Some(day);
            }
            pace(&Value::Array(out)).unwrap()
        };
        let (calm, gappy) = (gapped(0.0), gapped(0.04));
        assert!((gappy.intra / calm.intra - 1.0).abs() < 0.05, "{} {}", calm.intra, gappy.intra);
        assert!(gappy.gap > 3.0 * calm.gap && gappy.gap < 0.04f64.powi(2), "{} {}", calm.gap, gappy.gap);
        let sd = |s: &hours::Span| { let m = gappy.moves(s, 4000, 3); (m[(0.841 * 4000.0) as usize] - m[(0.159 * 4000.0) as usize]) / 2.0 };
        let within = sd(&hours::Span { days: 1.0 / 13.0, ..Default::default() });
        let across = sd(&hours::Span { days: 1.0 / 13.0, nights: 1.0, ..Default::default() });
        let weekend = sd(&hours::Span { days: 1.0 / 13.0, weekends: 1.0, ..Default::default() });
        assert!(across > 2.0 * within && weekend > across, "{} {} {}", within, across, weekend);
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

    #[test]
    fn stock_vol_reads_the_same_at_any_time_of_day() {
        // sessions at 25% volatility, busy at the open and close and quiet at midday: read at midday and at the close,
        // the estimate is near 25% both times (not the midday lull's or the close's own pace)
        let shape = |i: usize| { let x = i as f64 / 77.0; 0.4 + 12.0 * (x - 0.5).powi(2) };
        let m = (0..78).map(shape).sum::<f64>() / 78.0;
        let at = |last: usize| {
            let mut bars = vec![];
            let mut p = 100.0;
            let mut sign = 1.0;
            let days: Vec<_> = (1..=14u32).map(|d| date_ymd(2026, 11, d + 2)).filter(|d| rp::is_trading_day(*d)).collect();
            for (k, day) in days.iter().enumerate() {
                for i in 0..if k + 1 == days.len() { last } else { 78 } {
                    let sd = 0.25 / (78.0 * 252.0f64).sqrt() * (shape(i) / m).sqrt();
                    let t = from_ny(*day, 9, 30, 0) + Duration::minutes(5 * i as i64);
                    p *= (sign * sd).exp();
                    sign = -sign;
                    bars.push(json!({"t": t.to_rfc3339(), "c": p}));
                }
            }
            pace(&Value::Array(bars)).unwrap().intra
        };
        let (mid, close) = (at(40), at(78));
        assert!((mid / 0.25 - 1.0).abs() < 0.12, "{}", mid);
        assert!((close / 0.25 - 1.0).abs() < 0.12, "{}", close);
    }
}
