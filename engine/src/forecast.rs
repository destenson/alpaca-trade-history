//! One-month forecasts of the account's curves (the Overview's equity chart, the Performance tab's charts).
//!
//! Paths are drawn by resampling whole past trading days (the same day for every series, so their correlation
//! and fat tails are the market's own), each series' move rescaled to the volatility its model gives it now,
//! with no drift: the forecasts spread out around today's values. Two forecasts of the account:
//!
//! * from its own past daily returns alone, at its recent (21-day) volatility;
//! * with its open trades: every open position followed on its underlying's simulated price, options valued by
//!   Black-Scholes at their model volatility as time passes, and at intrinsic value from their expiration.
//!
//! A stock's volatility is the header Model's: at Kalman filter the particle filter's (``kalman::Pace``) where
//! its 5-minute bars are loaded, else the volatility its options' model values use (``Market::trade_iv``: their
//! last trades, or the Kalman filters), else its own recent (21-day) volatility.

use chrono::NaiveDate;
use indexmap::IndexMap;

use crate::analysis::Analysis;
use crate::metrics::{last_le, Closes};
use crate::occ::parse_occ;
use crate::reprice::{self as rp, Market};
use crate::util::{self, Rng};

/// The horizon (trading days, about a month), the number of paths, and how far back days are resampled from.
pub const DAYS: usize = 21;
pub const PATHS: usize = 1000;
const LOOKBACK: usize = 252;
/// The window of the "recent" volatility.
const RECENT: usize = 21;
const SEED: u64 = 0x2026_1207_f0ca;

/// Simulated daily returns, ``[path][day]``.
pub type Paths = Vec<Vec<f64>>;

pub struct Forecast {
    /// the trading days ahead
    pub dates: Vec<NaiveDate>,
    /// the account from its own past returns
    pub hist: Paths,
    /// the account with its open trades (None without open positions)
    pub open: Option<Paths>,
    /// each benchmark (the same days drawn)
    pub bench: IndexMap<String, Paths>,
}

/// The ``n`` trading days after ``d``.
pub fn days_after(d: NaiveDate, n: usize) -> Vec<NaiveDate> {
    let mut out = Vec::with_capacity(n);
    let mut x = d;
    while out.len() < n {
        x += chrono::Duration::days(1);
        if rp::is_trading_day(x) {
            out.push(x);
        }
    }
    out
}

/// The daily standard deviation of the last ``RECENT`` finite values (NaN with too few).
fn recent_sd(r: &[f64]) -> f64 {
    let v: Vec<f64> = r.iter().rev().filter(|x| x.is_finite()).take(RECENT).copied().collect();
    if v.len() < 5 { f64::NAN } else { util::std1(&v) }
}

/// One series' past returns over the resampled days, standardized (mean 0, standard deviation 1).
fn standardize(r: &[f64]) -> Option<Vec<f64>> {
    let v: Vec<f64> = r.iter().map(|x| if x.is_finite() { *x } else { 0.0 }).collect();
    let (m, sd) = (util::mean(&v), util::std1(&v));
    (sd > 0.0 && sd.is_finite()).then(|| v.iter().map(|x| (x - m) / sd).collect())
}

/// Daily returns of ``closes`` on ``dates`` (NaN where unknown).
fn rets_on(closes: &Closes, dates: &[NaiveDate]) -> Vec<f64> {
    let px: Vec<f64> = dates.iter().map(|d| last_le(closes, *d).unwrap_or(f64::NAN)).collect();
    (0..px.len()).map(|i| if i == 0 { f64::NAN } else { px[i] / px[i - 1] - 1.0 }).collect()
}

/// A stock's annualized volatility as the header's Model has it (see the module's notes); None without one.
pub fn model_vol(m: Option<&Market>, und: &str) -> Option<f64> {
    let m = m?;
    if m.kalman {
        if let Some(p) = m.underlyings.get(und).and_then(|u| u.pace.as_ref()) {
            return Some(p.vol);
        }
    }
    let ivs: Vec<f64> = m.trade_iv.iter().filter(|(s, (iv, _))| *iv > 0.0 && parse_occ(s).map(|c| c.underlying == und).unwrap_or(false)).map(|(_, (iv, _))| *iv).collect();
    (!ivs.is_empty()).then(|| util::mean(&ivs))
}

/// Draws the paths: None when the account has too little history to resample.
pub fn run(a: &Analysis, m: Option<&Market>, now: &crate::util::Ts) -> Option<Forecast> {
    let e = a.equity.as_ref()?;
    let n = e.dates.len();
    if n < RECENT + 2 {
        return None;
    }
    let lo = n.saturating_sub(LOOKBACK).max(1);
    let win = &e.dates[lo..];
    let today = util::ny_date(now);
    let last = *e.dates.last()?;
    let dates = days_after(last.max(today), DAYS);
    let ann = rp::TRADING_DAYS.sqrt();

    // every series: its standardized past returns over the window, and its daily volatility now
    let mut series: Vec<(Vec<f64>, f64)> = Vec::new();
    let acct = standardize(&e.ret[lo..])?;
    series.push((acct, recent_sd(&e.ret)));
    let mut bench_ix = IndexMap::new();
    for (sym, bf) in &a.bench {
        let Some(z) = standardize(&bf.ret[lo..]) else { continue };
        let sd = model_vol(m, sym).map(|v| v / ann).unwrap_or_else(|| recent_sd(&bf.ret));
        bench_ix.insert(sym.clone(), series.len());
        series.push((z, sd));
    }
    // the open positions' underlyings
    let today_open: Vec<&crate::analysis::OpenPos> = a.open_positions.iter().filter(|p| p.qty != 0.0 && (!p.is_option || p.expiry.map(|x| x >= today).unwrap_or(false))).collect();
    let mut und_ix: IndexMap<String, (usize, f64)> = IndexMap::new();
    for p in &today_open {
        let u = if p.is_option { p.underlying.clone() } else { p.symbol.clone() };
        if und_ix.contains_key(&u) {
            continue;
        }
        let Some(c) = a.bundle.closes(&u).filter(|c| c.len() > 2) else { continue };
        let r = rets_on(&c, &e.dates);
        let Some(z) = standardize(&r[lo..]) else { continue };
        let sd = model_vol(m, &u).map(|v| v / ann).unwrap_or_else(|| recent_sd(&r));
        if !sd.is_finite() {
            continue;
        }
        let spot = m.and_then(|m| m.underlyings.get(&u)).and_then(|x| x.spot).or_else(|| Some(p.price).filter(|x| !p.is_option && *x > 0.0)).or_else(|| c.last().map(|x| x.1)).unwrap_or(f64::NAN);
        if !(spot > 0.0) {
            continue;
        }
        und_ix.insert(u, (series.len(), spot));
        series.push((z, sd));
    }
    if !series[0].1.is_finite() {
        return None;
    }

    // the days drawn: the same past day for every series
    let k = win.len();
    let mut rng = Rng::new(SEED);
    let draws: Vec<Vec<usize>> = (0..PATHS).map(|_| (0..DAYS).map(|_| ((rng.u01() * k as f64) as usize).min(k - 1)).collect()).collect();
    let ret_of = |s: usize, day: usize| -> f64 {
        let (z, sd) = &series[s];
        (z[day] * sd).max(-0.95)
    };
    let hist: Paths = draws.iter().map(|p| p.iter().map(|&d| ret_of(0, d)).collect()).collect();
    let bench = bench_ix.iter().map(|(sym, &s)| (sym.clone(), draws.iter().map(|p| p.iter().map(|&d| ret_of(s, d)).collect()).collect())).collect();

    // the account with its open trades: today's equity, plus each position's change in value along its path
    let eq0 = *e.equity.last()?;
    let open = (!today_open.is_empty() && eq0 > 0.0).then(|| {
        struct Leg {
            und: usize,
            spot: f64,
            qty: f64,
            mult: f64,
            opt: Option<(f64, char, NaiveDate, f64, f64)>, // strike, right, expiry, iv, value now (Black-Scholes)
        }
        let mut legs = Vec::new();
        for p in &today_open {
            let u = if p.is_option { p.underlying.clone() } else { p.symbol.clone() };
            let Some(&(s, spot)) = und_ix.get(&u) else { continue };
            let mult = if p.multiplier > 0.0 { p.multiplier } else if p.is_option { 100.0 } else { 1.0 };
            let opt = if p.is_option {
                let Some(c) = parse_occ(&p.symbol) else { continue };
                let iv = m.and_then(|m| m.trade_iv.get(&p.symbol)).map(|x| x.0)
                    .or_else(|| crate::jv::fpos(a.bundle.option_snapshots.get(&p.symbol).unwrap_or(&serde_json::Value::Null), "impliedVolatility"))
                    .unwrap_or(series[s].1 * ann);
                let v0 = rp::bs(spot, c.strike, rp::years(now, c.expiry), iv, c.right);
                Some((c.strike, c.right, c.expiry, iv, v0))
            } else {
                None
            };
            legs.push(Leg { und: s, spot, qty: p.qty, mult, opt });
        }
        let close_of: Vec<crate::util::Ts> = dates.iter().map(|d| crate::hours::regular_close(*d)).collect();
        draws
            .iter()
            .map(|p| {
                let mut px: Vec<f64> = vec![0.0; series.len()];
                for l in &legs {
                    px[l.und] = l.spot;
                }
                let mut settled: Vec<Option<f64>> = vec![None; legs.len()];
                let mut prev = eq0;
                let mut out = Vec::with_capacity(DAYS);
                for (t, &d) in p.iter().enumerate() {
                    for (_, &(s, _)) in &und_ix {
                        px[s] *= 1.0 + ret_of(s, d);
                    }
                    let mut eq = eq0;
                    for (i, l) in legs.iter().enumerate() {
                        let s = px[l.und];
                        eq += l.qty * l.mult * match l.opt {
                            None => s - l.spot,
                            Some((k, r, exp, iv, v0)) => {
                                let v = match settled[i] {
                                    Some(v) => v,
                                    None if dates[t] >= exp => {
                                        let v = if r == 'C' { (s - k).max(0.0) } else { (k - s).max(0.0) };
                                        settled[i] = Some(v);
                                        v
                                    }
                                    None => rp::bs(s, k, rp::years(&close_of[t], exp), iv, r),
                                };
                                v - v0
                            }
                        };
                    }
                    let eq = eq.max(0.0);
                    out.push(if prev > 0.0 { eq / prev - 1.0 } else { 0.0 });
                    prev = eq;
                }
                out
            })
            .collect()
    });
    Some(Forecast { dates, hist, open, bench })
}

/// Each path's level from ``start`` through its returns (``[path][day]``, without the start).
pub fn levels(start: f64, r: &Paths) -> Paths {
    r.iter()
        .map(|p| {
            let mut v = start;
            p.iter().map(|x| { v *= 1.0 + x; v }).collect()
        })
        .collect()
}

/// The paths' quantile ``q`` on each day.
pub fn quantile(paths: &Paths, q: f64) -> Vec<f64> {
    quantiles(paths, &[q]).pop().unwrap_or_default()
}

/// ``quantile`` at each of ``qs``, sorting each day's values once for all of them.
pub fn quantiles(paths: &Paths, qs: &[f64]) -> Vec<Vec<f64>> {
    let days = paths.first().map(|p| p.len()).unwrap_or(0);
    let mut out = vec![Vec::with_capacity(days); qs.len()];
    let mut v: Vec<f64> = Vec::with_capacity(paths.len());
    for t in 0..days {
        v.clear();
        v.extend(paths.iter().map(|p| p[t]).filter(|x| x.is_finite()));
        v.sort_by(|a, b| a.total_cmp(b));
        for (o, q) in out.iter_mut().zip(qs) {
            o.push(if v.is_empty() {
                f64::NAN
            } else {
                let u = (q * (v.len() - 1) as f64).clamp(0.0, (v.len() - 1) as f64);
                let (i, f) = (u.floor() as usize, u.fract());
                v[i] + (v[(i + 1).min(v.len() - 1)] - v[i]) * f
            });
        }
    }
    out
}

/// A 21-day rolling statistic of each path: ``hist`` (the past returns) followed by the path's, at each day ahead.
pub fn rolling(hist: &[f64], paths: &Paths, bench_hist: Option<&[f64]>, bench: Option<&Paths>, f: impl Fn(&[f64], Option<&[f64]>) -> f64) -> Paths {
    let h: Vec<f64> = hist.iter().rev().take(RECENT).rev().map(|x| if x.is_finite() { *x } else { 0.0 }).collect();
    let bh: Option<Vec<f64>> = bench_hist.map(|b| b.iter().rev().take(RECENT).rev().map(|x| if x.is_finite() { *x } else { 0.0 }).collect());
    paths
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let all: Vec<f64> = h.iter().chain(p.iter()).copied().collect();
            let ball: Option<Vec<f64>> = bh.as_ref().zip(bench).map(|(b, bp)| b.iter().chain(bp[i].iter()).copied().collect());
            (1..=p.len())
                .map(|t| {
                    let end = h.len() + t;
                    let st = end.saturating_sub(RECENT);
                    f(&all[st..end], ball.as_ref().map(|b| &b[st..end]))
                })
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_and_quantiles() {
        let r: Paths = vec![vec![0.1, 0.0], vec![-0.1, 0.0], vec![0.0, 0.0]];
        let l = levels(100.0, &r);
        assert!((l[0][1] - 110.0).abs() < 1e-9 && (l[1][0] - 90.0).abs() < 1e-9);
        assert_eq!(quantile(&l, 0.5), vec![100.0, 100.0]);
        assert!((quantile(&l, 0.0)[0] - 90.0).abs() < 1e-9 && (quantile(&l, 1.0)[0] - 110.0).abs() < 1e-9);
    }

    #[test]
    fn days_skip_weekends() {
        let d = days_after(NaiveDate::from_ymd_opt(2026, 12, 4).unwrap(), 2);
        assert_eq!(d, vec![NaiveDate::from_ymd_opt(2026, 12, 7).unwrap(), NaiveDate::from_ymd_opt(2026, 12, 8).unwrap()]);
    }
}
