//! The app's one option-pricing core: Black-Scholes, its vega, implied volatility, time to expiration, the
//! volatility smile and the chance of finishing below a price. Everything that prices an option uses these: the
//! engine directly, and the web app's Strategy explorer and payoff charts through the WebAssembly exports in lib.rs
//! (``aa_bs`` and the rest), so every tab gets the same numbers.
//!
//! Conventions: time is trading time to the expiration's 4:00 PM ET close, each trading day's 24 hours counted, at
//! 252 trading days a year (``years``); the interest rate is ``R`` (4%) everywhere; no dividends.

use chrono::NaiveDate;

use crate::util::Ts;

/// The interest rate every price is computed at.
pub const R: f64 = 0.04;
/// Trading days in a year: time to expiration is counted in them.
pub const TRADING_DAYS: f64 = 252.0;
/// The shortest time to expiration priced (one minute, in trading days): at and after the close an option is
/// still worth a hair more than its intrinsic value, so implied volatility stays solvable.
const MIN_DAYS: f64 = 60.0 / 86400.0;

/// The standard normal distribution function.
pub fn ncdf(x: f64) -> f64 {
    0.5 * libm::erfc(-x / std::f64::consts::SQRT_2)
}

/// The standard normal density.
pub fn npdf(x: f64) -> f64 {
    (-0.5 * x * x).exp() / (2.0 * std::f64::consts::PI).sqrt()
}

/// Years from ``t0`` to ``expiry``'s close (4:00 PM ET), in trading time: ``trading_days`` over 252, at least a minute.
pub fn years(t0: &Ts, expiry: NaiveDate) -> f64 {
    crate::reprice::trading_days(t0, &crate::reprice::expiry_time(expiry)).max(MIN_DAYS) / TRADING_DAYS
}

/// Black-Scholes value of a call (``right`` 'C') or put at stock price ``s``, strike ``k``, ``t`` years and volatility
/// ``iv``, at the rate ``R``. Intrinsic value at or after expiration, or without a volatility.
pub fn bs(s: f64, k: f64, t: f64, iv: f64, right: char) -> f64 {
    if t <= 0.0 || iv <= 0.0 || s <= 0.0 || k <= 0.0 {
        return if right == 'C' { (s - k).max(0.0) } else { (k - s).max(0.0) };
    }
    let v = iv * t.sqrt();
    let d1 = ((s / k).ln() + (R + 0.5 * iv * iv) * t) / v;
    let d2 = d1 - v;
    let df = (-R * t).exp();
    if right == 'C' {
        s * ncdf(d1) - k * df * ncdf(d2)
    } else {
        k * df * ncdf(-d2) - s * ncdf(-d1)
    }
}

/// Black-Scholes vega: the value's change per 1.00 of volatility (the same for a call and a put).
pub fn vega(s: f64, k: f64, t: f64, iv: f64) -> f64 {
    if t <= 0.0 || iv <= 0.0 || s <= 0.0 || k <= 0.0 {
        return 0.0;
    }
    let v = iv * t.sqrt();
    let d1 = ((s / k).ln() + (R + 0.5 * iv * iv) * t) / v;
    s * npdf(d1) * t.sqrt()
}

/// The volatility at which ``bs`` gives ``price`` (bisection between 0.1% and 1000%); None when the price is outside
/// what any volatility gives (at or below the discounted intrinsic value, or at or above the stock or discounted strike).
pub fn implied_vol(price: f64, s: f64, k: f64, t: f64, right: char) -> Option<f64> {
    if !(price > 0.0 && s > 0.0 && k > 0.0 && t > 0.0) {
        return None;
    }
    let disc = k * (-R * t).exp();
    let lo_b = if right == 'C' { (s - disc).max(0.0) } else { (disc - s).max(0.0) };
    let hi_b = if right == 'C' { s } else { disc };
    if !(lo_b + 1e-4 < price && price < hi_b) {
        return None;
    }
    let (mut lo, mut hi) = (1e-3, 10.0);
    for _ in 0..100 {
        let m = (lo + hi) / 2.0;
        if bs(s, k, t, m, right) > price {
            hi = m;
        } else {
            lo = m;
        }
    }
    let v = (lo + hi) / 2.0;
    (1e-3 < v && v < 9.9).then_some(v)
}

/// The volatility smile of one expiration from each strike's (strike, call IV, put IV): the out-of-the-money side's
/// IV (puts below ``spot``, calls above it; the other side when that one has none; their average at ``spot``), as
/// (strike, iv) in strike order.
pub fn smile(ivs: &[(f64, Option<f64>, Option<f64>)], spot: f64) -> Vec<(f64, f64)> {
    let ok = |v: Option<f64>| v.filter(|x| *x > 0.0 && x.is_finite());
    let mut out: Vec<(f64, f64)> = ivs
        .iter()
        .filter_map(|&(k, c, p)| {
            let (c, p) = (ok(c), ok(p));
            let v = if k < spot { p.or(c) } else if k > spot { c.or(p) } else { match (c, p) { (Some(a), Some(b)) => Some((a + b) / 2.0), (a, b) => a.or(b) } };
            v.map(|v| (k, v))
        })
        .collect();
    out.sort_by(|a, b| crate::util::fcmp(a.0, b.0));
    out
}

/// The smile's IV at price ``x``: straight lines between its strikes, flat beyond them. None for an empty smile.
pub fn vol_at(sm: &[(f64, f64)], x: f64) -> Option<f64> {
    let first = sm.first()?;
    if x <= first.0 {
        return Some(first.1);
    }
    for w in sm.windows(2) {
        let ((a, va), (b, vb)) = (w[0], w[1]);
        if x <= b {
            return Some(if b > a { va + (vb - va) * (x - a) / (b - a) } else { vb });
        }
    }
    sm.last().map(|p| p.1)
}

/// The chance the stock finishes at or below ``x`` in ``t`` years, under the distribution the smile ``sm`` prices in:
/// the slope of the put price in the strike, N(−d2) plus vega times the smile's slope there (taken over a quarter of
/// a standard move either side, so noise between neighboring strikes doesn't swing it). ``mu``: the stock's expected
/// log move by then beyond the smile's (the pull toward its fair value, ``kalman::pull``), which shifts the whole
/// distribution. The rate's own drift is left out, as the chance of profit always has.
pub fn smile_cdf(sm: &[(f64, f64)], spot: f64, t: f64, x: f64, mu: f64) -> f64 {
    if !(x > 0.0) {
        return 0.0;
    }
    if !x.is_finite() {
        return 1.0;
    }
    // with the drift, the stock ends at or below x as often as it would without it at or below x·e^(−mu)
    let x = x * (-mu).exp();
    let v = vol_at(sm, x).unwrap_or(0.0);
    if !(v > 0.0) || !(t > 0.0) {
        return if x >= spot { 1.0 } else { 0.0 };
    }
    let sd = v * t.sqrt();
    let h = (0.25 * spot * sd).max(1e-6);
    let lo = (x - h).max(1e-9);
    let slope = (vol_at(sm, x + h).unwrap_or(v) - vol_at(sm, lo).unwrap_or(v)) / (x + h - lo);
    let d1 = (spot / x).ln() / sd + sd / 2.0;
    let d2 = d1 - sd;
    let vg = spot * npdf(d1) * t.sqrt();
    (ncdf(-d2) + vg * slope).clamp(0.0, 1.0)
}

/// IV at strike ``k`` for a contract with none of its own, from a smile ``sm`` ((strike, iv) in strike order):
/// the smile's own value at ``k`` when it has one, else a least-squares parabola in ln(strike / spot) through
/// up to 3 strikes below and 3 above (a line through 2, the one IV of 1). With neighbors on one side only, the
/// value is held within their lowest and highest IVs.
pub fn fit_iv(sm: &[(f64, f64)], spot: f64, k: f64) -> Option<f64> {
    if let Some(p) = sm.iter().find(|p| (p.0 - k).abs() < 1e-6) {
        return Some(p.1);
    }
    let below: Vec<(f64, f64)> = sm.iter().filter(|p| p.0 < k).copied().collect();
    let above: Vec<(f64, f64)> = sm.iter().filter(|p| p.0 > k).take(3).copied().collect();
    let below = &below[below.len().saturating_sub(3)..];
    let pts: Vec<(f64, f64)> = below.iter().chain(above.iter()).copied().collect();
    if pts.is_empty() || !(spot > 0.0) {
        return None;
    }
    let xs: Vec<f64> = pts.iter().map(|p| (p.0 / spot).ln()).collect();
    let ys: Vec<f64> = pts.iter().map(|p| p.1).collect();
    let x0 = (k / spot).ln();
    let mut iv = if pts.len() == 1 {
        ys[0]
    } else {
        let n = if pts.len() >= 3 { 3 } else { 2 };
        let mut a = vec![vec![0.0; n + 1]; n];
        for (x, y) in xs.iter().zip(&ys) {
            let pw = [1.0, *x, x * x];
            for r in 0..n {
                for c in 0..n {
                    a[r][c] += pw[r] * pw[c];
                }
                a[r][n] += pw[r] * y;
            }
        }
        let mut singular = false;
        for c in 0..n {
            let p = (c..n).max_by(|&i, &j| crate::util::fcmp(a[i][c].abs(), a[j][c].abs())).unwrap_or(c);
            a.swap(c, p);
            if a[c][c].abs() < 1e-14 {
                singular = true;
                break;
            }
            for r in 0..n {
                if r != c {
                    let f = a[r][c] / a[c][c];
                    for j in c..=n {
                        a[r][j] -= f * a[c][j];
                    }
                }
            }
        }
        if singular {
            ys.iter().sum::<f64>() / ys.len() as f64
        } else {
            let co: Vec<f64> = (0..n).map(|i| a[i][n] / a[i][i]).collect();
            co[0] + co[1] * x0 + if n == 3 { co[2] * x0 * x0 } else { 0.0 }
        }
    };
    if below.is_empty() || above.is_empty() {
        let (lo, hi) = ys.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), v| (l.min(*v), h.max(*v)));
        iv = iv.clamp(lo, hi);
    }
    (iv > 0.0 && iv.is_finite()).then_some(iv)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::from_ny;

    fn d(y: i32, m: u32, dd: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, dd).unwrap()
    }

    #[test]
    fn put_call_parity_and_known_value() {
        let (s, k, t, iv) = (100.0, 105.0, 0.5, 0.3);
        let (c, p) = (bs(s, k, t, iv, 'C'), bs(s, k, t, iv, 'P'));
        assert!((c - p - (s - k * (-R * t).exp())).abs() < 1e-10);
        // textbook value: S=100, K=100, T=1, sigma=0.2, r=4%
        assert!((bs(100.0, 100.0, 1.0, 0.2, 'C') - 9.925_053).abs() < 1e-5);
    }

    #[test]
    fn implied_vol_round_trips() {
        for right in ['C', 'P'] {
            let p = bs(50.0, 55.0, 0.2, 0.42, right);
            assert!((implied_vol(p, 50.0, 55.0, 0.2, right).unwrap() - 0.42).abs() < 1e-8);
        }
        assert!(implied_vol(0.0, 50.0, 55.0, 0.2, 'C').is_none());
    }

    #[test]
    fn vega_matches_difference() {
        let h = 1e-5;
        let num = (bs(80.0, 75.0, 0.3, 0.25 + h, 'P') - bs(80.0, 75.0, 0.3, 0.25 - h, 'P')) / (2.0 * h);
        assert!((vega(80.0, 75.0, 0.3, 0.25) - num).abs() < 1e-5);
    }

    #[test]
    fn years_count_trading_time_to_the_close() {
        // Friday noon to the next Friday's close: 4.5 weekdays... plus the Friday afternoon itself
        let t0 = from_ny(d(2026, 3, 6), 12, 0, 0);
        let y = years(&t0, d(2026, 3, 13));
        assert!((y * TRADING_DAYS - (0.5 + 4.0 + 16.0 / 24.0)).abs() < 1e-9);
        // after the close on expiration day: the one-minute floor
        let late = from_ny(d(2026, 3, 13), 17, 0, 0);
        assert!((years(&late, d(2026, 3, 13)) * TRADING_DAYS - MIN_DAYS).abs() < 1e-12);
    }

    #[test]
    fn smile_cdf_flat_is_lognormal_and_drift_shifts_it() {
        let sm = vec![(90.0, 0.3), (110.0, 0.3)];
        let (spot, t) = (100.0f64, 0.25f64);
        let sd = 0.3 * t.sqrt();
        let want = ncdf(((105.0f64 / spot).ln() + 0.5 * sd * sd) / sd);
        assert!((smile_cdf(&sm, spot, t, 105.0, 0.0) - want).abs() < 1e-9);
        assert!(smile_cdf(&sm, spot, t, 105.0, 0.05) < smile_cdf(&sm, spot, t, 105.0, 0.0));
    }
}
