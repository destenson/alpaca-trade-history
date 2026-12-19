//! The 3-factor and 5-factor models behind the header's Model (Fama and French's factors: the market, size,
//! value, and in the 5-factor model profitability and investment).
//!
//! The published factors (Kenneth French's data library, saved with each deployment as ``factors.json``) are
//! daily and weeks old, so they can't follow a stock through the session. ETFs can: each factor's intraday return
//! is a mix of ETF returns (``ETFS``), its weights fitted to the published daily factors on the days both have
//! (a ridge regression, ``mimic``). Each stock then has:
//!
//! * its daily betas to the published factors (a regression of its daily excess returns on them, ``prior``),
//!   which start
//! * a Kalman filter (the ``kalman_filters`` crate) on its 5-minute bars whose state is [alpha, one beta a factor],
//!   each a random walk: every bar's return is a measurement through that bar's intraday factor returns. What the
//!   factors don't explain (the filter's innovation) is the stock's own move.
//!
//! Its pace (``Pace``) is the factors' part and its own part, each through the stock pace particle filter
//! (``kalman::pace_of_closes``) and added up: the chance of filling and of profit take it at these Models.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};

use chrono::{Duration, NaiveDate};
use kalman_filters::KalmanFilter;
use serde_json::{json, Value};

use crate::jv;
use crate::kalman::{self, Pace};
use crate::reprice as rp;
use crate::util::{ny_date, Rng, Ts};

/// The ETFs the intraday factors are built from.
pub const ETFS: [&str; 6] = ["SPY", "IWM", "IWD", "IWF", "QUAL", "USMV"];
/// The factors' names, in the published files' order.
pub const NAMES: [&str; 5] = ["market", "size", "value", "profitability", "investment"];

/// The number of factors behind the header's Model value ``id``, if it's a factor model.
pub fn model_k(id: &str) -> Option<usize> {
    match id {
        "ff3" => Some(3),
        "ff5" => Some(5),
        _ => None,
    }
}

/// The published daily factors: date -> (the factors' returns, the risk-free rate), simple returns as fractions.
type Table = BTreeMap<NaiveDate, (Vec<f64>, f64)>;

#[derive(Default)]
struct Data {
    ff3: Table,
    ff5: Table,
    /// each ETF's regular-hours 5-minute closes, and its daily closes
    etf: HashMap<String, Vec<(Ts, f64)>>,
    etf_daily: HashMap<String, Vec<(NaiveDate, f64)>>,
    /// the published files' last day
    asof: Option<NaiveDate>,
    /// counts the loads that changed something (``read_kept``'s answers are kept until it moves)
    version: u64,
}

thread_local! {
    static DATA: RefCell<Data> = RefCell::new(Data::default());
    /// the factor model the last report run was asked for (``set_active``)
    static ACTIVE: RefCell<Option<usize>> = const { RefCell::new(None) };
    /// each stock's last 5-minute bars and daily closes the Strategy explorer sent (``chain``)
    static STOCKS: RefCell<HashMap<String, (Value, Option<Value>)>> = RefCell::new(HashMap::new());
    /// ``read_kept``'s last answer and its pace by symbol, with what it was read from (model, bars, data version)
    static KEPT: RefCell<HashMap<String, ((usize, usize, u64), std::rc::Rc<(Reading, Option<Pace>)>)>> = RefCell::new(HashMap::new());
}

fn table(v: Option<&Value>, k: usize) -> Table {
    let mut t = Table::new();
    for row in jv::arr(v) {
        let a = jv::arr(Some(row));
        let Some(d) = a.first().and_then(|x| x.as_str()).and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()) else { continue };
        let xs: Vec<f64> = a.iter().skip(1).filter_map(|x| x.as_f64()).collect();
        if xs.len() == k + 1 && xs.iter().all(|x| x.is_finite()) {
            t.insert(d, (xs[..k].to_vec(), xs[k]));
        }
    }
    t
}

fn daily_closes(v: &Value) -> Vec<(NaiveDate, f64)> {
    let mut c: Vec<(NaiveDate, f64)> = jv::arr(Some(v)).iter().filter_map(|b| Some((ny_date(&rp::ts(&jv::s(b, "t"))?), jv::fpos(b, "c")?))).collect();
    c.sort_by_key(|x| x.0);
    c.dedup_by_key(|x| x.0);
    c
}

/// Takes in what the page sends (any part may be left out, and what was sent before is kept): ``ff3``, ``ff5``
/// (the published daily factors, [[date, factors..., risk-free]] as fractions), ``etf`` and ``etf_daily`` (each
/// ETF's 5-minute and daily bars, {symbol: [{t, c}]}), ``asof`` (the published files' last day).
pub fn load(v: Option<&Value>) {
    let Some(v) = v.filter(|v| v.is_object()) else { return };
    DATA.with(|d| {
        let mut d = d.borrow_mut();
        if v.get("ff3").is_some() {
            d.ff3 = table(v.get("ff3"), 3);
        }
        if v.get("ff5").is_some() {
            d.ff5 = table(v.get("ff5"), 5);
        }
        if let Some(a) = jv::obj(v.get("etf")) {
            for (s, b) in a {
                d.etf.insert(s.clone(), kalman::regular_closes(b));
            }
        }
        if let Some(a) = jv::obj(v.get("etf_daily")) {
            for (s, b) in a {
                d.etf_daily.insert(s.clone(), daily_closes(b));
            }
        }
        if let Some(s) = v.get("asof").and_then(|x| x.as_str()) {
            d.asof = NaiveDate::parse_from_str(s, "%Y-%m-%d").ok();
        }
        d.version += 1;
    });
}

/// The factor model a report run is at (None at the other Models).
pub fn set_active(k: Option<usize>) {
    ACTIVE.with(|a| *a.borrow_mut() = k);
}
pub fn active() -> Option<usize> {
    ACTIVE.with(|a| *a.borrow())
}

// ------------------------------------------------------------------------------- small linear algebra
/// Solves ``a x = b`` (``a`` n by n, row major) by Gaussian elimination with partial pivoting; None when singular.
fn solve(mut a: Vec<f64>, mut b: Vec<f64>, n: usize) -> Option<Vec<f64>> {
    for c in 0..n {
        let p = (c..n).max_by(|&i, &j| a[i * n + c].abs().total_cmp(&a[j * n + c].abs()))?;
        if a[p * n + c].abs() < 1e-300 {
            return None;
        }
        if p != c {
            for j in 0..n {
                a.swap(p * n + j, c * n + j);
            }
            b.swap(p, c);
        }
        for i in c + 1..n {
            let f = a[i * n + c] / a[c * n + c];
            for j in c..n {
                a[i * n + j] -= f * a[c * n + j];
            }
            b[i] -= f * b[c];
        }
    }
    let mut x = vec![0.0; n];
    for i in (0..n).rev() {
        let s: f64 = (i + 1..n).map(|j| a[i * n + j] * x[j]).sum();
        x[i] = (b[i] - s) / a[i * n + i];
    }
    x.iter().all(|v| v.is_finite()).then_some(x)
}

/// A ridge regression of ``y`` on the rows ``xs`` (no intercept unless a column of ones is in them), the penalty
/// ``lambda`` times the regressors' mean square: the coefficients, the residuals' variance, (X'X + penalty)⁻¹
/// (row major) and the share of ``y``'s variance explained.
struct Fit {
    coef: Vec<f64>,
    resid_var: f64,
    inv: Vec<f64>,
    r2: f64,
}

fn ridge(xs: &[Vec<f64>], y: &[f64], lambda: f64) -> Option<Fit> {
    let n = xs.first()?.len();
    let m = xs.len();
    if m < n + 10 {
        return None;
    }
    let mut a = vec![0.0; n * n];
    let mut b = vec![0.0; n];
    for (x, &yy) in xs.iter().zip(y) {
        for i in 0..n {
            b[i] += x[i] * yy;
            for j in 0..n {
                a[i * n + j] += x[i] * x[j];
            }
        }
    }
    let scale = (0..n).map(|i| a[i * n + i]).sum::<f64>() / n as f64;
    for i in 0..n {
        a[i * n + i] += lambda * scale;
    }
    let coef = solve(a.clone(), b, n)?;
    let mut inv = vec![0.0; n * n];
    for j in 0..n {
        let mut e = vec![0.0; n];
        e[j] = 1.0;
        let col = solve(a.clone(), e, n)?;
        for i in 0..n {
            inv[i * n + j] = col[i];
        }
    }
    let res: Vec<f64> = xs.iter().zip(y).map(|(x, yy)| yy - x.iter().zip(&coef).map(|(a, b)| a * b).sum::<f64>()).collect();
    let resid_var = res.iter().map(|r| r * r).sum::<f64>() / (m - n) as f64;
    let ym = y.iter().sum::<f64>() / m as f64;
    let tot = y.iter().map(|v| (v - ym).powi(2)).sum::<f64>();
    let r2 = if tot > 0.0 { (1.0 - res.iter().map(|r| r * r).sum::<f64>() / tot).clamp(0.0, 1.0) } else { 0.0 };
    Some(Fit { coef, resid_var, inv, r2 })
}

// ------------------------------------------------------------------------------- the factors
fn table_of(d: &Data, k: usize) -> &Table {
    if k == 3 { &d.ff3 } else { &d.ff5 }
}

/// Daily log returns from daily closes, by the day they end.
fn daily_returns(c: &[(NaiveDate, f64)]) -> BTreeMap<NaiveDate, f64> {
    c.windows(2).filter(|w| (w[1].0 - w[0].0).num_days() <= 5).map(|w| (w[1].0, (w[1].1 / w[0].1).ln())).filter(|x| x.1.is_finite()).collect()
}

/// Each factor's weights on the ETFs' excess returns, fitted to the published daily factors (``ETFS`` order), and
/// how much of each factor's daily moves they explain.
fn mimic(d: &Data, k: usize) -> Option<Vec<(Vec<f64>, f64)>> {
    let t = table_of(d, k);
    let rets: Vec<BTreeMap<NaiveDate, f64>> = ETFS.iter().map(|s| d.etf_daily.get(*s).map(|c| daily_returns(c)).unwrap_or_default()).collect();
    let mut xs = vec![];
    let mut ys: Vec<Vec<f64>> = vec![vec![]; k];
    for (day, (f, rf)) in t {
        let Some(r) = rets.iter().map(|m| m.get(day).copied()).collect::<Option<Vec<f64>>>() else { continue };
        let rf = (1.0 + rf).ln();
        xs.push(r.iter().map(|x| x - rf).collect::<Vec<f64>>());
        for j in 0..k {
            ys[j].push((1.0 + f[j]).ln());
        }
    }
    (0..k).map(|j| ridge(&xs, &ys[j], 1e-3).map(|f| (f.coef, f.r2))).collect()
}

/// The 5-minute bars' intraday factor returns: bar start -> each factor's log return over that bar, where every ETF
/// has the bar and the one before it in the same session.
fn intraday(d: &Data, w: &[(Vec<f64>, f64)]) -> BTreeMap<Ts, Vec<f64>> {
    let rets: Vec<HashMap<Ts, f64>> = ETFS.iter().map(|s| bar_returns(d.etf.get(*s).map(|v| v.as_slice()).unwrap_or(&[])).into_iter().collect()).collect();
    let mut out = BTreeMap::new();
    let Some(first) = rets.first() else { return out };
    for (t, _) in first {
        let Some(r) = rets.iter().map(|m| m.get(t).copied()).collect::<Option<Vec<f64>>>() else { continue };
        out.insert(*t, w.iter().map(|(c, _)| c.iter().zip(&r).map(|(a, b)| a * b).sum()).collect());
    }
    out
}

/// Each 5-minute close's log return from the bar just before it (same session, 5 minutes apart).
fn bar_returns(c: &[(Ts, f64)]) -> Vec<(Ts, f64)> {
    c.windows(2).filter(|w| w[1].0 - w[0].0 == Duration::minutes(5)).map(|w| (w[1].0, (w[1].1 / w[0].1).ln())).filter(|x| x.1.is_finite()).collect()
}

// ------------------------------------------------------------------------------- a stock
/// The factor model's reading of one stock.
pub struct Reading {
    pub k: usize,
    /// its betas now (one a factor) and their standard errors
    pub betas: Vec<f64>,
    pub beta_sd: Vec<f64>,
    /// how much of its 5-minute moves the factors explained (one minus the innovations' share of their variance)
    pub r2: f64,
    /// its own moves: each bar's innovation and that innovation's variance, oldest first
    pub own: Vec<(Ts, f64, f64)>,
    /// the factors' part of each bar's move (the betas before the bar times its factor returns)
    pub fac: Vec<(Ts, f64)>,
    /// the days its daily betas were fitted over, and how well each factor's ETF mix follows the published one
    pub days: usize,
    pub mimic_r2: Vec<f64>,
}

/// How far a beta can wander, a standard deviation over a week of 5-minute bars.
const BETA_WEEK_SD: f64 = 0.3;
/// How fast the noise level follows the innovations (each bar's weight).
const R_ADAPT: f64 = 0.02;
/// The times of day the noise is scaled for: the session's half hours, and its closing bar (the closing auction).
const SLOTS: usize = 14;
/// How many bars of the stock's overall noise a time of day's own estimate is pulled toward.
const SLOT_PRIOR: f64 = 3.0;
/// How many times the times of day's shares are fitted before the last pass.
const PASSES: usize = 3;

/// The time of day of the 5-minute bar starting at ``t``: its half hour of the session, or the last slot for the
/// session's closing bar.
fn slot(t: &Ts) -> usize {
    let d = ny_date(t);
    if *t + Duration::minutes(5) >= crate::hours::session_close(d) {
        return SLOTS - 1;
    }
    (((*t - crate::hours::regular_open(d)).num_minutes().max(0) / 30) as usize).min(SLOTS - 2)
}

/// The stock's reading from its 5-minute bars (``bars``: [{t, c}]) and daily closes (``daily``, for its daily
/// betas), at the ``k``-factor model; None without the factor data or with too few bars.
pub fn read(bars: &Value, daily: Option<&Value>, k: usize) -> Option<Reading> {
    DATA.with(|d| {
        let d = d.borrow();
        let w = mimic(&d, k)?;
        let f = intraday(&d, &w);
        let closes = kalman::regular_closes(bars);
        let obs: Vec<(Ts, f64, &Vec<f64>)> = bar_returns(&closes).into_iter().filter_map(|(t, r)| Some((t, r, f.get(&t)?))).collect();
        if obs.len() < 78 {
            return None;
        }
        // its daily betas: a regression of its daily excess returns on the published factors (with an intercept)
        let t = table_of(&d, k);
        let (mut xs, mut ys) = (vec![], vec![]);
        if let Some(dc) = daily {
            for (day, r) in daily_returns(&daily_closes(dc)) {
                if let Some((fs, rf)) = t.get(&day) {
                    let mut x = vec![1.0];
                    x.extend(fs.iter().map(|v| (1.0 + v).ln()));
                    xs.push(x);
                    ys.push(r - (1.0 + rf).ln());
                }
            }
        }
        let prior = ridge(&xs, &ys, 1e-4).filter(|_| xs.len() >= 40);
        let n = k + 1;
        let per_bar = 1.0 / kalman::PER_DAY;
        let mut x0 = vec![0.0; n];
        let mut p0 = vec![0.0; n * n];
        let r_var: f64 = obs.iter().map(|o| o.1 * o.1).sum::<f64>() / obs.len() as f64;
        let mut r = match &prior {
            Some(p) => {
                for i in 1..n {
                    x0[i] = p.coef[i];
                    for j in 1..n {
                        // the daily fit's uncertainty, widened: intraday betas can differ from daily ones
                        p0[i * n + j] = 4.0 * p.resid_var * p.inv[i * n + j];
                    }
                    p0[i * n + i] += 0.01;
                }
                (p.resid_var * per_bar).max(r_var * 0.05)
            }
            None => {
                x0[1] = 1.0;
                for i in 1..n {
                    p0[i * n + i] = 1.0;
                }
                r_var * 0.5
            }
        };
        p0[0] = (0.5 / (rp::TRADING_DAYS * kalman::PER_DAY)).powi(2);
        let mut q = vec![0.0; n * n];
        q[0] = 1e-16;
        for i in 1..n {
            q[i * n + i] = BETA_WEEK_SD.powi(2) / (5.0 * kalman::PER_DAY);
        }
        let mut eye = vec![0.0; n * n];
        for i in 0..n {
            eye[i * n + i] = 1.0;
        }
        // a few times: first with the noise the same all day, then with each time of day's own share of it (the open
        // and the closing bar move more than midday), from the last pass's innovations
        let slots: Vec<usize> = obs.iter().map(|o| slot(&o.0)).collect();
        let mut mult = [1.0; SLOTS];
        let mut pass = |mult: &[f64; SLOTS]| -> Option<(KalmanFilter<f64>, Vec<(Ts, f64, f64)>, Vec<(Ts, f64)>, f64)> {
            let mut r = r;
            let mut kf = KalmanFilter::<f64>::initialize(n, 1, x0.clone(), p0.clone(), eye.clone(), q.clone(), vec![0.0; n], vec![r]).ok()?;
            let (mut own, mut fac, mut sse) = (vec![], vec![], 0.0);
            for ((t, y, fs), sl) in obs.iter().zip(&slots) {
                kf.predict();
                let mut h = vec![1.0];
                h.extend(fs.iter().copied());
                let x = kf.state().to_vec();
                let p = kf.covariance().to_vec();
                let pred: f64 = h.iter().zip(&x).map(|(a, b)| a * b).sum();
                let hph: f64 = (0..n).map(|i| (0..n).map(|j| h[i] * p[i * n + j] * h[j]).sum::<f64>()).sum();
                let rt = r * mult[*sl];
                let e = y - pred;
                own.push((*t, e, hph + rt));
                fac.push((*t, pred - x[0]));
                sse += e * e;
                kf.H = h;
                kf.R = vec![rt];
                kf.update(&[*y]).ok()?;
                r = ((1.0 - R_ADAPT) * r + R_ADAPT * (e * e - hph) / mult[*sl]).max(0.1 * r);
            }
            Some((kf, own, fac, sse))
        };
        for _ in 0..PASSES {
            let (_, own, _, _) = pass(&mult)?;
            // each time of day's innovations against what they were expected to be, pulled toward 1
            for (k, m) in mult.iter_mut().enumerate() {
                let (sum, cnt) = own.iter().zip(&slots).filter(|(_, s)| **s == k).fold((0.0, 0.0), |a, (o, _)| (a.0 + o.1 * o.1 / o.2, a.1 + 1.0));
                *m = (*m * (sum + SLOT_PRIOR) / (cnt + SLOT_PRIOR)).clamp(0.2, 10.0);
            }
        }
        let (kf, own, fac, sse) = pass(&mult)?;
        let (ys2, ym) = obs.iter().fold((0.0, 0.0), |a, o| (a.0 + o.1 * o.1, a.1 + o.1));
        let m = obs.len() as f64;
        let tot = ys2 - ym * ym / m;
        let x = kf.state();
        let p = kf.covariance();
        Some(Reading {
            k,
            betas: x[1..].to_vec(),
            beta_sd: (1..n).map(|i| p[i * n + i].max(0.0).sqrt()).collect(),
            r2: if tot > 0.0 { (1.0 - sse / tot).clamp(0.0, 1.0) } else { 0.0 },
            own,
            fac,
            days: if prior.is_some() { xs.len() } else { 0 },
            mimic_r2: w.iter().map(|x| x.1).collect(),
        })
    })
}

/// The timeframes the stock's own move is read on: their ids and how many 5-minute bars each takes (0: the last
/// session's).
pub const WINDOWS: [(&str, usize); 4] = [("5m", 1), ("15m", 3), ("1h", 12), ("day", 0)];

impl Reading {
    /// Its own move over its last ``bars`` 5-minute bars (0: the last session's) in standard deviations, the
    /// last session's bars only.
    pub fn own_z(&self, bars: usize) -> Option<f64> {
        let last = self.own.last()?;
        let day = ny_date(&last.0);
        let same: Vec<&(Ts, f64, f64)> = self.own.iter().rev().take_while(|o| ny_date(&o.0) == day).collect();
        let take = if bars == 0 { same.len() } else { bars.min(same.len()) };
        let (e, s) = same.iter().take(take).fold((0.0, 0.0), |a, o| (a.0 + o.1, a.1 + o.2));
        (s > 0.0).then(|| e / s.sqrt())
    }

    /// What the page shows: {k, names, betas, beta_sd, r2, z: {timeframe: σ}, days, mimic_r2, asof}.
    pub fn json(&self) -> Value {
        let z: serde_json::Map<String, Value> = WINDOWS.iter().filter_map(|(id, n)| Some((id.to_string(), json!(r4(self.own_z(*n)?))))).collect();
        let asof = DATA.with(|d| d.borrow().asof.map(|x| x.to_string()));
        json!({
            "k": self.k,
            "names": NAMES[..self.k],
            "betas": self.betas.iter().map(|b| r4(*b)).collect::<Vec<f64>>(),
            "beta_sd": self.beta_sd.iter().map(|b| r4(*b)).collect::<Vec<f64>>(),
            "r2": r4(self.r2),
            "z": z,
            "days": self.days,
            "mimic_r2": self.mimic_r2.iter().map(|b| r4(*b)).collect::<Vec<f64>>(),
            "asof": asof,
        })
    }

    /// The stock's pace at this model: its factors' part and its own part, each through the pace particle filter
    /// (``kalman::pace_of_closes``) and added (independent, each part's particles paired at random). ``volatile``:
    /// the regime the stock's own bars show, kept as it is.
    pub fn pace(&self, volatile: Option<f64>) -> Option<Pace> {
        let walk = |xs: &mut dyn Iterator<Item = (Ts, f64)>| -> Vec<(Ts, f64)> {
            let mut c = 0.0;
            xs.map(|(t, r)| {
                c += r;
                (t, c.exp())
            })
            .collect()
        };
        let own = kalman::pace_of_closes(&walk(&mut self.own.iter().map(|o| (o.0, o.1))), false)?;
        let fac = kalman::pace_of_closes(&walk(&mut self.fac.iter().copied()), false)?;
        Some(combine(&own, &fac, volatile))
    }
}

/// Two independent parts' paces added: each particle's variance the sum of one from each.
fn combine(a: &Pace, b: &Pace, volatile: Option<f64>) -> Pace {
    let mut bs = b.hs.clone();
    let mut rng = Rng::new(0xfac7);
    for i in (1..bs.len()).rev() {
        let j = ((rng.u01() * (i + 1) as f64) as usize).min(i);
        bs.swap(i, j);
    }
    let n = a.hs.len().min(bs.len());
    let hs = (0..n).map(|i| (a.hs[i].exp() + bs[i].exp()).ln()).collect();
    let (va, vb) = (a.vol * a.vol, b.vol * b.vol);
    let v = va + vb;
    // each part's variance has relative error twice its volatility's
    let rel = ((2.0 * a.rel * va).powi(2) + (2.0 * b.rel * vb).powi(2)).sqrt() / v / 2.0;
    let intra = (a.intra * a.intra + b.intra * b.intra).sqrt();
    // the time of day's pace: each part's, weighted by its share of the variance within sessions
    let (wa, wb) = (a.intra * a.intra, b.intra * b.intra);
    let tod = if a.tod.len() == b.tod.len() && wa + wb > 0.0 { a.tod.iter().zip(&b.tod).map(|(x, y)| (wa * x + wb * y) / (wa + wb)).collect() } else { vec![] };
    Pace { vol: v.sqrt(), rel, hs, volatile, base: (a.base.exp() + b.base.exp()).ln(), intra, gap: a.gap + b.gap, tod }
}

fn r4(x: f64) -> f64 {
    (x * 1e4).round() / 1e4
}

// ------------------------------------------------------------------------------- the page's requests
/// Keeps the stock's 5-minute bars and daily closes the explorer sent, for its later requests without them.
pub fn remember(sym: &str, bars: Option<&Value>, daily: Option<&Value>) {
    STOCKS.with(|s| {
        let mut s = s.borrow_mut();
        let e = s.entry(sym.to_string()).or_insert((Value::Null, None));
        if let Some(b) = bars.filter(|b| !jv::arr(Some(b)).is_empty()) {
            e.0 = b.clone();
            KEPT.with(|k| k.borrow_mut().remove(sym));
        }
        if let Some(d) = daily.filter(|b| !jv::arr(Some(b)).is_empty()) {
            e.1 = Some(d.clone());
        }
    });
}

/// The explorer's stock at the ``k``-factor model, from the bars it sent last (``remember``), and its pace
/// (``Reading::pace``, ``volatile`` as given the first time); worked out once for the same bars and data.
pub fn read_kept(sym: &str, k: usize, volatile: Option<f64>) -> Option<std::rc::Rc<(Reading, Option<Pace>)>> {
    let (bars, daily) = STOCKS.with(|s| s.borrow().get(sym).cloned())?;
    let key = (k, jv::arr(Some(&bars)).len() + daily.as_ref().map(|d| jv::arr(Some(d)).len() << 20).unwrap_or(0), DATA.with(|d| d.borrow().version));
    if let Some(v) = KEPT.with(|c| c.borrow().get(sym).filter(|(kk, _)| *kk == key).map(|(_, v)| v.clone())) {
        return Some(v);
    }
    let r = read(&bars, daily.as_ref(), k)?;
    let p = r.pace(volatile);
    let v = std::rc::Rc::new((r, p));
    KEPT.with(|c| c.borrow_mut().insert(sym.to_string(), (key, v.clone())));
    Some(v)
}

/// The "Breaking from their group" list (``aa_factors``): {model, factors (see ``load``), syms: {symbol: {bars,
/// daily}}} -> {symbol: ``Reading::json``}, the symbols it can't read left out.
pub fn request(req: &Value) -> Value {
    load(req.get("factors"));
    let Some(k) = model_k(&jv::s(req, "model")) else { return json!({"error": "not a factor model"}) };
    let mut out = serde_json::Map::new();
    if let Some(o) = jv::obj(req.get("syms")) {
        for (s, v) in o {
            if let Some(r) = read(v.get("bars").unwrap_or(&Value::Null), v.get("daily"), k) {
                out.insert(s.clone(), r.json());
            }
        }
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{date_ymd, from_ny};

    /// Made-up data: ``days`` trading days of factor returns and ETF prices that carry them exactly, and a stock
    /// with betas ``b`` plus its own noise; returns (the page's factor data, the stock's 5-minute bars, its daily bars).
    fn world(b: &[f64], own_sd: f64, last_bars: usize) -> (Value, Value, Value) {
        let mut rng = Rng::new(42);
        // ETFs as factor mixes: SPY = market; IWM = market + size; IWD/IWF = market ± value/2; QUAL = market +
        // profitability; USMV = market + investment
        let etf = |f: &[f64]| -> [f64; 6] { [f[0], f[0] + f[1], f[0] + f[2] / 2.0, f[0] - f[2] / 2.0, f[0] + f[3], f[0] + f[4]] };
        let start = date_ymd(2025, 6, 2);
        let days: Vec<NaiveDate> = (0..560).map(|i| start + Duration::days(i)).filter(|d| rp::is_trading_day(*d)).collect();
        let (mut ff5, mut ed, mut sd) = (vec![], vec![vec![]; 6], vec![]);
        let mut px = [100.0; 6];
        let mut sp = 50.0;
        let mut ib: Vec<Vec<Value>> = vec![vec![]; 6];
        let mut sb = vec![];
        let n = days.len();
        for (di, day) in days.iter().enumerate() {
            let intraday = di + 10 >= n;
            let bars = if intraday { if di + 1 == n { last_bars } else { 78 } } else { 1 };
            let mut fday = [0.0; 5];
            for i in 0..bars {
                let scale = if intraday { (1.0 / 78.0f64).sqrt() } else { 1.0 };
                let f: Vec<f64> = (0..5).map(|j| rng.normal() * scale * if j == 0 { 0.01 } else { 0.005 }).collect();
                let e = etf(&f);
                let r: f64 = b.iter().zip(&f).map(|(a, c)| a * c).sum::<f64>() + rng.normal() * own_sd * scale;
                for j in 0..6 {
                    px[j] *= e[j].exp();
                }
                sp *= r.exp();
                for j in 0..5 {
                    fday[j] += f[j];
                }
                if intraday {
                    let t = from_ny(*day, 9, 30, 0) + Duration::minutes(5 * i as i64);
                    for j in 0..6 {
                        ib[j].push(json!({"t": t.to_rfc3339(), "c": px[j]}));
                    }
                    sb.push(json!({"t": t.to_rfc3339(), "c": sp}));
                }
            }
            for j in 0..6 {
                ed[j].push(json!({"t": format!("{}T05:00:00Z", day), "c": px[j]}));
            }
            sd.push(json!({"t": format!("{}T05:00:00Z", day), "c": sp}));
            // published with a lag: the last 30 days aren't out yet
            if di + 30 < n {
                let mut row = vec![json!(day.to_string())];
                row.extend(fday.iter().map(|x| json!(x.exp() - 1.0)));
                row.push(json!(0.0));
                ff5.push(Value::Array(row));
            }
        }
        let ff3: Vec<Value> = ff5.iter().map(|r| { let a = r.as_array().unwrap(); json!([a[0], a[1], a[2], a[3], a[6]]) }).collect();
        let etfs: serde_json::Map<String, Value> = ETFS.iter().enumerate().map(|(j, s)| (s.to_string(), Value::Array(ib[j].clone()))).collect();
        let etfd: serde_json::Map<String, Value> = ETFS.iter().enumerate().map(|(j, s)| (s.to_string(), Value::Array(ed[j].clone()))).collect();
        (json!({"ff3": ff3, "ff5": ff5, "etf": etfs, "etf_daily": etfd, "asof": "2026-10-30"}), Value::Array(sb), Value::Array(sd))
    }

    #[test]
    fn recovers_known_betas() {
        let b = [1.3, 0.5, -0.4, 0.3, -0.2];
        let (data, bars, daily) = world(&b, 0.01, 78);
        load(Some(&data));
        let r = read(&bars, Some(&daily), 5).unwrap();
        for j in 0..5 {
            assert!((r.betas[j] - b[j]).abs() < 0.25, "{:?}", r.betas);
        }
        assert!(r.days > 200, "{}", r.days);
        assert!(r.mimic_r2.iter().all(|x| *x > 0.95), "{:?}", r.mimic_r2);
        assert!(r.r2 > 0.3 && r.r2 < 0.95, "{}", r.r2);
        // an ordinary day's own move is within a few σ
        assert!(r.own_z(0).unwrap().abs() < 4.0);
        // the 3-factor model reads the market beta too
        let r3 = read(&bars, Some(&daily), 3).unwrap();
        assert!((r3.betas[0] - b[0]).abs() < 0.3, "{:?}", r3.betas);
        // its pace adds both parts: the total volatility is about the stock's
        let p = r.pace(None).unwrap();
        assert!(p.vol > 0.1 && p.vol < 0.4, "{}", p.vol);
    }

    #[test]
    fn flags_a_move_of_its_own() {
        let (data, bars, daily) = world(&[1.0, 0.0, 0.0, 0.0, 0.0], 0.008, 40);
        load(Some(&data));
        // the stock jumps 3% on its own in its last bar
        let mut a = bars.as_array().unwrap().clone();
        let last = a.len() - 1;
        let c = a[last]["c"].as_f64().unwrap() * 1.03;
        a[last]["c"] = json!(c);
        let r = read(&Value::Array(a), Some(&daily), 3).unwrap();
        assert!(r.own_z(1).unwrap() > 4.0, "{:?}", r.own_z(1));
        assert!(r.own_z(0).unwrap() > 2.0, "{:?}", r.own_z(0));
    }

    #[test]
    fn needs_the_factor_data() {
        DATA.with(|d| *d.borrow_mut() = Data::default());
        let (_, bars, daily) = world(&[1.0, 0.0, 0.0, 0.0, 0.0], 0.01, 78);
        assert!(read(&bars, Some(&daily), 3).is_none());
        assert_eq!(model_k("kalman"), None);
    }
}

