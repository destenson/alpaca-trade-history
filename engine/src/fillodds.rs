//! Chance that an unfilled option order's limit is reached, by horizon: Monte Carlo on the
//! underlying (driftless GBM at the legs' IV) on the trading-day clock, re-pricing the combo every
//! half hour of each session with the calibrated leg models.

use chrono::{Duration, NaiveDate};

use crate::orders::PendingOrder;
use crate::hours;
use crate::reprice::{self as rp, Market};
use crate::util::{self, ny_date};

pub const SESSION: f64 = 6.5 / 24.0;
pub const STEPS: usize = 13;
pub const STEPS_LATER: usize = 3;
pub const PATHS: usize = 10_000;       // simulated paths (antithetic pairs)
pub const HORIZONS: [usize; 5] = [1, 2, 3, 5, 8];
pub const GTC_DAYS: i64 = 90;
const GRID: usize = 256;         // log-price grid the spread is priced on at each check

#[derive(Clone, Debug)]
pub struct FillOdds {
    pub sessions: usize,
    pub gtc: bool,
    pub last_day: NaiveDate,
    pub h: [Option<f64>; 5],
    pub expiry: Option<f64>,
    /// chance the order fills (before it expires; this session for DAY orders)
    pub p_fill: f64,
    /// chance it fills and then finishes in profit at the first expiration
    pub fill_and_profit: f64,
    /// chance of a profit at the first expiration given that it filled (None if no path filled)
    pub profit_if_filled: Option<f64>,
    /// expected P&L at the first expiration given that it filled at the limit, whole order in $
    pub ev_if_filled: Option<f64>,
    /// at Model: Kalman filter, how uncertain the chances are (see ``fill_odds_sd``)
    pub sd: Option<FillSd>,
}

/// Standard deviations of ``FillOdds``' chances: ``h``, ``expiry`` and ``p_fill``.
#[derive(Clone, Debug)]
pub struct FillSd {
    pub h: [Option<f64>; 5],
    pub expiry: Option<f64>,
    pub p_fill: f64,
}

use crate::pricing::bs;

pub fn sessions_until(start: &util::Ts, end_day: NaiveDate) -> usize {
    let mut d = ny_date(start);
    let mut n = 0;
    while d <= end_day {
        if hours::is_trading_day(d) {
            n += 1;
        }
        d += Duration::days(1);
    }
    n
}

/// The variance of the gaps over a span's breaks at the pace ``p`` (none without one).
fn p_gap(p: Option<&crate::kalman::Pace>, s: &hours::Span) -> f64 {
    p.map(|p| p.gap_over(s)).unwrap_or(0.0)
}

pub fn fill_odds(po: &PendingOrder, market: &Market, iv_shift: f64) -> Option<FillOdds> {
    fill_odds_at(po, market, iv_shift, 0.0)
}

/// ``fill_odds`` with the stock's volatility alone (not the legs') ``vol_shift`` (relative) higher.
fn fill_odds_at(po: &PendingOrder, market: &Market, iv_shift: f64, vol_shift: f64) -> Option<FillOdds> {
    let legs: Vec<_> = po.legs.iter().filter(|l| l.is_option() && l.model.is_some()).collect();
    if po.net.is_none() || po.spot.map(|s| s == 0.0).unwrap_or(true) || legs.is_empty() || legs.len() != po.legs.len() {
        return None;
    }
    let net = po.net.unwrap();
    let s0 = market.underlyings.get(&po.underlying).and_then(|u| u.spot).filter(|s| *s != 0.0).or(po.spot).unwrap();
    let t0 = market.valuation;
    let mut first = 1.0;
    if market.is_open {
        let close = hours::regular_close(ny_date(&t0));
        first = (util::secs(&t0, &close) / (hours::REGULAR_HOURS * 3600.0)).max(0.02);
    }
    let gtc = po.tif.to_lowercase() == "gtc";
    let mut last_day = legs.iter().map(|l| l.model.as_ref().unwrap().expiry).min().unwrap();
    if gtc {
        if let Some(sub) = po.submitted {
            last_day = last_day.min(ny_date(&(sub + Duration::days(GTC_DAYS))));
        }
    }
    let n_sess = if gtc { sessions_until(&t0, last_day).max(1) } else { 1 };
    let ivs: Vec<f64> = legs.iter().map(|l| l.model.as_ref().unwrap().iv).collect();
    // the stock moves at its legs' volatility; at Model: Kalman filter, at the pace its bars show (each path its
    // own, drifting and jumping as the filter has it, so the moves are fat-tailed), when it has bars
    let pace = market.underlyings.get(&po.underlying).and_then(|u| u.pace.clone()).filter(|_| market.kalman);
    let sigma = (pace.as_ref().map(|p| p.vol).unwrap_or_else(|| util::mean(&ivs)) * (1.0 + iv_shift) * (1.0 + vol_shift)).max(0.05);

    let key = if po.id.is_empty() { po.legs_label() } else { po.id.clone() };
    let seed = u64::from_str_radix(&util::sha1_hex(&key)[..8], 16).unwrap_or(0);
    let mut rng = util::Rng::new(seed);
    let half = PATHS / 2;
    let np = 2 * half;
    let mut log_s = vec![s0.ln(); np];
    let mut alive = vec![true; np];
    let mut hit_at = vec![usize::MAX; np];
    let models: Vec<(f64, f64, f64, char, f64)> = legs
        .iter()
        .map(|l| {
            let m = l.model.as_ref().unwrap();
            (l.ratio, m.strike, m.t, m.right, (m.iv * (1.0 + iv_shift)).max(1e-3))
        })
        .collect();
    let value = |s: f64, elapsed: f64| -> f64 {
        models.iter().map(|(ratio, k, t, right, iv)| ratio * bs(s, *k, (t - elapsed / rp::TRADING_DAYS).max(0.0), *iv, *right)).sum()
    };
    let t_end = models.iter().map(|m| m.2).fold(f64::INFINITY, f64::min) * rp::TRADING_DAYS;
    // at Model: Kalman filter, the order fills when its natural price reaches the limit, as its legs' quotes move:
    // the value plus the legs' half spreads, and a quote's surprise around it (each leg's, from its filter, through
    // its vega), drawn afresh at every check; without the legs' quotes in the filters, when the value reaches it
    let quotes: Option<(f64, f64)> = market.kalman.then(|| {
        let mut hs = 0.0;
        let mut wv = 0.0;
        for (l, m) in legs.iter().zip(&models) {
            let (h, w) = *market.kf_quote.get(&l.symbol)?;
            let vega = crate::pricing::vega(s0, m.1, m.2, m.4);
            hs += l.ratio.abs() * h;
            wv += (l.ratio * vega * w).powi(2);
        }
        Some((hs, wv.sqrt()))
    }).flatten();
    let scale = pace.as_ref().map(|p| p.scale(t_end.max(1.0), seed)).unwrap_or(1.0) * (1.0 + vol_shift);
    let mut hs: Vec<f64> = pace.as_ref().map(|p| (0..np).map(|_| p.draw(&mut rng)).collect()).unwrap_or_default();
    // at Model: Kalman filter, the stock is pulled toward its fair value (``Underlying::fair_gap``, ``kalman::pull``)
    // over the trading days its steps have covered so far (``done``)
    let fair = market.underlyings.get(&po.underlying).and_then(|u| u.fair_gap).filter(|_| market.kalman);
    let mut done = 0.0;
    // a break's weight in overnight gaps (``kalman::Pace::gap_over``), from ``from`` to the open after it
    let break_to = |from: &util::Ts, open: &util::Ts| p_gap(pace.as_deref(), &hours::span(from, open));
    let mut z = vec![0.0; half];
    // ``dt`` days on the trading-day clock; at Model: Kalman filter, a session's ``dt`` counts at the pace within
    // sessions and a break's (``open``) is the gap's ``gaps`` (its variance, ``kalman::Pace::gap_over``) instead
    let mut step = |log_s: &mut Vec<f64>, dt: f64, open: bool, gaps: f64, rng: &mut util::Rng| {
        let days = if pace.is_some() { if open { 0.0 } else { dt / SESSION } } else { dt };
        let drift = crate::kalman::pull(fair, done + days) - crate::kalman::pull(fair, done);
        done += days;
        if let Some(p) = &pace {
            let sessions = if open { 0.0 } else { dt / SESSION };
            for i in 0..np {
                let zh = rng.normal();
                let var = p.step(&mut hs[i], sessions, open, zh, rng) * scale * scale;
                log_s[i] += drift - 0.5 * (var + gaps) + crate::kalman::Pace::lean(var.sqrt(), zh, rng) + gaps.sqrt() * rng.normal();
            }
            return;
        }
        for zi in z.iter_mut() {
            *zi = rng.normal();
        }
        let var = sigma * sigma * dt / rp::TRADING_DAYS;
        let sd = var.sqrt();
        for i in 0..half {
            log_s[i] += drift - 0.5 * var + sd * z[i];
            log_s[i + half] += drift - 0.5 * var - sd * z[i];
        }
    };
    let mut elapsed = 0.0;
    let tol = 1e-9;
    let mut any_alive = true;
    // the session the order is checked in first (today's while it trades, else the next), and the gap still ahead
    // of it while the market is closed
    let mut day = if market.is_open { ny_date(&t0) } else { ny_date(&hours::next_open(&t0)) };
    if !market.is_open && pace.is_some() {
        step(&mut log_s, 0.0, true, break_to(&t0, &hours::regular_open(day)), &mut rng);
    }
    for k in 1..=n_sess {
        let sess = SESSION * if k == 1 { first } else { 1.0 };
        let m = if k <= *HORIZONS.last().unwrap() { STEPS } else { STEPS_LATER };
        for c in 0..=m {
            if c > 0 {
                let dt = sess / m as f64;
                step(&mut log_s, dt, false, 0.0, &mut rng);
                elapsed += dt;
            }
            if !any_alive {
                break;
            }
            // Price the spread on a grid of log-prices spanning the live paths, then classify each path
            // from the grid; only paths in a grid cell where the limit is crossed are priced exactly.
            let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
            for i in 0..np {
                if alive[i] {
                    lo = lo.min(log_s[i]);
                    hi = hi.max(log_s[i]);
                }
            }
            let dx = (hi - lo) / (GRID - 1) as f64;
            if let Some((hs, wsd)) = quotes {
                // the value read off the grid, then the natural price with this check's quote surprise
                let vals: Vec<f64> = if dx > 1e-12 { (0..GRID).map(|g| value((lo + g as f64 * dx).exp(), elapsed)).collect() } else { vec![] };
                any_alive = false;
                for i in 0..np {
                    if !alive[i] {
                        continue;
                    }
                    let v = if vals.is_empty() {
                        value(log_s[i].exp(), elapsed)
                    } else {
                        let u = (log_s[i] - lo) / dx;
                        let g = (u as usize).min(GRID - 2);
                        let w = (u - g as f64).clamp(0.0, 1.0);
                        vals[g] * (1.0 - w) + vals[g + 1] * w
                    };
                    if v + hs + wsd * rng.normal() <= net + tol {
                        hit_at[i] = k;
                        alive[i] = false;
                    } else {
                        any_alive = true;
                    }
                }
                continue;
            }
            let fills: Vec<bool> = if dx > 1e-12 {
                (0..GRID).map(|g| value((lo + g as f64 * dx).exp(), elapsed) <= net + tol).collect()
            } else {
                vec![]
            };
            any_alive = false;
            for i in 0..np {
                if !alive[i] {
                    continue;
                }
                let hit = if fills.is_empty() {
                    value(log_s[i].exp(), elapsed) <= net + tol
                } else {
                    let g = (((log_s[i] - lo) / dx) as usize).min(GRID - 2);
                    if fills[g] == fills[g + 1] { fills[g] } else { value(log_s[i].exp(), elapsed) <= net + tol }
                };
                if hit {
                    hit_at[i] = k;
                    alive[i] = false;
                } else {
                    any_alive = true;
                }
            }
        }
        if k < n_sess {
            let gap = 1.0 - SESSION;
            let next = hours::next_trading_day(day);
            let g = break_to(&hours::session_close(day), &hours::regular_open(next));
            step(&mut log_s, gap, true, g, &mut rng);
            elapsed += gap;
            day = next;
        }
        if !any_alive {
            break;
        }
    }
    // carry every path on to the first expiration (one exact lognormal step; with the pace, a day a step: its
    // session and the gap before it) and settle the filled ones
    if pace.is_some() {
        let g = p_gap(pace.as_deref(), &hours::Span { nights: 1.0, ..Default::default() });
        while t_end > elapsed + 1e-9 {
            let d = (t_end - elapsed).min(1.0);
            step(&mut log_s, 0.0, true, g * d, &mut rng);
            step(&mut log_s, d * SESSION, false, 0.0, &mut rng);
            elapsed += d;
        }
    } else if t_end > elapsed {
        step(&mut log_s, t_end - elapsed, false, 0.0, &mut rng);
    }
    let (mut n_fill, mut n_win, mut pnl) = (0usize, 0usize, 0.0);
    for i in 0..np {
        if hit_at[i] != usize::MAX {
            let p = value(log_s[i].exp(), t_end.max(elapsed)) - net;
            n_fill += 1;
            pnl += p;
            if p > tol {
                n_win += 1;
            }
        }
    }
    let frac = |h: usize| hit_at.iter().filter(|x| **x <= h).count() as f64 / np as f64;
    let mut hs = [None; 5];
    for (i, h) in HORIZONS.iter().enumerate() {
        if gtc || *h == 1 {
            hs[i] = Some(frac(*h));
        }
    }
    Some(FillOdds {
        sessions: n_sess,
        gtc,
        last_day,
        h: hs,
        expiry: if gtc { Some(n_fill as f64 / np as f64) } else { None },
        p_fill: n_fill as f64 / np as f64,
        fill_and_profit: n_win as f64 / np as f64,
        profit_if_filled: if n_fill > 0 { Some(n_win as f64 / n_fill as f64) } else { None },
        ev_if_filled: if n_fill > 0 { Some(pnl / n_fill as f64 * po.units * po.mult()) } else { None },
        sd: None,
    })
}

/// ``fill_odds``, and at Model: Kalman filter how uncertain its chances are: half the change in each when the
/// stock's volatility is one standard error higher and lower (its filtered pace's, or without its bars the legs'
/// filtered volatilities'), the legs' values held as they are (their own errors are in the quotes' surprises),
/// together with the simulation's sampling error. The same seed runs every time, so the
/// change comes from the volatility alone.
pub fn fill_odds_sd(po: &PendingOrder, market: &Market) -> Option<FillOdds> {
    let mut f = fill_odds(po, market, 0.0)?;
    if !market.kalman {
        return Some(f);
    }
    let pace = market.underlyings.get(&po.underlying).and_then(|u| u.pace.as_ref()).map(|p| p.rel);
    let leg_rel = || {
        let r: Vec<f64> = po.legs.iter().filter_map(|l| market.kf.get(&l.symbol).filter(|(v, _)| *v > 0.0).map(|(v, sd)| sd / v)).collect();
        (!r.is_empty()).then(|| util::mean(&r))
    };
    let Some(rel) = pace.or_else(leg_rel).map(|r| r.clamp(0.0, 0.9)) else { return Some(f) };
    let (Some(hi), Some(lo)) = (fill_odds_at(po, market, 0.0, rel), fill_odds_at(po, market, 0.0, -rel)) else { return Some(f) };
    let np = (2 * (PATHS / 2)) as f64;
    let sd = |p: f64, a: f64, b: f64| ((a - b) / 2.0).hypot((p * (1.0 - p) / np).sqrt());
    let mut h = [None; 5];
    for i in 0..5 {
        h[i] = match (f.h[i], hi.h[i], lo.h[i]) {
            (Some(p), Some(a), Some(b)) => Some(sd(p, a, b)),
            _ => None,
        };
    }
    let expiry = match (f.expiry, hi.expiry, lo.expiry) {
        (Some(p), Some(a), Some(b)) => Some(sd(p, a, b)),
        _ => None,
    };
    f.sd = Some(FillSd { h, expiry, p_fill: sd(f.p_fill, hi.p_fill, lo.p_fill) });
    Some(f)
}
