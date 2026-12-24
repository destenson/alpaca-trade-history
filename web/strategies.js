// Strategy explorer: a tab of the report in the web app. Pick a strategy on a real underlying: only listed
// expirations and strikes (Alpaca's contract list), priced at the live bid/ask of each contract (Alpaca's
// option chain). Buy or sell the whole strategy, see its P/L at expiration at the mid and at the natural
// price, drag the strike handles on the chart, optionally overlay the open position in that name, and place
// it as an order through the app's review-and-confirm popup. Nothing is sent without that confirmation.

import './payoff.js';     // sets globalThis.aaPayoff, the shared payoff chart

// the same pinned build (and SRI hash) the report uses: engine/src/report/mod.rs
import { nyDay, nyMin, nyAt, stockLive, tradingDayOf, inRegularHours, expClose, sessionClose, justClosed, isTradingDay, tradingDaysBetween, nextRegularOpen, REGULAR_CLOSE, setOptionsHours, optionsExtendedList, optionsOpen, nextOptionsOpen, latestSessionOpen } from './hours.js';
import { INTRADAY_DAYS, savedGet, savedPut } from './data.js';
import { timeAxis } from './backtest.js';
export { expClose };

const PLOTLY_CDN = 'https://cdn.jsdelivr.net/npm/plotly.js-dist-min@2.35.2/plotly.min.js';
const PLOTLY_SRI = 'sha384-cCVCZkAjYNxaYKbM8lsArLznDF/SvMFr1jcZrvOpSTCa0W40ZAdLzHCEulnUa5i7';
const PICK_KEY = 'alpaca-analyzer.strategies.pick';
const TICKER = /^[A-Z][A-Z0-9.]{0,9}$/;
// Index options' other roots, by their underlying (Alpaca's Index Options page): a contract, a held position or a
// typed symbol under one of them belongs to the index. Roots seen in a contract list are added (loadContracts).
const ROOT_UND = new Map([['SPXW', 'SPX'], ['SPXO', 'SPX'], ['VIXW', 'VIX'], ['DJXW', 'DJX']]);
const undOf = (root) => ROOT_UND.get(root) || root;
const OCC = /^([A-Z0-9.]{1,6}?)(\d{6})([CP])(\d{8})$/;
const Payoff = globalThis.aaPayoff;     // the shared payoff chart (payoff.js)

// Legs in the "Buy" orientation: k = strike offset in widths from the at-the-money strike, q = ratio
// (negative = sold). "Sell" flips every leg. Stock legs ('S') are 100 shares per unit.
const C = (k, q = 1) => ({ t: 'C', k, q }), P = (k, q = 1) => ({ t: 'P', k, q }), S = (q = 1) => ({ t: 'S', k: 0, q });
export const STRATEGIES = [
  { id: 'call', group: 'Single', names: ['Long call', 'Short call'], side: 'buy', legs: [C(0)] },
  { id: 'put', group: 'Single', names: ['Long put', 'Short put'], side: 'buy', legs: [P(0)] },
  { id: 'call-vert', group: 'Verticals', names: ['Bull call spread', 'Bear call spread'], side: 'buy', legs: [C(0), C(1, -1)] },
  { id: 'put-vert', group: 'Verticals', names: ['Bear put spread', 'Bull put spread'], side: 'buy', legs: [P(0), P(-1, -1)] },
  { id: 'straddle', group: 'Volatility', names: ['Long straddle', 'Short straddle'], side: 'buy', legs: [C(0), P(0)] },
  { id: 'strangle', group: 'Volatility', names: ['Long strangle', 'Short strangle'], side: 'buy', legs: [P(-1), C(1)] },
  { id: 'iron-condor', group: 'Wings', names: ['Reverse iron condor', 'Iron condor'], side: 'sell', legs: [P(-2, -1), P(-1), C(1), C(2, -1)] },
  { id: 'iron-fly', group: 'Wings', names: ['Reverse iron butterfly', 'Iron butterfly'], side: 'sell', legs: [P(-1, -1), P(0), C(0), C(1, -1)] },
  { id: 'call-fly', group: 'Wings', names: ['Long call butterfly', 'Short call butterfly'], side: 'buy', legs: [C(-1), C(0, -2), C(1)] },
  { id: 'put-fly', group: 'Wings', names: ['Long put butterfly', 'Short put butterfly'], side: 'buy', legs: [P(1), P(0, -2), P(-1)] },
  { id: 'call-ratio', group: 'Ratios', names: ['Call ratio spread (1×2)', 'Call backspread (1×2)'], side: 'buy', legs: [C(0), C(1, -2)] },
  { id: 'put-ratio', group: 'Ratios', names: ['Put ratio spread (1×2)', 'Put backspread (1×2)'], side: 'buy', legs: [P(0), P(-1, -2)] },
  { id: 'risk-reversal', group: 'Ratios', names: ['Risk reversal (bullish)', 'Risk reversal (bearish)'], side: 'buy', legs: [P(-1, -1), C(1)] },
  { id: 'covered-call', group: 'With shares', names: ['Covered call', 'Short stock + long call'], side: 'buy', legs: [S(), C(1, -1)] },
  { id: 'protective-put', group: 'With shares', names: ['Protective put', 'Short stock + short put'], side: 'buy', legs: [S(), P(-1)] },
  { id: 'collar', group: 'With shares', names: ['Collar', 'Short stock + reverse collar'], side: 'buy', legs: [S(), P(-1), C(1, -1)] },
];
// The strategies the chooser and the scan offer: Alpaca allows no uncovered short options at any options level, so
// those whose usual orientation (the chip's) sells more calls than it buys calls and shares, or more puts than it
// buys (the ratio spreads and the risk reversal), are left out; the rest still name your own orders and positions
// The scan leaves out a candidate whose whole profit zone lies more than this many standard deviations from where the
// model expects the price at expiration (its median), unless the checkbox lets them through
const REACH_SD = 2;
const OFFERED = STRATEGIES.filter((s) => {
  const n = (t) => s.legs.reduce((a, l) => a + (l.t === t || (t === 'C' && l.t === 'S') ? l.q : 0), 0) * (s.side === 'buy' ? 1 : -1);
  return n('C') >= 0 && n('P') >= 0;
});

// ------------------------------------------------------------------------------- pricing
// Every price, implied volatility, time to expiration and chance of finishing below a price comes from the engine's one
// pricing core (engine/src/pricing.rs) through its exports, so the explorer's numbers are the other tabs' numbers: time
// in trading days to the expiration's 4:00 PM ET close (252 a year), at the engine's interest rate (4%). The page's own
// engine instance for it (stateless), set up by pricingReady before anything is priced; it also becomes
// globalThis.aaPricing, which the payoff charts (payoff.js) price with.
let PX = null;
export async function pricingReady(mod) {
  if (PX) return true;
  if (!mod) return false;
  try {
    const x = (await WebAssembly.instantiate(mod, {})).exports;
    if (typeof x.aa_bs !== 'function') return false;
    PX = x;
    globalThis.aaPricing = { bs, vega, ncdf };
    return true;
  } catch (e) { console.warn('Pricing core failed to load:', e); return false; }
}
const ncdf = (x) => (PX ? PX.aa_ncdf(x) : NaN);
/** Black-Scholes value (at the engine's rate) of a call ('C') or put at stock price s, strike k, t years and volatility sigma. */
export function bs(s, k, t, sigma, right) {
  return PX ? PX.aa_bs(s, k, t, sigma, right === 'C' ? 1 : 0) : NaN;
}
/** Black-Scholes vega (per 1.00 of volatility). */
export const vega = (s, k, t, sigma) => (PX ? PX.aa_vega(s, k, t, sigma) : NaN);
/** Years from `now` (ms) to the close of expiration `exp` ('YYYY-MM-DD'), in trading time (the engine's pricing::years). */
export function yearsTo(exp, now = Date.now()) {
  return PX ? PX.aa_years(now, +exp.replaceAll('-', '')) : NaN;
}
// a smile ([strike, iv] pairs) copied into the engine's memory for its smile functions: the latest few are kept
const smiles = new Map();
function smileIn(sm) {
  let h = smiles.get(sm);
  if (h && PX.memory.buffer.byteLength >= h.p + 16 * sm.length) return h;
  const raw = PX.aa_alloc(16 * Math.max(sm.length, 1) + 8), p = (raw + 7) & ~7;
  const a = new Float64Array(PX.memory.buffer, p, 2 * sm.length);
  sm.forEach(([k, v], i) => { a[2 * i] = k; a[2 * i + 1] = v; });
  h = { raw, p, size: 16 * Math.max(sm.length, 1) + 8 };
  smiles.set(sm, h);
  if (smiles.size > 16) { const [k0, h0] = smiles.entries().next().value; smiles.delete(k0); PX.aa_free(h0.raw, h0.size); }
  return h;
}
const nan2null = (v) => (Number.isFinite(v) ? v : null);
// The volatility smile of one expiration: each strike's IV, from the out-of-the-money side (puts below the
// price, calls above it; the other side when that one has none), as [strike, iv] in strike order.
export function smile(ivs, spot) {
  const out = [];
  for (const [k, c, p] of ivs) {
    const v = k < spot ? (p || c) : k > spot ? (c || p) : (c && p ? (c + p) / 2 : c || p);
    if (v > 0) out.push([k, v]);
  }
  return out.sort((a, b) => a[0] - b[0]);
}
/** IV at strike x: straight lines between the smile's strikes, flat beyond them (the engine's pricing::vol_at). */
export function volAt(sm, x) {
  if (!sm.length || !PX) return null;
  return nan2null(PX.aa_vol_at(smileIn(sm).p, sm.length, x));
}
/** IV at strike k for a contract with none of its own, from a smile `sm` ([strike, iv] in strike order): the engine's
 *  pricing::fit_iv (the smile's own value at k, else a least-squares parabola in log(strike / spot) through up to 3
 *  strikes below and 3 above). { iv, lo, hi } (the strikes used), or null with none. */
export function fitIv(sm, spot, k) {
  if (!PX || !sm.length) return null;
  const iv = nan2null(PX.aa_fit_iv(smileIn(sm).p, sm.length, spot, k));
  if (!(iv > 0)) return null;
  if (sm.some((p) => Math.abs(p[0] - k) < 1e-6)) return { iv, lo: k, hi: k };
  const pts = [...sm.filter((p) => p[0] < k).slice(-3), ...sm.filter((p) => p[0] > k).slice(0, 3)];
  return { iv, lo: pts[0][0], hi: pts[pts.length - 1][0] };
}
/** The chance the stock finishes at or below x, from `qs`: evenly spaced quantiles of its log move (the engine's
 *  fat-tailed moves at Model: Kalman filter, see kf.pace), straight between them. */
export function moveCdf(qs, spot, x) {
  if (!(x > 0)) return 0;
  if (!Number.isFinite(x)) return 1;
  const m = Math.log(x / spot), n = qs.length;
  if (m < qs[0]) return 0.5 / n * Math.max(0, 1 - (qs[0] - m) / Math.max(qs[1] - qs[0], 1e-9));
  if (m >= qs[n - 1]) return 1 - 0.5 / n * Math.max(0, 1 - (m - qs[n - 1]) / Math.max(qs[n - 1] - qs[n - 2], 1e-9));
  let lo = 0, hi = n - 1;
  while (hi - lo > 1) { const c = (lo + hi) >> 1; if (qs[c] <= m) lo = c; else hi = c; }
  return (lo + 0.5 + (m - qs[lo]) / Math.max(qs[hi] - qs[lo], 1e-12)) / n;
}
/** A quantile p of `qs` (as for moveCdf), as a price. */
export const moveAt = (qs, spot, p) => {
  const u = Math.min(Math.max(p * qs.length - 0.5, 0), qs.length - 1), i = Math.floor(u), j = Math.min(i + 1, qs.length - 1);
  return spot * Math.exp(qs[i] + (qs[j] - qs[i]) * (u - i));
};
/** The chance the stock finishes at or below x in t years under the distribution the smile prices in, its whole
 *  distribution moved by `mu` (the stock's expected log move by then: its pull toward its fair value): the engine's
 *  pricing::smile_cdf. */
export function smileCdf(sm, spot, t, x, mu = 0) {
  if (!(x > 0)) return 0;
  if (!Number.isFinite(x)) return 1;
  if (!PX) return NaN;
  return PX.aa_smile_cdf(smileIn(sm).p, sm.length, spot, t, x, mu);
}
/** The volatility at which Black-Scholes gives `price` (the engine's pricing::implied_vol); null when no volatility does. */
export function impliedVol(price, s, k, t, right) {
  return PX ? nan2null(PX.aa_iv(price, s, k, t, right === 'C' ? 1 : 0)) : null;
}
// A trading day's stock sessions (hours.js): the overnight session from 20:00 the evening before, pre-market,
// regular hours and after hours to 20:00; `sessionDay` is the trading day a print counts toward (null when nothing
// trades then)
const sessionDay = (ms) => (stockLive(ms) ? tradingDayOf(ms) : null);
/** Low and high of each trading day's stock sessions (overnight from 20:00 the evening before, to 20:00) over the
 *  last week, per symbol, from 5-minute bars (from the header's Feed, see Alpaca.stockBars): {symbol: {day: [low, high]}}. */
export async function sessionHiLo(api, data, symbols, since = null) {
  const out = {};
  if (!symbols.length) return out;
  // (from as far back as the other 5-minute bars, so the shared cache serves both from one download; only the last week is used)
  const from = since ?? Date.now() - 7 * 864e5;
  const start = new Date(since ?? Date.now() - INTRADAY_DAYS * 864e5).toISOString();
  const raw = (await api.stockBars(symbols, '5Min', start).catch(() => ({ bars: {} }))).bars;
  for (const [sym, bars] of Object.entries(raw)) {
    const days = {};
    for (const b of bars) {
      const t = Date.parse(b.t), d = Number.isFinite(t) && t >= from ? sessionDay(t) : null;
      if (!d || !(b.l > 0) || !(b.h > 0)) continue;
      const r = days[d];
      days[d] = r ? [Math.min(r[0], b.l), Math.max(r[1], b.h)] : [b.l, b.h];
    }
    out[sym] = days;
  }
  return out;
}
/** The underlying's range over the last day, [low, high]: the latest trading day's sessions (overnight from 20:00
 *  the evening before, to 20:00) and, while one is trading, the current day's too. `days` is the symbol's
 *  sessionHiLo entry; `snaps` its stock snapshot or snapshots (default and overnight feeds), whose latest trades
 *  and minute bars cover the minutes the bars don't reach yet. */
export function dayRange(days, snaps, now = Date.now()) {
  const today = tradingDayOf(now), cur = sessionDay(now);
  const live = [];        // the current trading day's prints from the snapshots
  const inCur = (t) => t && cur && sessionDay(Date.parse(t)) === cur;
  for (const snap of [snaps].flat()) {
    const tr = snap?.latestTrade, mb = snap?.minuteBar;
    if (tr?.p > 0 && inCur(tr.t)) live.push([tr.p, tr.p]);
    if (mb?.l > 0 && mb?.h > 0 && inCur(mb.t)) live.push([mb.l, mb.h]);
  }
  const ds = Object.keys(days || {}).filter((d) => d <= today).sort();
  const open = !!cur && (ds.includes(cur) || live.length > 0);
  let use;
  if (open) {
    const prev = ds.filter((d) => d < cur).pop();
    use = [...(prev ? [days[prev]] : []), ...(days[cur] ? [days[cur]] : []), ...live];
  } else {
    const last = ds.pop();
    use = last ? [days[last]] : [];
  }
  if (!use.length) return null;
  return [Math.min(...use.map((r) => r[0])), Math.max(...use.map((r) => r[1]))];
}
// ------------------------------------------------------------------ 72-bar MA and Bollinger bands
export const BB_N = 72, BB_K = 2, BB_RANK = 250;
/** The timeframes the MA and bands are worked out on: regular-hours bars only (the hour's bars from 9:30, built from
 *  30-minute bars), `min` its length in minutes. */
export const TIMEFRAMES = [
  { id: 'day', label: 'Daily', min: 390 }, { id: '1h', label: '1h', min: 60, src: '30Min' }, { id: '15m', label: '15m', min: 15, src: '15Min' },
  { id: '5m', label: '5m', min: 5, src: '5Min' }, { id: '1m', label: '1m', min: 1, src: '1Min' }];
/** The timeframes turned on with the explorer's timeframe badges (their ids), saved as a comma-separated list. */
export const TF_KEY = 'alpaca-analyzer.bbtfs';
export const bbTfs = new Set((() => { try { const v = (localStorage.getItem(TF_KEY) ?? '15m').split(',').filter((x) => TIMEFRAMES.some((t) => t.id === x)); return v; } catch (_) { return ['15m']; } })());
/** Where the intraday bars come from: the full market feed (SIP, 15 minutes late without a subscription) with IEX's
 *  live bars for the last 15 minutes, the full feed alone, or IEX alone. */
export const FEED_KEY = 'alpaca-analyzer.feed';
export const FEEDS = ['mix', 'sip', 'iex'];
export const feed = { mode: (() => { try { const v = localStorage.getItem(FEED_KEY); return FEEDS.includes(v) ? v : 'mix'; } catch (_) { return 'mix'; } })() };
/** The 72-bar moving average and its Bollinger bands (2σ) from completed bars' closes `c` (oldest first), and where
 *  `price` (default: the last close) sits: {ma, sd, lo, hi, price, z (its distance from the MA in σ), width (the bands'
 *  width over the MA), pct (its rank among the last 250 bars' widths, 0-1; null with fewer than 20), trend ('up',
 *  'down' or null; null with fewer than 144 closes), strong, near ('ma', 'band' or null), wide, narrow, and the change over the last bar: dMa (the MA's
 *  slope, σ a bar), dz (the last close's move in σ against its MA), widening; then setup, dir (1 bullish, -1 bearish)
 *  and state ('confirmed', 'forming' or 'rejected')}. null with fewer than 73 closes.
 *  Trend, over the MA's own 72 bars: up or down when the MA moved at least 0.5σ over them (else none); strong when it
 *  moved at least 1σ and at least 58 of those 72 closes were on that side of their bar's MA. Near: within 0.5σ of the MA, or of a band (inside or outside it). Wide / narrow: the top /
 *  bottom 20% of the widths. Setups, in this order: a strong trend near the MA ('trend', with it); a weak trend near a
 *  band with wide bands ('revert', back to the MA); narrow bands near a band ('bounce', off the band until it breaks
 *  out). A setup is rejected when the MA has turned against the trade for a while: over the last REJECT_BARS bars it moved
 *  at least 0.5σ against it and at least REJECT_SIDE of their closes sat on the far side of their bar's MA (a tick
 *  against it is still flat). Confirmed when the last bar's close moved
 *  the trade's way (and, bouncing off a band, the bands aren't widening as the price pushes out: a breakout), else forming. */
const REJECT_BARS = 18, REJECT_SIDE = 12;   // a quarter of the MA's 72 bars, two thirds of them
export function bbCore(c, price = null) {
  const n = c.length, N = BB_N;
  if (n < N + 1) return null;
  const at = (end) => {
    let s = 0, ss = 0;
    for (let i = end - N; i < end; i++) { s += c[i]; ss += c[i] * c[i]; }
    const m = s / N;
    return { m, sd: Math.sqrt(Math.max(ss / N - m * m, 0)) };
  };
  const { m: ma, sd } = at(n), prev = at(n - 1);
  const p = price > 0 ? price : c[n - 1];
  const zOf = (x, a) => (a.sd > 0 ? (x - a.m) / a.sd : 0);
  const z = zOf(p, { m: ma, sd });
  const width = 2 * BB_K * sd / ma, wPrev = 2 * BB_K * prev.sd / prev.m;
  const past = [];
  for (let end = Math.max(N, n - BB_RANK); end < n; end++) { const a = at(end); past.push(2 * BB_K * a.sd / a.m); }
  const pct = past.length >= 20 ? past.filter((w) => w < width).length / past.length : null;
  let trend = null, strong = false;
  // the trend over the MA's own length (a shorter window reads a few bars' bounce after a long decline as an uptrend)
  if (n >= 2 * N) {
    const move = ma - at(n - N).m;
    trend = sd > 0 && Math.abs(move) >= 0.5 * sd ? (move > 0 ? 'up' : 'down') : null;
    let side = 0;
    for (let end = n - N + 1; end <= n; end++) { const m = at(end).m; if (trend === 'up' ? c[end - 1] > m : c[end - 1] < m) side++; }
    strong = trend !== null && Math.abs(move) >= sd && side >= 58;
  }
  const dMa = sd > 0 ? (ma - prev.m) / sd : 0;
  const dz = zOf(c[n - 1], { m: ma, sd }) - zOf(c[n - 2], prev);
  const widening = width > wPrev;
  const near = Math.abs(z) <= 0.5 ? 'ma' : Math.abs(Math.abs(z) - BB_K) <= 0.5 ? 'band' : null;
  const wide = pct !== null && pct >= 0.8, narrow = pct !== null && pct <= 0.2;
  let setup = null, dir = 0;
  if (strong && near === 'ma') { setup = 'trend'; dir = trend === 'up' ? 1 : -1; }
  else if (!strong && near === 'band' && wide) { setup = 'revert'; dir = z > 0 ? -1 : 1; }
  else if (near === 'band' && narrow) { setup = 'bounce'; dir = z > 0 ? -1 : 1; }
  let state = null, breakout = false;
  if (setup) {
    breakout = setup === 'bounce' && widening && Math.sign(dz) === Math.sign(z);
    let against = false;
    if (n >= N + REJECT_BARS) {
      let far = 0;
      for (let end = n - REJECT_BARS + 1; end <= n; end++) if ((c[end - 1] - at(end).m) * dir < 0) far++;
      against = (ma - at(n - REJECT_BARS).m) * dir <= -0.5 * sd && far >= REJECT_SIDE;
    }
    state = against ? 'rejected' : dz * dir > 0 && !breakout ? 'confirmed' : 'forming';
  }
  return { ma, sd, lo: ma - BB_K * sd, hi: ma + BB_K * sd, price: p, z, width, pct, trend, strong, near, wide, narrow, dMa, dz, widening, setup, dir, state, breakout };
}
/** bbCore on daily closes (`bars`: [{t, c}], any order), completed sessions only: today's bar is left out until
 *  4:00 PM New York. */
export function bollinger(bars, price = null, now = Date.now()) {
  const today = nyDay(now), done = nyMin(now) >= REGULAR_CLOSE;
  const c = [...new Map((bars || []).map((b) => [nyDay(Date.parse(b.t)), +b.c]).filter(([d, v]) => d && v > 0 && (d < today || (d === today && done)))).entries()]
    .sort((a, b) => (a[0] < b[0] ? -1 : 1)).map((x) => x[1]);
  return bbCore(c, price);
}
/** Intraday closes from raw bars ([{t, c}] of `src`'s length, any order) of the sessions `sess` ([{open, close}] in
 *  ms): regular hours only, a bar counted when it's complete by `end` (ms); the hour's bars start at each session's
 *  open, each the last close of its two 30-minute bars. Oldest first, [start, close]. */
export function sessionBars(bars, tf, sess, end) {
  const out = new Map();
  for (const b of bars || []) {
    const t = Date.parse(b.t), v = +b.c;
    if (!Number.isFinite(t) || !(v > 0)) continue;
    const s = sess.find((x) => t >= x.open && t < x.close);
    if (!s) continue;
    const start = s.open + Math.floor((t - s.open) / (tf.min * 6e4)) * tf.min * 6e4;
    if (Math.min(start + tf.min * 6e4, s.close) > end) continue;
    const o = out.get(start);
    if (!o || t >= o[0]) out.set(start, [t, v]);
  }
  return [...out.entries()].sort((a, b) => a[0] - b[0]).map(([start, [, v]]) => [start, v]);
}
/** A setup's name, with its direction. */
export function setupName(b) {
  if (!b?.setup) return 'No setup';
  if (b.setup === 'trend') return b.dir > 0 ? 'With the uptrend, near the MA' : 'With the downtrend, near the MA';
  if (b.setup === 'revert') return b.dir < 0 ? 'Back to the MA from the upper band' : 'Back to the MA from the lower band';
  return b.dir < 0 ? 'Bouncing off the upper band' : 'Bouncing off the lower band';
}
/** A setup's state in words: confirmed (the last bar moved the trade's way), forming, or rejected (the MA's slope
 *  points against it); a possible breakout when the bands widen as the price pushes out. */
export function setupState(b) {
  if (!b?.setup) return '';
  if (b.state === 'rejected') return `rejected: the MA turned against it (0.5σ over the last ${REJECT_BARS} bars, ${REJECT_SIDE} of their closes on the far side)`;
  if (b.breakout) return 'forming, possible breakout: the bands are widening as the price pushes out';
  return b.state === 'confirmed' ? 'confirmed: the last bar moved its way' : 'forming';
}
/** What a setup suggests trading. */
export function setupIdea(b) {
  if (!b?.setup) return 'Price is not near the 72-bar MA or a band in a way the setups use';
  const bull = b.dir > 0;
  if (b.setup === 'trend') return bull ? 'Strong uptrend back at its 72-bar MA: trade with the trend, e.g. a bull put spread with the short strike below the MA, or a bull call spread toward the upper band'
    : 'Strong downtrend back at its 72-bar MA: trade with the trend, e.g. a bear call spread with the short strike above the MA, or a bear put spread toward the lower band';
  if (b.setup === 'revert') return bull ? 'Weak trend at its lower band, bands wide: trade a return to the 72-bar MA, e.g. a bull call spread toward the MA, or a bull put spread with the short strike below the band'
    : 'Weak trend at its upper band, bands wide: trade a return to the 72-bar MA, e.g. a bear put spread toward the MA, or a bear call spread with the short strike above the band';
  return bull ? 'Narrow bands, price at the lower band: it tends to bounce off the band until it breaks out, e.g. a bull put spread with the short strike below the band (breakout risk)'
    : 'Narrow bands, price at the upper band: it tends to bounce off the band until it breaks out, e.g. a bear call spread with the short strike above the band (breakout risk)';
}
const BB_CHANGES = true;
const sgn = (v, d) => `${v >= 0 ? '+' : '−'}${Math.abs(v).toFixed(d)}`;
/** One timeframe's numbers in words; `ctx`: the higher timeframes' results by label, whose trends are said to agree
 *  or disagree with the setup. */
export function bandsTxt(b, label = 'Daily', ctx = {}) {
  if (!b) return '';
  const pos = Math.abs(b.z) < 0.05 ? 'at the MA' : `${Math.abs(b.z).toFixed(1)}σ ${b.z > 0 ? 'above' : 'below'} the MA`;
  const tr = b.trend ? `${b.strong ? 'strong' : 'weak'} ${b.trend}trend` : 'no trend';
  const w = b.pct === null ? '' : ` · bands ${b.wide ? 'wide' : b.narrow ? 'narrow' : 'normal width'} (wider than ${Math.round(100 * b.pct)}% of the last ${BB_RANK} bars)`;
  let set = '';
  if (b.setup) {
    const agree = Object.entries(ctx).filter(([, x]) => x?.trend).map(([l, x]) => `${l} trend ${(x.trend === 'up' ? 1 : -1) === b.dir ? 'agrees' : 'disagrees'}`);
    set = ` · setup: ${setupName(b).replace(/^./, (x) => x.toLowerCase())}, ${setupState(b)}${agree.length ? ` · ${agree.join(', ')}` : ''}`;
  }
  // the last bar's changes (the MA's slope, the bands' width, the close's move in σ): set BB_CHANGES false to leave them out
  const ch = (t) => (BB_CHANGES ? t : '');
  return `${label} · MA ${usd(b.ma)}${ch(` (${sgn(b.dMa, 2)}σ/bar)`)} · bands ${usd(b.lo)}–${usd(b.hi)}${ch(`, ${b.widening ? 'widening' : 'narrowing'}`)} · ${pos}${ch(` (last bar ${sgn(b.dz, 1)}σ)`)} · ${tr}${w}${set}`;
}
// expClose: an expiration date's close, 16:00 New York (hours.js)
/** Model value of every contract of one expiration (`quotes` gains model, miv, msrc): Black-Scholes at the
 *  stock price `spot` now, with the volatility its last trade implies when that trade was in the latest
 *  session `mb.session` (solved at the stock's price in that trade's minute, from `mb.bars`, [time, close]
 *  in order, or at `spot` for a trade nearer now than the last bar). A contract that didn't trade then takes the
 *  volatility fitted through up to 3 traded strikes either side of it (fitIv); with no traded strike in the
 *  expiration it has no model value. */
export function modelExp(chain, quotes, spot, mb, now = Date.now()) {
  const lastBar = mb?.bars?.length ? mb.bars[mb.bars.length - 1][0] : null;
  const ks = [...new Set([...chain.C.keys(), ...chain.P.keys()])].sort((a, b) => a - b);
  const exp = (() => { for (const t of ['C', 'P']) for (const sym of chain[t].values()) { const m = OCC.exec(sym); if (m) return `20${m[2].slice(0, 2)}-${m[2].slice(2, 4)}-${m[2].slice(4, 6)}`; } return null; })();
  if (!exp) return;
  const stockAt = (t) => {
    const b = mb?.bars || [];
    let lo = 0, hi = b.length - 1, best = null;
    while (lo <= hi) { const m = (lo + hi) >> 1; if (b[m][0] <= t) { best = b[m][1]; lo = m + 1; } else hi = m - 1; }
    return best;
  };
  const tiv = (t, k) => {
    const x = quotes[chain[t].get(k)];
    if (!x) return null;
    x.tiv = null;
    const tt = Date.parse(x.last?.t || '');
    if (!(x.last?.p > 0) || !Number.isFinite(tt) || !mb?.session || nyDay(tt) !== mb.session) return null;
    // a trade after the last bar (SIP bars end 16 minutes ago on free plans): the latest price when it's nearer in time
    const s0 = lastBar !== null && tt > lastBar + 6e4 && now - tt < tt - lastBar ? spot : stockAt(tt);
    if (!s0) return null;
    x.s0t = s0;     // for the Kalman filters (kfExp)
    x.tiv = impliedVol(x.last.p, s0, k, yearsTo(exp, tt), t);
    return x.tiv;
  };
  const sm = smile(ks.map((k) => [k, chain.C.has(k) ? tiv('C', k) : null, chain.P.has(k) ? tiv('P', k) : null]), spot);
  const T = yearsTo(exp, now);
  // the IVs shown: Alpaca's, else the one the last trade implies; a contract with neither gets an estimate
  // from its neighbors (fitIv), in eiv (eivLo, eivHi: the strikes used)
  const q = (t, k) => quotes[chain[t].get(k)];
  const shown = smile(ks.map((k) => [k, q('C', k)?.iv || q('C', k)?.tiv || null, q('P', k)?.iv || q('P', k)?.tiv || null]), spot);
  for (const t of ['C', 'P']) for (const [k, sym] of chain[t]) {
    const x = quotes[sym];
    if (!x) continue;
    // the stock's price when the quote was made, for the Kalman filters (kfExp): as for a trade
    const qt = Date.parse(x.t || '');
    x.s0q = !Number.isFinite(qt) ? null : lastBar !== null && qt > lastBar + 6e4 && now - qt < qt - lastBar ? spot : stockAt(qt);
    const f = x.tiv ? null : fitIv(sm, spot, k);
    x.miv = x.tiv || f?.iv || null;
    x.msrc = x.tiv ? 'trade' : x.miv ? 'neighbors' : null;
    x.model = x.miv ? bs(spot, k, T, x.miv, t) : null;
    const e = x.iv || x.tiv ? null : fitIv(shown, spot, k);
    x.eiv = e?.iv || null; x.eivLo = e?.lo ?? null; x.eivHi = e?.hi ?? null;
  }
}
/** The header's Pricing setting: what a strategy not traded yet is priced at, for every figure computed from
 *  that price. 'auto': the model value while the market is closed, the mid while it's open; 'mid'; 'model'. */
export const PRICING_KEY = 'alpaca-analyzer.pricing';
export const PRICINGS = ['auto', 'mid', 'model'];
export const pricing = { mode: (() => { try { const v = localStorage.getItem(PRICING_KEY); return PRICINGS.includes(v) ? v : 'auto'; } catch (_) { return 'auto'; } })() };
/** Whether to price at the model value, given whether the market is closed. */
export const useModel = (closed) => pricing.mode === 'model' || (pricing.mode === 'auto' && !!closed);
/** The header's Model setting: what the model value is built from. 'trade': each contract's last trade in the
 *  latest session (modelExp); 'kalman': Kalman filters that follow each contract's volatility through its quotes
 *  and trades and smooth it across strikes (the engine's kalman module, kfExp). */
export const MODEL_KEY = 'alpaca-analyzer.model';
export const MODELS = ['trade', 'kalman', 'ff3', 'ff5'];
export const model = { mode: (() => { try { const v = localStorage.getItem(MODEL_KEY); return MODELS.includes(v) ? v : 'trade'; } catch (_) { return 'trade'; } })() };
/** Whether the Model uses the Kalman filters: at Kalman filter, and at 3-factor and 5-factor, which price options
 *  the same way and take the stock's pace from its factors (the engine's factors module). */
export const kalmanish = () => model.mode !== 'trade';
/** The number of factors at the 3-factor and 5-factor Models, else 0. */
export const factorK = () => ({ ff3: 3, ff5: 5 })[model.mode] || 0;
/** The ETFs the factors' intraday returns are built from (the engine's factors::ETFS). */
export const FACTOR_ETFS = ['SPY', 'IWM', 'IWD', 'IWF', 'QUAL', 'USMV'];
/** What the factor models read besides the stock's own bars: the published daily factors (factors.json, saved with
 *  each deployment), and the factor ETFs' 5-minute bars over two weeks and daily bars over 500 days, downloaded again
 *  after an hour. `get(api)`: {ff3, ff5, asof, etf, etf_daily, v (counts the downloads)}, or null without
 *  factors.json. */
export const factorData = (() => {
  let cur = null, at = 0, v = 0;
  return {
    get(api) {
      if (cur && Date.now() - at < 3600e3) return cur;
      at = Date.now();
      cur = (async () => {
        const [ff, etf, etfDaily] = await Promise.all([
          fetch('factors.json', { cache: 'no-cache' }).then((r) => (r.ok ? r.json() : null)).catch(() => null),
          api.intradayBars(FACTOR_ETFS),
          api.dailyBars(FACTOR_ETFS, new Date(Date.now() - 500 * 864e5).toISOString()).catch(() => ({})),
        ]);
        if (!ff?.ff3 || !ff?.ff5) { at = 0; return null; }
        return { ff3: ff.ff3, ff5: ff.ff5, asof: ff.date, etf, etf_daily: etfDaily, v: ++v };
      })();
      cur.catch(() => { at = 0; });
      return cur;
    },
  };
})();
/** The Kalman filters' state ({contract: [iv, var, t, tq, tt]}), shared by the engine runs and the explorer and
 *  kept between page loads in an IndexedDB database of its own (not the app's, whose layout stays as it is). The
 *  filters run whichever Model is chosen, so switching to Kalman finds them warmed up. */
export const kf = (() => {
  const DB = 'alpaca-analyzer-kalman', STORE = 'kf', KEY = 'state';
  const open = () => new Promise((resolve, reject) => {
    const r = indexedDB.open(DB, 1);
    r.onupgradeneeded = () => r.result.createObjectStore(STORE);
    r.onsuccess = () => resolve(r.result);
    r.onerror = () => reject(r.error);
  });
  // pace: underlying -> the engine's answer about the stock's pace ({vol, volatile, moves: {expiration: quantiles}});
  // bars: underlying -> its 5-minute bars, sent with its next request; pull, rv: underlying -> its pull toward its fair
  // value ({gap: log gap from the price, rate: how fast it closes, per year}) and realized volatility, from the engine
  const o = { state: {}, ready: null, timer: null, mod: null, inst: null, sent: false, pace: {}, bars: {}, daily: {}, pull: {}, rv: {} };
  o.ready = (async () => {
    try {
      const db = await open();
      const v = await new Promise((resolve, reject) => { const q = db.transaction(STORE).objectStore(STORE).get(KEY); q.onsuccess = () => resolve(q.result); q.onerror = () => reject(q.error); });
      if (v && typeof v === 'object') o.merge(v, false);
    } catch (_) { /* storage unavailable: the filters start over on each load */ }
  })();
  /** Takes in filters (the engine's or the explorer's answer): each contract's newer one is kept; saved soon. */
  o.merge = (v, save = true) => {
    if (!v || typeof v !== 'object') return;
    for (const [k, e] of Object.entries(v)) if (Array.isArray(e) && !(o.state[k] && o.state[k][2] > e[2])) o.state[k] = e;
    // the engine's answer is already pruned: contracts it dropped (expired) go here too
    const now = Date.now();
    for (const k of Object.keys(o.state)) { const m = /(\d{6})[CP]\d{8}$/.exec(k); if (m && Date.parse(`20${m[1].slice(0, 2)}-${m[1].slice(2, 4)}-${m[1].slice(4, 6)}T23:59:59Z`) < now) delete o.state[k]; }
    if (save && !o.timer) o.timer = setTimeout(o.save, 15e3);
  };
  o.save = async () => {
    o.timer = null;
    try {
      const db = await open();
      db.transaction(STORE, 'readwrite').objectStore(STORE).put(o.state, KEY);
    } catch (_) { /* storage unavailable */ }
  };
  o.instance = async (mod) => {
    if (!o.inst || o.mod !== mod) { o.inst = (await WebAssembly.instantiate(mod, {})).exports; o.mod = mod; o.sent = false; o.fsent = 0; }
  };
  /** The factor data for a request to the explorer's engine instance: what's downloaded (factorData), sent once per
   *  download; undefined when the instance has it already or there's none. */
  o.factorsFor = async (api) => {
    const f = api ? await factorData.get(api).catch(() => null) : null;
    if (!f || f.v === o.fsent) return undefined;
    o.fsent = f.v;
    return f;
  };
  /** The "Breaking from their group" readings (the engine's factors::request) from the explorer's engine instance. */
  o.factors = async (mod, req) => {
    await o.instance(mod);
    const x = o.inst;
    const b = new TextEncoder().encode(JSON.stringify(req));
    const p = x.aa_alloc(b.length);
    new Uint8Array(x.memory.buffer, p, b.length).set(b);
    try { x.aa_factors(p, b.length); } catch (e) { o.inst = null; throw e; } finally { if (o.inst) x.aa_free(p, b.length); }
    const out = JSON.parse(new TextDecoder().decode(new Uint8Array(x.memory.buffer, x.aa_out_ptr(), x.aa_out_len())));
    if (out.error) throw new Error(out.error);
    return out;
  };
  /** The page's own engine instance for the explorer's filters (`mod`: the compiled engine). */
  o.call = async (mod, req) => {
    await o.instance(mod);
    const x = o.inst;
    if (!o.sent) { await o.ready; req.kf = o.state; o.sent = true; }
    const b = new TextEncoder().encode(JSON.stringify(req));
    const p = x.aa_alloc(b.length);
    new Uint8Array(x.memory.buffer, p, b.length).set(b);
    try { x.aa_kf(p, b.length); } catch (e) { o.inst = null; throw e; } finally { if (o.inst) x.aa_free(p, b.length); }
    const out = JSON.parse(new TextDecoder().decode(new Uint8Array(x.memory.buffer, x.aa_out_ptr(), x.aa_out_len())));
    if (out.error) throw new Error(out.error);
    o.merge(out.kf);
    // the stock's pull toward its fair value and its realized volatility, at either Model
    if (req.und) { o.pull[req.und] = out.gap != null ? { gap: out.gap, rate: out.pull_rate } : o.pull[req.und] ?? null; o.rv[req.und] = out.rv ?? o.rv[req.und] ?? null; }
    if (req.und && out.pace) { o.pace[req.und] = { ...out.pace, moves: { ...o.pace[req.und]?.moves, ...out.pace.moves } }; o.onPace?.(req.und); }
    return out.est || {};
  };
  return o;
})();
/** The Kalman filters for one expiration's contracts (after modelExp, which notes the stock's price at each quote
 *  and trade): every new quote and trade goes into its contract's filter, and each contract gets its filtered
 *  volatility (kiv) and its standard error (ksd), read off the expiration's smoothed smile. At Model: Kalman
 *  filter, the model value (and miv, msrc) come from them, with an error band (band: vega times ksd). */
export async function kfExp(mod, chain, quotes, spot, und, now = Date.now(), api = null) {
  if (!mod || !chain || !(spot > 0)) return;
  const syms = [...chain.C.values(), ...chain.P.values()].filter((sym) => quotes[sym]);
  if (!syms.length) return;
  const quotesIn = [], trades = [];
  for (const sym of syms) {
    const x = quotes[sym];
    if (x.bid > 0 && x.ask >= x.bid && x.t && x.s0q > 0) quotesIn.push([sym, x.bid, x.ask, x.t, x.s0q]);
    if (x.last?.p > 0 && x.last.t && x.s0t > 0 && x.tiv) trades.push([sym, x.last.p, x.last.t, x.s0t]);
  }
  // the stock's pace too: its regime, and its fat-tailed moves to this expiration and to the next open (its bars
  // once, when loaded)
  const m0 = OCC.exec(syms[0]), exp = `20${m0[2].slice(0, 2)}-${m0[2].slice(2, 4)}-${m0[2].slice(4, 6)}`;
  const req = { now, spots: { [und]: spot }, quotes: quotesIn, trades, want: syms, und, until: { [exp]: expClose(exp), open: nextRegularOpen(now) } };
  if (kf.bars[und]) { req.bars = kf.bars[und]; delete kf.bars[und]; }
  if (kf.daily[und]) { req.daily = kf.daily[und]; delete kf.daily[und]; }   // its pull toward its fair value (see loadPaceBars)
  // at 3-factor and 5-factor: the Model, and the factor data when the engine instance doesn't have it yet
  if (factorK()) { req.model = model.mode; const f = await kf.factorsFor(api); if (f) req.factors = f; }
  let est;
  try { est = await kf.call(mod, req); } catch (e) { console.warn('Kalman filters failed:', e); return; }
  const kalman = kalmanish();
  for (const sym of syms) {
    const x = quotes[sym], e = est[sym];
    x.kiv = e ? e[0] : null; x.ksd = e ? e[1] : null;
    if (!kalman || !e) { x.band = null; continue; }
    const m = OCC.exec(sym);
    const t = m[3], k = +m[4] / 1000;
    const T = yearsTo(`20${m[2].slice(0, 2)}-${m[2].slice(2, 4)}-${m[2].slice(4, 6)}`, now);
    x.miv = e[0];
    x.msrc = 'kalman';
    x.model = bs(spot, k, T, e[0], t);
    x.band = Math.abs(vega(spot, k, T, e[0])) * e[1];
  }
}
/** One contract's model price (`q`: model): its model value; null without one. */
export function modelPx(q) {
  if (!q || !(q.model > 0)) return null;
  return q.model;
}
/** One contract's entry price: its model price when pricing at the model and it has one, else the mid; null
 *  without a bid and ask. */
export function entryPx(q, closed) {
  if (!q || q.bid == null || q.ask == null) return null;
  return (useModel(closed) && modelPx(q)) || (q.bid + q.ask) / 2;
}
/** Several contracts' net prices together (`legs`: [r, q], r the signed ratio, debit positive): the model price
 *  (`model`: the legs' model values added up) and the entry price (`entry`: each leg at its model value when pricing
 *  at the model and it has one, else its mid), each null when a leg lacks its price. */
export function netPx(legs, closed) {
  let model = 0, entry = 0;
  for (const [r, q] of legs) {
    const m = q && q.model > 0 ? q.model : null;
    model = model === null || m === null ? null : model + r * m;
    if (!q || q.bid == null || q.ask == null) { entry = null; continue; }
    if (entry !== null) entry += r * (useModel(closed) && m !== null ? m : (q.bid + q.ask) / 2);
  }
  return { model, entry };
}
const intrinsic = (t, k, x) => (t === 'C' ? Math.max(x - k, 0) : Math.max(k - x, 0));
const gcd = (a, b) => (b ? gcd(b, a % b) : Math.abs(a));

/** P/L at expiration (dollars) of `legs` ({t, q, strike, cost}: q signed contracts or 100-share lots, cost
 *  per share paid) at underlying price x, plus a constant `c`. */
export function pnlAt(legs, x, c = 0) {
  let v = c;
  for (const l of legs) v += l.q * 100 * ((l.t === 'S' ? x : intrinsic(l.t, l.strike, x)) - l.cost);
  return v;
}

/** Max profit / loss (null = unlimited) and breakevens at expiration of `legs` plus a constant `c`. The payoff
 *  is piecewise linear between strikes, so its extremes and zero crossings sit on the knots. */
export function analyze(legs, c = 0) {
  const ks = [...new Set(legs.filter((l) => l.t !== 'S').map((l) => l.strike))].sort((a, b) => a - b);
  const ref = ks.length ? ks[ks.length - 1] : (legs.find((l) => l.t === 'S')?.cost || 100);
  const top = ref * 2 + 1;
  const knots = [0, ...ks.filter((k) => k > 0), top];
  const vals = knots.map((x) => pnlAt(legs, x, c));
  const slopeHi = pnlAt(legs, top + 1, c) - vals[vals.length - 1];
  const eps = 1e-6;
  let maxP = Math.max(...vals), maxL = Math.min(...vals);
  if (slopeHi > eps) maxP = null;
  if (slopeHi < -eps) maxL = null;
  const be = [];
  for (let i = 0; i + 1 < knots.length; i++) {
    const [a, b, va, vb] = [knots[i], knots[i + 1], vals[i], vals[i + 1]];
    if (Math.abs(va) < eps && i > 0) { if (Math.sign(vals[i - 1]) !== Math.sign(vb) && !be.includes(a)) be.push(a); continue; }
    if ((va < -eps && vb > eps) || (va > eps && vb < -eps)) be.push(a + (b - a) * (-va) / (vb - va));
  }
  const last = vals[vals.length - 1];
  if (Math.abs(slopeHi) > eps && Math.abs(last) > eps && Math.sign(last) !== Math.sign(slopeHi)) be.push(top - last / slopeHi);
  return { maxP, maxL, be: be.sort((a, b) => a - b), ks };
}

// ----------------------------------------------------------------------------------- UI
const $ = (id) => document.getElementById(id);
const usd = (v, d = 2) => (v < 0 ? '−$' : '$') + Math.abs(v).toLocaleString('en-US', { minimumFractionDigits: d, maximumFractionDigits: d });
const px = (v) => (v == null ? '–' : v.toFixed(2));
const dcTxt = (v) => (v == null ? '–' : `${usd(Math.abs(v))} ${v > 0.0049 ? 'debit' : v < -0.0049 ? 'credit' : 'even'}`);
const store = { get(k) { try { return localStorage.getItem(k); } catch (_) { return null; } },
  set(k, v) { try { localStorage.setItem(k, v); } catch (_) { /* storage unavailable */ } } };
const todayISO = () => new Date().toISOString().slice(0, 10);
const addDays = (iso, n) => { const d = new Date(iso + 'T00:00:00Z'); d.setUTCDate(d.getUTCDate() + n); return d.toISOString().slice(0, 10); };
const dteOf = (exp) => Math.max(0, Math.round((expClose(exp) - Date.now()) / 864e5));
const expLabel = (exp) => {
  const d = new Date(exp + 'T12:00:00Z');
  return d.toLocaleDateString('en-US', { weekday: 'short', month: 'short', day: 'numeric', year: d.getUTCFullYear() !== new Date().getUTCFullYear() ? 'numeric' : undefined, timeZone: 'UTC' }) + ` (${sessionsTo(exp) ?? dteOf(exp)} d)`;
};
const el = (tag, attrs = {}, ...kids) => {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) { if (k === 'class') e.className = v; else if (k === 'text') e.textContent = v; else e.setAttribute(k, v); }
  e.append(...kids);
  return e;
};

// DTE in trading sessions, from the report's today (#exp-days) and the NYSE calendar (hours.js): 0 on expiration day,
// 1 when it expires at the next session's close (weekends and NYSE holidays skipped). null before a report.
export function expDays() {
  try { return JSON.parse(document.getElementById('exp-days')?.textContent || 'null'); } catch (_) { return null; }
}
export function sessionsTo(exp) {
  const d = expDays();
  if (!d || !exp) return null;
  return tradingDaysBetween(d.today, exp);
}
// the DTE<n> badge of an open option position or order (red at 0, brown at 1), as the report shows it
export function dteBadge(exp) {
  const n = sessionsTo(exp);
  if (n === null) return null;
  const when = n === 0 ? "expires at today's close" : n === 1 ? "expires at the next trading session's close" : `${n} trading sessions to expiration`;
  return el('span', { class: `xbadge ${n === 0 ? 'd0' : n === 1 ? 'd1' : 'dn'}`, title: `${when} (${exp})`, text: `DTE${n}` });
}
const soonest = (exps) => exps.filter(Boolean).sort()[0] || null;

/**
 * acct: { api() -> Alpaca | null, data: market-data base URL, positions() -> Alpaca positions,
 *         place(order, ref) -> opens the order popup for a new opening order }
 */
export function initStrategies(loadScript, acct) {
  // the compiled engine, for the Kalman filters (kfExp); null when it can't be loaded
  const engineMod = async () => { try { return await acct.engine(); } catch (_) { return null; } };
  const box = $('strat');
  // where the explorer's scrolling boxes (the scanner's table) are scrolled to: a report redraw moves the
  // explorer into the new report, which resets them, so they're put back (once the tab is visible)
  const scrollMem = new Map();
  box.addEventListener('scroll', (e) => { if (e.target !== box && e.target.nodeType === 1) scrollMem.set(e.target, [e.target.scrollTop, e.target.scrollLeft]); }, { capture: true, passive: true });
  function restoreScroll() {
    for (const [n, [t, l]] of scrollMem) {
      if (!box.contains(n)) { scrollMem.delete(n); continue; }
      if (n.offsetParent !== null && (n.scrollTop !== t || n.scrollLeft !== l)) { n.scrollTop = t; n.scrollLeft = l; }
    }
  }
  if (!box) return { mount() {}, shown() {}, repriced() {} };
  // the handle between the builder's table and its chart: drag it to move the split (kept in this browser),
  // double-click it to go back to the usual one
  (() => {
    const SPLIT_KEY = 'alpaca-analyzer.explorer-split';
    const body = box.querySelector('.sbody'), side = body?.querySelector('.sside');
    if (!side) return;
    const h = document.createElement('div');
    h.className = 'ssplit';
    h.title = 'Drag to move the split between the table and the chart; double-click to reset it';
    body.append(h);
    const place = () => { h.style.left = `${side.offsetWidth + 12}px`; };
    // the table's column can still shrink on a narrower window
    const set = (w) => { body.style.gridTemplateColumns = w ? `minmax(300px, ${w}px) minmax(0, 1fr)` : ''; place(); };
    const saved = (() => { try { return +localStorage.getItem(SPLIT_KEY) || 0; } catch (_) { return 0; } })();
    if (saved) set(saved);
    new ResizeObserver(place).observe(side);
    const done = () => { h.classList.remove('dragging'); dispatchEvent(new Event('resize')); };   // the charts fit their new width
    h.addEventListener('pointerdown', (e) => {
      e.preventDefault();
      h.setPointerCapture(e.pointerId);
      h.classList.add('dragging');
      const x0 = e.clientX, w0 = side.offsetWidth;
      const move = (ev) => set(Math.round(Math.min(Math.max(w0 + ev.clientX - x0, 300), body.clientWidth - 24 - 320)));
      h.addEventListener('pointermove', move);
      h.addEventListener('pointerup', () => {
        h.removeEventListener('pointermove', move);
        try { localStorage.setItem(SPLIT_KEY, String(side.offsetWidth)); } catch (_) { /* storage unavailable */ }
        done();
      }, { once: true });
    });
    h.addEventListener('dblclick', () => {
      set(0);
      try { localStorage.removeItem(SPLIT_KEY); } catch (_) { /* storage unavailable */ }
      done();
    });
  })();
  const st = {
    pick: OFFERED.find((s) => s.id === store.get(PICK_KEY)) || STRATEGIES.find((s) => s.id === 'iron-condor'),
    side: null, und: null, spot: null, chain: null, exp: null, quotes: {}, legs: [], qty: 1, showPos: false, loading: 0, view: null,
    limit: null,      // your limit, per unit (debit positive); null = follow the entry price (entryPx)
    closed: false,    // the market is closed (for the header's Pricing at Auto)
    sig: '', hist: [], feed: undefined,   // live price samples of the current legs
  };
  st.side = st.pick.side;
  let plotly = null, drawn = false;

  // ------------------------------------------------------------------ Alpaca data
  async function getAll(url, params, key) {
    const api = acct.api();
    if (!api) throw new Error('no account keys in this tab: refresh the report first');
    const out = [];
    let token = null;
    for (let i = 0; i < 20; i++) {
      const r = await api.get(url, { ...params, page_token: token || undefined });
      const items = r?.[key];
      if (Array.isArray(items)) out.push(...items); else if (items && typeof items === 'object') out.push(...Object.entries(items));
      token = r?.next_page_token;
      if (!token) break;
    }
    return out;
  }
  // every listed, tradable standard contract (100 shares) for the underlying, by expiration
  const contractsByUnd = new Map();     // und -> { day, byExp }: the listed contracts, kept for the day
  const contractsWait = new Map();      // und -> the download under way
  async function loadContracts(und) {
    const kept = contractsByUnd.get(und);
    if (kept?.day === todayISO()) return kept.byExp;
    // a download already under way (another screener list asking for the same symbol) is shared, not repeated
    let p = contractsWait.get(und);
    if (!p) { p = savedContracts(und); contractsWait.set(und, p); p.finally(() => contractsWait.delete(und)).catch(() => {}); }
    const byExp = await p;
    contractsByUnd.set(und, { day: todayISO(), byExp });
    // the roots its chain is downloaded by (VIX's weeklies are VIXW contracts)
    const roots = new Set();
    for (const e of Object.values(byExp)) for (const m of [e.C, e.P]) for (const sym of m.values()) roots.add(OCC.exec(sym)[1]);
    for (const r of roots) if (r !== und) ROOT_UND.set(r, und);
    acct.api()?.setOptionRoots(und, roots);
    return byExp;
  }
  // the day's list saved on the device (a reload or a new page reads it instead of downloading it again)
  async function savedContracts(und) {
    const api = acct.api(), day = todayISO();
    const kept = api && await savedGet(api, `contracts|${und}`);
    if (kept?.day === day && Array.isArray(kept.list)) {
      const byExp = {};
      for (const [exp, t, k, sym] of kept.list) (byExp[exp] ||= { C: new Map(), P: new Map() })[t].set(k, sym);
      return byExp;
    }
    const byExp = await fetchContracts(und);
    const list = [];
    for (const [exp, e] of Object.entries(byExp)) for (const t of ['C', 'P']) for (const [k, sym] of e[t]) list.push([exp, t, k, sym]);
    if (api) savedPut(api, `contracts|${und}`, { day, list });
    return byExp;
  }
  async function fetchContracts(und) {
    const api = acct.api();
    if (!api) throw new Error('no account keys in this tab: refresh the report first');
    const rows = await getAll(`${api.base}/v2/options/contracts`, { underlying_symbols: und, status: 'active',
      expiration_date_gte: todayISO(), expiration_date_lte: addDays(todayISO(), 760), limit: 10000 }, 'option_contracts');
    const byExp = {};
    for (const c of rows) {
      if (!c || c.tradable === false || String(c.size) !== '100' || Number(c.multiplier) !== 100 || !OCC.test(c.symbol || '')) continue;
      if (c.underlying_symbol !== und) continue;
      const t = c.type === 'put' ? 'P' : 'C';
      const k = Number(c.strike_price);
      if (!(k > 0)) continue;
      const e = (byExp[c.expiration_date] ||= { C: new Map(), P: new Map() });
      e[t].set(k, c.symbol);
    }
    return byExp;
  }
  // Option quotes don't change while the options market is closed. Quotes downloaded after the close are kept
  // until the next open (closedUntil), and asked for again only once the market has opened. With `und`, by its own
  // options sessions too (hours.js): never while they trade, and kept only until the next one opens (7:30, before
  // the market's open, for the underlyings with extended options sessions).
  let clockAt = 0, clockUntil = null;
  async function closedUntil(und = null) {
    const now = Date.now();
    // while closed, the next open is already known: the clock is asked again only once it has passed
    if (clockUntil ? now >= Date.parse(clockUntil) : now - clockAt >= 60e3) {
      try {
        const c = await acct.api()?.clock();
        clockUntil = c && !c.is_open && c.next_open ? c.next_open : null;
        clockAt = now;
      } catch (_) { clockUntil = null; }
    }
    if (!clockUntil || now >= Date.parse(clockUntil)) return null;
    // the 15 minutes after a close (regular or early) still move: the indicative feed runs 15 minutes late
    if (justClosed(now)) return null;
    if (!und) return clockUntil;
    if (optionsOpen(now, und) || justClosed(now, undefined, und)) return null;
    const next = nextOptionsOpen(now, und);
    return next < Date.parse(clockUntil) ? new Date(next).toISOString() : clockUntil;
  }
  const closedChains = new Map();    // 'und exp' -> { until, feed, q } downloaded after the close
  const closedQuotes = new Map();    // contract -> { until, bid, ask, t } downloaded after the close
  const copyQuotes = (q) => Object.fromEntries(Object.entries(q).map(([k, v]) => [k, { ...v }]));
  // live quotes for one expiration (OPRA when the account has it, else the indicative feed)
  // (`pre`: the expiration's chain when it's already downloaded, as the scan downloads all of its expirations at once)
  async function loadQuotes(und, exp, pre = null) {
    const until = await closedUntil(und);
    const kept = closedChains.get(`${und} ${exp}`);
    if (until && kept?.until === until) { st.feed = kept.feed; return copyQuotes(kept.q); }
    const api = acct.api();
    if (!api) throw new Error('no account keys in this tab: refresh the report first');
    const chain = pre || await api.optionChain(und, exp);     // the shared cache (data.js): the report's own download when it has one
    st.feed = chain.feed;
    const rows = Object.entries(chain.rows);
    const q = {};
    for (const [sym, s] of rows) {
      const bid = +s?.latestQuote?.bp, ask = +s?.latestQuote?.ap;
      q[sym] = { bid: bid > 0 ? bid : null, ask: ask > 0 ? ask : null, iv: +s?.impliedVolatility > 0 ? +s.impliedVolatility : null,
        t: s?.latestQuote?.t || null, last: s?.latestTrade?.p > 0 ? { p: +s.latestTrade.p, t: s.latestTrade.t } : null };
    }
    if (until) {
      closedChains.set(`${und} ${exp}`, { until, feed: st.feed, q: copyQuotes(q) });
      for (const [sym, x] of Object.entries(q)) closedQuotes.set(sym, { until, bid: x.bid, ask: x.ask, t: x.t });
    }
    return q;
  }
  // Alpaca's indicative feed (an account without OPRA): its bid and ask are Alpaca's estimate, so a mid or natural
  // price built from them is marked "(ind)"
  const indicative = () => st.feed === 'indicative';
  const IND_TIP = "(ind): from Alpaca's indicative feed, an estimate of the bid and ask that runs 15 minutes late, not the exchanges' real quotes. It can cross your limit without your order filling.";
  const indName = (name) => (indicative() && (name === 'mid' || name === 'natural') ? `${name} (ind)` : name);
  // latest quotes for the given contracts, merged into st.quotes (same feed as the chain)
  async function loadLatest(syms) {
    const api = acct.api();
    if (!api || !syms.length) return;
    const until = await closedUntil(st.und);
    const put = (sym, bid, ask, t) => {
      const old = st.quotes[sym] || {};
      st.quotes[sym] = { ...old, bid, ask, t: t || old.t || null };
    };
    const need = [];
    for (const sym of syms) {
      const k = until && closedQuotes.get(sym);
      if (k && k.until === until) put(sym, k.bid, k.ask, k.t); else need.push(sym);
    }
    if (!need.length) return;
    // through the shared option snapshots (data.js), which the report's live updates and the streams keep current
    const r = await api.optionSnapshots(need);
    for (const [sym, q] of Object.entries(r).map(([k, v]) => [k, v?.latestQuote])) {
      const bid = +q?.bp > 0 ? +q.bp : null, ask = +q?.ap > 0 ? +q.ap : null;
      put(sym, bid, ask, q?.t);
      if (until) closedQuotes.set(sym, { until, bid, ask, t: q?.t || null });
    }
  }
  // An index (VIX, SPX) has no stock price at Alpaca: its price is implied by each expiration's own quotes, by
  // put-call parity (call less put, plus the strike discounted at the engine's rate) at the strikes where the
  // call and put mids are closest, which for VIX is the future that expiration settles against. Null without a
  // strike quoted on both sides.
  function impliedSpot(e, q, exp) {
    const T = yearsTo(exp);
    if (!e || !(T >= 0)) return null;
    const mid = (sym) => { const x = q[sym]; return x?.bid > 0 && x?.ask > 0 ? (x.bid + x.ask) / 2 : null; };
    const pts = [];
    for (const [k, c] of e.C) {
      const cm = mid(c), pm = e.P.has(k) ? mid(e.P.get(k)) : null;
      if (cm === null || pm === null) continue;
      const kd = k - (bs(k, k, T, 0.3, 'C') - bs(k, k, T, 0.3, 'P'));     // the strike discounted, as the model discounts it
      if (Number.isFinite(kd)) pts.push([Math.abs(cm - pm), cm - pm + kd]);
    }
    if (!pts.length) return null;
    const near = pts.sort((a, b) => a[0] - b[0]).slice(0, 3).map((x) => x[1]).sort((a, b) => a - b);
    const v = near[Math.floor(near.length / 2)];
    return v > 0 ? v : null;
  }
  // An index has no minute bars either: its model values solve each contract's last trade at the implied price,
  // in the session of the expiration's latest trade (in place of loadMinuteBars' answer for modelExp)
  function flatBars(q, spot) {
    let last = null;
    for (const x of Object.values(q)) { const t = Date.parse(x?.last?.t || ''); if (Number.isFinite(t) && (last === null || t > last)) last = t; }
    return last === null || !(spot > 0) ? null : { und: st.und, session: nyDay(last), bars: [[0, spot]], flat: true };
  }
  // An index's latest daily close (indices.json, saved with each deployment), shown beside its implied price
  let indexList;
  async function indexClose(und) {
    indexList ||= fetch('indices.json', { cache: 'no-cache' }).then((r) => (r.ok ? r.json() : null)).catch(() => null);
    const c = (await indexList)?.closes?.[und];
    return c?.close > 0 && /^\d{4}-\d{2}-\d{2}$/.test(c.date || '') ? c : null;
  }
  const closeDay = (c) => new Date(c.date + 'T12:00:00Z').toLocaleDateString('en-US', { weekday: 'short', timeZone: 'UTC' });
  // the price in the status line: an index's says it's implied, with its latest close
  const priceTxt = () => (!st.spot ? '' : !st.implied ? usd(st.spot)
    : `${usd(st.spot)} (implied)${st.close ? ` · close ${usd(st.close.close)} ${closeDay(st.close)}` : ''}`);
  // the stock's latest print on any feed, after-hours and overnight included (the overnight feed comes back
  // empty without a subscription for it); the usual price when there's none
  let lastSnap = null;      // the stock snapshot (default feed) loadSpot got last
  // the stock's range over the last day (dayRange), marked along the chart's x-axis: after loadSpot, for its snapshot
  async function loadRange(und) {
    const hl = await sessionHiLo(acct.api(), acct.data, [und]);
    return dayRange(hl[und], lastSnap?.und === und ? lastSnap.snaps : null);
  }
  async function loadSpot(und) {
    const { snaps, price } = await spotOf(und);
    lastSnap = { und, snaps };
    return price;
  }
  // that price, with the snapshots it came from (default feed, overnight)
  async function spotOf(und) {
    const api = acct.api();
    const books = await Promise.all([api.stockSnapshots([und]), api.stockSnapshots([und], 'overnight')].map((p) => p.catch(() => ({}))));
    const snaps = books.map((b) => b?.[und] || null);
    let best = null;
    for (const b of books) { const tr = b?.[und]?.latestTrade; if (tr?.p > 0 && (!best || Date.parse(tr.t) > Date.parse(best.t))) best = tr; }
    if (best) return { snaps, price: +best.p };
    const p = await api.latestPrices([und]);
    return { snaps, price: p[und] || null };
  }
  // the stock's regular-hours 1-minute closes in its latest session ([time, close] in order), for the price
  // at the minute of an option's last trade; cached for a minute
  async function loadMinuteBars(und) {
    const c = st.mbars;
    if (c && c.und === und && Date.now() - c.at < 60e3) return c;
    // the bars don't change while the market is closed once the session's last minutes are in (free plans see
    // them 16 minutes late); otherwise only the minutes since the last download are asked for
    const until = await closedUntil();
    if (c && c.und === und && until && c.until === until) return c;
    const more = c && c.und === und && c.bars.length;
    const api = acct.api();
    // (the first time, from the latest session's open, as the report's model prices ask (only that session is used), or
    // from where the 1m MA's bars start (loadBands), so one download serves both; over the last 6 days when there's no
    // regular-hours bar in them, a halt)
    const m1 = TIMEFRAMES.find((t) => t.src === '1Min'), first = m1 ? (await intraSessions(m1))[0]?.open : null;
    const start = new Date(more ? c.at - 20 * 6e4 : Math.min(latestSessionOpen(), first ?? Infinity)).toISOString();
    let raw = (await api.stockBars([und], '1Min', start).catch(() => ({ bars: {} }))).bars[und] || [];
    if (!more && !raw.some((b) => inRegularHours(Date.parse(b.t)))) raw = (await api.stockBars([und], '1Min', new Date(Date.now() - 6 * 864e5).toISOString()).catch(() => ({ bars: {} }))).bars[und] || [];
    const fresh = raw.map((b) => [Date.parse(b.t), +b.c]).filter(([t, v]) => Number.isFinite(t) && v > 0 && inRegularHours(t));
    const bars = [...new Map([...(more ? c.bars : []), ...fresh]).entries()].sort((a, b) => a[0] - b[0]);
    const session = bars.length ? nyDay(bars[bars.length - 1][0]) : null;
    const settled = until && !justClosed(Date.now(), 20);
    st.mbars = { und, at: Date.now(), session, until: settled ? until : null, bars: bars.filter(([t]) => nyDay(t) === session) };
    return st.mbars;
  }

  // the stock's 5-minute bars over two weeks for the engine (at either Model): its realized volatility (kf.rv) and
  // its pace filter (its regime and fat-tailed moves at Model: Kalman filter, see kf.pace), sent with the next Kalman
  // request; again after an hour. With them its daily closes over the last 500 days, for its pull toward its fair
  // value (kf.pull), which the chance of profit carries; and at 3-factor and 5-factor, its daily betas to the
  // published factors
  async function loadPaceBars(und) {
    if (st.pbars?.und === und && Date.now() - st.pbars.at < 3600e3) return;
    st.pbars = { und, at: Date.now() };
    try { const b = (await acct.api().intradayBars([und]))[und]; if (b?.length) kf.bars[und] = b; } catch (_) { st.pbars = null; }
    try { const d = (await acct.api().dailyBars([und], new Date(Date.now() - 500 * 864e5).toISOString()))[und]; if (d?.length) kf.daily[und] = d; } catch (_) { /* no pull */ }
  }
  // ---- the 72-bar MA and Bollinger bands on each timeframe (bbCore): the closes behind them, by symbol
  const bbCl = new Map();    // symbol -> {day: closes, '1h': [[start, close]], ...}
  const clOf = (sym) => { if (!bbCl.has(sym)) bbCl.set(sym, {}); return bbCl.get(sym); };
  // daily closes over about 500 days (250 widths to rank against), kept for an hour per symbol
  const dbars = new Map();   // symbol -> {at, bars}
  async function loadDaily(syms) {
    const need = syms.filter((s) => !(Date.now() - (dbars.get(s)?.at || 0) < 3600e3));
    if (need.length) {
      const got = await acct.api().dailyBars(need, new Date(Date.now() - 500 * 864e5).toISOString());
      for (const s of need) dbars.set(s, { at: Date.now(), bars: got[s] || [] });
    }
    for (const s of syms) clOf(s).dayBars = dbars.get(s)?.bars || [];
  }
  // the regular sessions of the last 100 days, [{open, close}] in ms (the NYSE calendar in hours.js: 9:30 to 16:00,
  // 13:00 on early-close days), those that have opened
  async function sessions() {
    const out = [], now = Date.now();
    for (let d = new Date(now - 100 * 864e5).toISOString().slice(0, 10), end = todayISO(); d <= end; d = addDays(d, 1)) {
      if (isTradingDay(d)) out.push({ open: nyAt(d, '09:30'), close: sessionClose(d) });
    }
    return out.filter((x) => x.open <= now);
  }
  // a timeframe's raw bars by feed and symbol, those over 20 minutes old (settled on any feed) kept: each download
  // asks only for the bars from the last one kept on
  const ibars = new Map();   // `${tf}|${feed}|${symbol}` -> [{t, c}] in order
  const iso = (ms) => new Date(ms).toISOString();
  // the sessions a timeframe's MA and bands are computed over (those that have opened)
  async function intraSessions(tf) {
    const ss = await sessions();
    return ss.slice(-Math.min(ss.length, Math.ceil((BB_N + BB_RANK + 1) / Math.ceil(390 / tf.min)) + 1));
  }
  async function loadIntra(syms, tf) {
    const sess = await intraSessions(tf);
    if (!sess.length) return;
    const key = (s) => `${tf.id}|${feed.mode}|${s}`;
    const kept = (s) => ibars.get(key(s)) || [];
    const from = (s) => { const b = kept(s); return b.length ? Date.parse(b[b.length - 1].t) + 1000 : sess[0].open; };
    // the symbols with bars kept, from the earliest of their last ones; the others from the first session's open
    const bars = {};
    let end = Date.now();
    for (const list of [syms.filter((s) => ibars.has(key(s))), syms.filter((s) => !ibars.has(key(s)))]) {
      if (!list.length) continue;
      const r = await acct.api().stockBars(list, tf.src, iso(Math.min(...list.map(from))));
      Object.assign(bars, r.bars);
      end = Math.min(end, r.end);
    }
    const settled = Date.now() - 20 * 6e4, srcMs = (tf.src === '30Min' ? 30 : tf.min) * 6e4;
    for (const s of syms) {
      const got = (bars[s] || []).filter((b) => Date.parse(b.t) >= from(s));
      const all = [...kept(s), ...got.map((b) => ({ t: b.t, c: b.c }))].filter((b) => Date.parse(b.t) >= sess[0].open);
      ibars.set(key(s), all.filter((b) => Date.parse(b.t) + srcMs <= settled));
      clOf(s)[tf.id] = sessionBars(all, tf, sess, end);
    }
  }
  // the closes behind every timeframe for `syms`: daily and each intraday one, with what failed left as it was
  // (`tfs`: only these timeframes' ids; intraday bars are costly: Alpaca counts the minutes in them, extended hours
  // too, so an hour's bar over a quarter of a year takes about 5 pages a symbol)
  async function loadBands(syms, tfs = null) {
    if (!acct.api() || !syms.length) return;
    const want = TIMEFRAMES.filter((t) => t.src && (!tfs || tfs.includes(t.id)));
    // the ids of the timeframes that failed (rate limits, network)
    const res = await Promise.all([loadDaily(syms).then(() => null), ...want.map((t) => loadIntra(syms, t).then(() => null))]
      .map((p, i) => p.catch((e) => { console.warn('MA and bands:', e); return i === 0 ? 'day' : want[i - 1].id; })));
    return res.filter(Boolean);
  }
  // every timeframe's MA and bands for a symbol at `price`, {tf id: bbCore result or null}
  function bandsAll(sym, price) {
    const c = bbCl.get(sym) || {};
    const out = {};
    for (const t of TIMEFRAMES) out[t.id] = t.id === 'day' ? (c.dayBars ? bollinger(c.dayBars, price) : null) : (c[t.id] ? bbCore(c[t.id].map((x) => x[1]), price) : null);
    return out;
  }
  const tfsOn = () => TIMEFRAMES.filter((t) => bbTfs.has(t.id));
  // the turned-on timeframes' MAs and bands for the chart, each its own legend item
  function bandsOf(und) {
    const all = bandsAll(und, st.spot);
    return tfsOn().filter((t) => all[t.id]).map((t) => ({ ...all[t.id], name: `${t.label} 72-bar MA`, tf: t.label, k: TIMEFRAMES.indexOf(t) }));
  }
  // one line per timeframe, each with the higher of daily and 1h as its context
  function bandsLines(sym, price) {
    const all = bandsAll(sym, price);
    return TIMEFRAMES.filter((t) => all[t.id]).map((t, i) => {
      const ctx = {};
      for (const h of TIMEFRAMES.slice(0, 2)) if (TIMEFRAMES.indexOf(h) < TIMEFRAMES.indexOf(t) && all[h.id]) ctx[h.label] = all[h.id];
      return bandsTxt(all[t.id], t.label, ctx);
    });
  }
  function renderBands() {
    const box = $('sBands');
    if (!box) return;
    const lines = st.und ? bandsLines(st.und, st.spot) : [];
    const fl = st.und ? factorLine(st.und) : null;
    if (fl) lines.push(fl);
    box.replaceChildren(...lines.map((l) => el('div', { text: l })));
    box.hidden = !lines.length;
  }
  // the loaded symbol's MA and bands again every minute, the setups list every 5 minutes, while the explorer's tab
  // is open (nothing is downloaded for it while another tab shows)
  let bbTick = 0;
  setInterval(async () => {
    if (document.hidden || box.offsetParent === null || !st.und || !acct.api()) return;
    bbTick++;
    await loadBands([st.und]);
    renderBands(); draw();
    if (bbTick % 5 === 0 && $('sSetupsL').open) fillSetups();
    if (bbTick % 5 === 0 && $('sFactL').open) fillFactors();
    if (bbTick % 5 === 0 && $('sSkewL').open) fillSkew();
    if (bbTick % 5 === 0 && $('sTailL').open) fillTail();
  }, 60e3);
  // the regime the stock's bars show, for the status line at Model: Kalman filter
  function regimeTxt(und) {
    const p = kalmanish() ? kf.pace[und]?.volatile : null;
    if (p == null) return '';
    return ` · ${p >= 0.5 ? 'volatile' : 'calm'} regime (${Math.round(100 * Math.max(p, 1 - p))}% likely)`;
  }

  // ------------------------------------------------------------------ chooser
  const nameOf = (s, side) => s.names[side === 'buy' ? 0 : 1];
  const an = (name) => `${/^[aeiou]/i.test(name) ? 'an' : 'a'} ${name.toLowerCase()}`;
  const groups = [...new Set(OFFERED.map((s) => s.group))];
  $('stratPick').replaceChildren(...groups.map((g) => {
    const f = el('div', { class: 'sgroup' }, el('span', { class: 'sgname', text: g }));
    for (const s of OFFERED.filter((x) => x.group === g)) {
      const b = el('button', { type: 'button', class: 'chip', 'data-id': s.id, 'aria-pressed': 'false', text: nameOf(s, s.side) });
      b.addEventListener('click', () => { st.pick = s; st.side = s.side; store.set(PICK_KEY, s.id); build(); });
      f.append(b);
    }
    return f;
  }));
  function chipNames() {
    for (const b of $('stratPick').querySelectorAll('.chip')) {
      const s = STRATEGIES.find((x) => x.id === b.dataset.id);
      const on = s === st.pick;
      b.setAttribute('aria-pressed', String(on));
      b.textContent = nameOf(s, on ? st.side : s.side);
    }
  }

  // symbols: everything with an open position (shares or options), plus anything typed
  // held names that have listed options: an option position proves it, otherwise Alpaca's asset record
  // says (its has_options attribute); CUSIPs and other non-tickers are left out
  const hasOpts = new Map();   // symbol -> true/false, or a pending promise
  async function optionable(sym) {
    if (!hasOpts.has(sym)) {
      if (!acct.api()) return false;
      hasOpts.set(sym, optionAsset(sym).then((x) => (x === undefined ? asset(sym) : x)).then((a) => {
        if (!a) hasOpts.delete(sym);
        return Array.isArray(a?.attributes) && a.attributes.includes('has_options');
      }));
    }
    return hasOpts.get(sym);
  }
  const assets = new Map();   // symbol -> pending promise of Alpaca's asset (null when the lookup failed)
  // symbols Alpaca doesn't know (its asset lookup answered 404, e.g. a position it can't trade), remembered on this
  // device so they're never looked up again; other failures are asked again next time
  const UNKNOWN_KEY = 'alpaca-analyzer.unknownSymbols';
  const unknown = new Set((() => { try { return JSON.parse(localStorage.getItem(UNKNOWN_KEY) || '[]'); } catch (_) { return []; } })());
  // Every active symbol with options, in one download per page (instead of a lookup per symbol): what optionable and
  // tradesOptions ask, and most names; a symbol not in it is looked up on its own only for its name.
  let optionAssets = null;
  function optionList() {
    const api = acct.api();
    if (!api) return Promise.resolve(null);
    optionAssets ||= api.get(`${api.base}/v2/assets`, { status: 'active', attributes: 'has_options' })
      .then((list) => { if (Array.isArray(list)) setOptionsHours(list); return new Map((Array.isArray(list) ? list : []).map((a) => [a.symbol, a])); })
      .catch(() => { optionAssets = null; return null; });
    return optionAssets;
  }
  // the asset record when the symbol has options (null when it doesn't); undefined when the list couldn't be had
  const optionAsset = (sym) => optionList().then((m) => (m ? m.get(sym) || null : undefined));
  function asset(sym) {
    if (unknown.has(sym)) return Promise.resolve(null);
    if (!assets.has(sym)) return optionAsset(sym).then((a) => (a !== undefined && a !== null ? a : lookup(sym)));
    return assets.get(sym);
  }
  function lookup(sym) {
    if (unknown.has(sym)) return Promise.resolve(null);
    if (!assets.has(sym)) {
      const api = acct.api();
      if (!api) return Promise.resolve(null);
      assets.set(sym, api.get(`${api.base}/v2/assets/${encodeURIComponent(sym)}`).catch((e) => {
        if (e.status === 404) {
          unknown.add(sym);
          try { localStorage.setItem(UNKNOWN_KEY, JSON.stringify([...unknown])); } catch (_) { /* storage unavailable */ }
        } else assets.delete(sym);
        return null;
      }));
    }
    return assets.get(sym);
  }
  // The company name first in a symbol chip's tooltip, once Alpaca's asset lookup returns it.
  function nameChip(b, sym) {
    asset(sym).then((a) => { if (a?.name) b.title = b.title ? `${a.name}\n${b.title}` : a.name; });
  }
  // A ticker linked to Alpaca's trade page, then a chart icon linking to TradingView (the report's script shows its
  // mini chart on hover): the engine's own ticker markup (#tk-tpl), so it matches the other tabs exactly.
  function tickerLinks(und) {
    let t = null;
    try { t = JSON.parse(document.getElementById('tk-tpl')?.textContent || 'null'); } catch (_) { /* none */ }
    if (!t?.html || !TICKER.test(und)) return [und];
    const tv = t.tv?.[und] || und;
    const tpl = document.createElement('template');
    tpl.innerHTML = t.html.replaceAll('{Q}', tv.replace(':', '%3A')).replaceAll('{TV}', tv).replaceAll('{U}', und);
    return [...tpl.content.childNodes];
  }
  async function heldUnderlyings() {
    const out = new Set();
    for (const p of acct.positions() || []) {
      const m = OCC.exec(p.symbol || '');
      if (m) { out.add(undOf(m[1])); hasOpts.set(undOf(m[1]), true); } else if (TICKER.test(p.symbol || '')) out.add(p.symbol);
    }
    const syms = [...out].sort();
    const ok = await Promise.all(syms.map(optionable));
    return syms.filter((_, i) => ok[i]);
  }
  // Whether Alpaca trades options on a symbol: its asset record (looked up once per page and shared with the name
  // tooltips) is active and tradable and has options. Index option roots and other symbols Alpaca doesn't list fail it.
  // Without an account to ask, every symbol passes.
  function tradesOptions(sym) {
    if (!acct.api()) return Promise.resolve(true);
    return optionAsset(sym).then((x) => (x === undefined ? asset(sym) : x)).then((a) => a?.status === 'active' && a.tradable === true && Array.isArray(a.attributes) && a.attributes.includes('has_options'));
  }
  // The most active options underlyings (Cboe's list, saved with each deployment), top 50 by volume, those held and
  // those whose options Alpaca can't trade left out.
  let activeList, activeRun = 0;
  // that list ({symbols: [{symbol, volume}], when}) without the symbols in `held`
  async function activeOf(held) {
    activeList ||= fetch('active.json', { cache: 'no-cache' }).then((r) => (r.ok ? r.json() : null)).catch(() => null);
    const a = await activeList;
    const skip = new Set(held);
    const all = (Array.isArray(a?.symbols) ? a.symbols : []).filter((x) => TICKER.test(x?.symbol || '') && !skip.has(x.symbol));
    const syms = [];
    for (let i = 0; i < all.length && syms.length < 50;) {
      const batch = all.slice(i, i + 50 - syms.length);
      i += batch.length;
      const ok = await Promise.all(batch.map((x) => tradesOptions(x.symbol)));
      syms.push(...batch.filter((_, j) => ok[j]));
    }
    const when = a?.date ? new Date(a.date).toLocaleString(undefined, { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' }) : '';
    return { symbols: syms, when };
  }
  // The underliers whose options trade in the extended sessions (hours.js: Alpaca's has_options_extended_hours), then
  // the indexes whose options Alpaca trades (its active, tradable us_index assets with options, the other roots
  // left out), those held and those whose options Alpaca can't trade left out.
  let indexSyms;
  async function extOf(held) {
    const api = acct.api();
    if (api) indexSyms ||= api.get(`${api.base}/v2/assets`, { status: 'active', asset_class: 'us_index' })
      .then((list) => (Array.isArray(list) ? list : []).filter((a) => a.tradable === true && Array.isArray(a.attributes) && a.attributes.includes('has_options') && !ROOT_UND.has(a.symbol) && TICKER.test(a.symbol)).map((a) => a.symbol).sort())
      .catch(() => { indexSyms = null; return []; });
    await optionList();   // Alpaca's own extended-hours list, once it's downloaded
    const skip = new Set(held);
    const ext = optionsExtendedList().filter((x) => !skip.has(x));
    const ok = await Promise.all(ext.map(tradesOptions));
    const idx = ((await indexSyms) || []).filter((x) => !skip.has(x));
    return [...ext.filter((_, i) => ok[i]).map((symbol) => ({ symbol, index: false })), ...idx.map((symbol) => ({ symbol, index: true }))];
  }
  function fillActive(held) { return screening(() => fillActive0(held)); }
  function fillActive0(held) {
    const run = ++activeRun;
    return Promise.all([activeOf(held), extOf(held)]).then(([{ symbols: syms, when }, ext]) => {
      if (run !== activeRun) return;   // a newer fill started meanwhile
      $('sExt').replaceChildren(...ext.map(({ symbol: s, index }) => {
        const b = el('button', { type: 'button', class: 'chip small', text: s });
        chartChip(b, s, [index ? 'Index options: the regular session only at Alpaca' : 'Options also trade in the Early Morning and After Hours sessions']);
        b.setAttribute('aria-pressed', String(s === st.und));
        b.addEventListener('click', () => { $('sSym').value = s; loadUnderlying(s); });
        return b;
      }));
      $('sExtL').hidden = !ext.length;
      extSyms = ext.map((x) => x.symbol);
      $('sActive').replaceChildren(...syms.map(({ symbol: s, volume }) => {
        const b = el('button', { type: 'button', class: 'chip small', text: s });
        chartChip(b, s, [`${(+volume).toLocaleString()} contracts in Cboe's most active options${when ? `, updated ${when}` : ''}`]);
        b.setAttribute('aria-pressed', String(s === st.und));
        b.addEventListener('click', () => { $('sSym').value = s; loadUnderlying(s); });
        return b;
      }));
      orderBadges();
      $('sActiveL').hidden = !syms.length;
      activeSyms = syms.map((x) => x.symbol);
      // each list again only when its symbols changed; otherwise only the loaded symbol's chip is marked
      const mark = (id) => { for (const c of $(id).querySelectorAll('button.chip')) c.setAttribute('aria-pressed', String(c.firstChild.textContent === st.und)); };
      if (setupsKey() !== setupsFor) fillSetups(); else mark('sSetups');
      if (facKey() !== facFor) fillFactors(); else mark('sFact');
      if (setupsKey() !== skewFor) fillSkew(); else mark('sSkew');
      if (setupsKey() !== tailFor) fillTail(); else mark('sTail');
    });
  }
  // The held, open order, typed and most active symbols by their 72-day MA and Bollinger setup (bollinger), grouped
  // like the Held row; downloaded when the list is first opened, and again as the symbols change while it's open
  let activeSyms = [], extSyms = [], heldSyms = [], setupsRun = 0, setupsFor = null;   // setupsFor: the symbols (setupsKey) it was filled for
  // the symbols of every other open order (stock orders, closing orders) whose options Alpaca trades, and those typed
  // into the symbol box and loaded on this visit
  let orderSyms = [];
  const typedSyms = new Set();
  const setupSyms = () => [...new Set([...heldSyms, ...orderSyms, ...typedSyms, ...activeSyms, ...extSyms])];
  const setupsKey = () => setupSyms().join(',');
  const STATES = ['confirmed', 'forming', 'rejected', null];
  const SETUP_ORDER = [['trend', 1], ['trend', -1], ['revert', 1], ['revert', -1], ['bounce', 1], ['bounce', -1], [null, 0]];
  // the timeframe badges: each turned on or off on its own, the list and the chart following them
  function fillTfChips() {
    $('sTfs').replaceChildren(...TIMEFRAMES.map((t) => {
      const b = el('button', { type: 'button', class: 'chip small', text: t.label, 'aria-pressed': String(bbTfs.has(t.id)) });
      b.addEventListener('click', () => {
        if (bbTfs.has(t.id)) bbTfs.delete(t.id); else bbTfs.add(t.id);
        store.set(TF_KEY, [...bbTfs].join(','));
        b.setAttribute('aria-pressed', String(bbTfs.has(t.id)));
        if (st.chain) draw();
        fillSetups();
      });
      return b;
    }));
  }
  fillTfChips();
  // a screener's loading (the most active, setups, factors, premium skew and tail odds lists, the scan), with the tab
  // bar's spinner turning while any of them is loading (acct.busy)
  async function screening(fill) { acct.busy?.(true); try { return await fill(); } finally { acct.busy?.(false); } }
  function fillSetups() { return screening(fillSetups0); }
  async function fillSetups0() {
    const syms = setupSyms();
    $('sSetupsL').hidden = !syms.length;
    if (!$('sSetupsL').open || !syms.length || !acct.api()) return;
    const run = ++setupsRun;
    setupsFor = setupsKey();
    const tfs = tfsOn();
    if (!tfs.length) { $('sSetups').replaceChildren(); $('sSetupsSt').textContent = 'Turn on a timeframe to see its setups.'; return; }
    const px = await acct.api().latestPrices(syms).catch(() => ({}));
    if (run !== setupsRun) return;
    // one timeframe at a time, the quickest first (Alpaca counts the minutes in each bar: an hour's bars over a
    // quarter of a year are the most), the list filled in as each one comes in; the tooltips show the others once loaded
    const order = [...tfs].sort((a, b) => (a.id === 'day' ? -1 : b.id === 'day' ? 1 : a.min - b.min));
    const failed = [];
    for (let i = 0; i < order.length; i++) {
      $('sSetupsSt').textContent = `Loading ${order[i].label} bars for ${syms.length} symbols (${i + 1} of ${order.length})…`;
      failed.push(...await loadBands(syms, [order[i].id]));
      if (run !== setupsRun) return;
      renderSetups(syms, tfs.filter((t) => order.slice(0, i + 1).includes(t) && !failed.includes(t.id)), px);
    }
    const short = syms.filter((x) => tfs.every((t) => !bandsAll(x, px[x])[t.id])).length;
    const bad = tfs.filter((t) => failed.includes(t.id)).map((t) => t.label);
    $('sSetupsSt').textContent = [bad.length ? `Could not load the ${bad.join(', ')} bars (Alpaca's rate limit?): they're left out` : '',
      short ? `${short} symbol${short > 1 ? 's have' : ' has'} too few bars` : ''].filter(Boolean).join(' · ');
  }
  // the setups list from what's loaded on timeframes `tfs`: each symbol in the group of every setup one of them shows,
  // those timeframes as badges on its chip
  function renderSetups(syms, tfs, px) {
    const rows = syms.map((s) => ({ s, all: bandsAll(s, px[s]) }));
    $('sSetups').replaceChildren(...SETUP_ORDER.map(([k, d]) => {
      const list = rows.map((r) => {
        const on = tfs.filter((t) => r.all[t.id] && (k === null ? tfs.every((u) => !r.all[u.id]?.setup) && r.all[t.id] : r.all[t.id].setup === k && r.all[t.id].dir === d));
        return on.length ? { ...r, on: k === null ? [] : on, tf: on[0], b: r.all[on[0].id] } : null;
      }).filter(Boolean);
      if (!list.length) return null;
      // most timeframes first, then confirmed before forming before rejected (on the shortest timeframe), then by name
      const rank = (r) => STATES.indexOf(r.on.length ? r.all[r.on[r.on.length - 1].id].state : null);
      list.sort((a, b) => (b.on.length - a.on.length) || (rank(a) - rank(b)) || (a.s < b.s ? -1 : 1));
      const name = el('span', { class: 'sgname', text: setupName(list[0].b) });
      name.title = setupIdea(list[0].b);
      return el('div', { class: 'sheld' }, name, el('span', {}, ...list.map(({ s, on, all, tf }) => {
        const c = el('button', { type: 'button', class: 'chip small', text: s });
        for (const t of on) c.append(el('span', { class: 'sbadge pos', text: t.label }));
        c.setAttribute('aria-pressed', String(s === st.und));
        // a setup's chip loads its strategy too (setupStrikes), from its longest timeframe (rejected there: the breakout
        // the other way); No setup only loads the symbol
        const rej = k !== null && all[on[0].id]?.state === 'rejected';
        const plan = k === null ? null : rej ? { setup: 'breakout', dir: -d, tf: on[0] } : { setup: k, dir: d, tf: on[0] };
        c.addEventListener('click', () => {
          $('sSym').value = s;
          loadUnderlying(s, plan);
        });
        // its tooltip: the chart at that timeframe (No setup: its longest with bars) above the lines (bbPop)
        bbChips.set(c, { s, tf: plan?.tf || tf, plan, px: px[s], own: [] });
        return c;
      })));
    }).filter(Boolean));    orderBadges();
  }
  $('sSetupsL').addEventListener('toggle', () => { if ($('sSetupsL').open) fillSetups(); });
  // A symbol chip's tooltip in any of the explorer's lists, shown on hover or focus as the tickers' chart icons show
  // theirs (the report's #tvpop): the last 144 bars at its timeframe with the 72-bar MA and Bollinger bands, the strikes
  // its click loads (setupStrikes; premium skew and tail odds: their vertical), the header Model's forecast of the next
  // 12 bars in a cloud of its uncertainty, then the chip's lines (chipLines)
  const bbChips = new WeakMap();   // chip -> {s, tf, plan, px, own (its list's own lines), sk (its strikes, when no plan)}
  // a chip outside the setups list: its chart at the setups' No setup timeframe (chipTf), its list's lines `own` under
  // the price, `sk` the strikes its click loads ({legs, name, exp}) when it loads any
  function chartChip(c, s, own, sk = null) { bbChips.set(c, { s, tf: null, plan: null, px: null, own, sk }); }
  // a premium skew or tail odds chip's vertical (loadUnderlying's): bull call spread up (`dir` > 0), bear put spread down
  function vertLegs(dir, r) {
    const t = dir > 0 ? 'C' : 'P', pick = STRATEGIES.find((x) => x.id === (dir > 0 ? 'call-vert' : 'put-vert'));
    return { legs: [{ k: dir > 0 ? r.lo : r.hi, r: 1, t }, { k: dir > 0 ? r.hi : r.lo, r: -1, t }], name: nameOf(pick, 'buy'), exp: r.exp };
  }
  // as a No setup chip's: the longest timeframe turned on with bars (the first turned on when none has them yet; Daily
  // with none turned on)
  function chipTf(s) {
    const on = tfsOn();
    return on.find((t) => barsOf(s, t).length > BB_N) || on[0] || TIMEFRAMES[0];
  }
  // the lines under the chart: the price, the list's own lines, its open orders to open a position (the badge), then
  // the MA and bands on each timeframe (bandsLines); without a price yet, the list's own lines only
  function chipLines(info, price) {
    const n = orderN[info.s], ord = n ? [`${n} open order${n > 1 ? 's' : ''} to open a position`] : [];
    if (!(price > 0)) return [...info.own, ...ord];
    return [usd(price), ...info.own, ...ord, ...bandsLines(info.s, price)];
  }
  const BB_SHOW = 144, BB_AHEAD = 12;
  let bbPop = null, bbCur = null, bbShowT = null, bbHideT = null, bbSeq = 0;
  const two = (n) => String(n).padStart(2, '0');
  const nyText = (ms) => { const m = nyMin(ms); return `${nyDay(ms)} ${two(Math.floor(m / 60))}:${two(m % 60)}`; };
  // a timeframe's completed bars as [New York time text, close], oldest first (daily: completed sessions, as bollinger)
  function barsOf(sym, tf) {
    const c = bbCl.get(sym) || {};
    if (tf.id !== 'day') return (c[tf.id] || []).map(([t, v]) => [nyText(t), v]);
    const now = Date.now(), today = nyDay(now), done = nyMin(now) >= REGULAR_CLOSE;
    return [...new Map((c.dayBars || []).map((b) => [nyDay(Date.parse(b.t)), +b.c]).filter(([d, v]) => d && v > 0 && (d < today || (d === today && done)))).entries()]
      .sort((a, b) => (a[0] < b[0] ? -1 : 1));
  }
  // when the bar starting at `b` (nextBars' text) ends: its session's close at the latest, a daily bar's close
  const barEnd = (tf, b) => (tf.id === 'day' ? sessionClose(b) : Math.min(nyAt(b.slice(0, 10), b.slice(11)) + tf.min * 6e4, sessionClose(b.slice(0, 10))));
  // the starts of the `n` bars after the one starting at `last` (New York time text), regular sessions only
  function nextBars(tf, last, n) {
    const out = [];
    if (tf.id === 'day') {
      for (let d = addDays(last, 1); out.length < n; d = addDays(d, 1)) if (isTradingDay(d)) out.push(d);
      return out;
    }
    const step = tf.min * 6e4;
    let day = last.slice(0, 10), t = nyAt(day, last.slice(11)) + step;
    while (out.length < n) {
      if (t >= sessionClose(day)) { do day = addDays(day, 1); while (!isTradingDay(day)); t = nyAt(day, '09:30'); }
      out.push(nyText(t)); t += step;
    }
    return out;
  }
  // the header Model's forecast of the stock's log move 1 to 12 bars ahead (quantiles, as the explorer's moves), from
  // the explorer's engine instance as its own moves are (kfExp); null at Last trade, which has no forecast of its own
  const bbFc = new Map();          // symbol|timeframe|model|last bar -> promise of [quantiles] by bars ahead
  function chipForecast(sym, tf, spot, last) {
    if (!kalmanish()) return Promise.resolve(null);
    const key = [sym, tf.id, model.mode, last].join('|');
    if (!bbFc.has(key)) {
      bbFc.set(key, (async () => {
        const api = acct.api(), mod = await engineMod();
        if (!api || !mod) return null;
        const bars = (await api.intradayBars([sym]))[sym];
        if (!bars?.length) return null;
        // each forecast aims at the close of one of the next bars, across the breaks between sessions
        const id = (h) => `bb ${tf.id} ${h}`, until = {};
        nextBars(tf, last, BB_AHEAD).forEach((b, i) => { until[id(i + 1)] = barEnd(tf, b); });
        const req = { now: Date.now(), spots: { [sym]: spot }, quotes: [], trades: [], want: [], und: sym, bars, daily: dbars.get(sym)?.bars || [], until };
        if (factorK()) { req.model = model.mode; const f = await kf.factorsFor(api); if (f) req.factors = f; }
        await kf.call(mod, req);
        const qs = Array.from({ length: BB_AHEAD }, (_, i) => kf.pace[sym]?.moves?.[id(i + 1)]);
        return qs.every((q) => q?.length > 1) ? qs : null;
      })().catch((e) => { bbFc.delete(key); throw e; }));
    }
    return bbFc.get(key);
  }
  // the strikes a setup chip's click loads (as loadUnderlying and setupStrikes pick them): {legs: [{k, r, t}], name, exp}, or null
  async function chipStrikes(sym, plan, spot) {
    const b = bandsAll(sym, spot)[plan.tf.id];
    if (!b || !(spot > 0) || !SETUP_PICK[plan.setup]) return null;
    const [id, side] = SETUP_PICK[plan.setup][plan.dir];
    const pick = STRATEGIES.find((x) => x.id === id);
    const chain = await loadContracts(sym);
    const exps = Object.keys(chain).sort();
    if (!exps.length) return null;
    const exp = setupExp(exps, plan.tf), t = pick.legs[0].t;
    const ks = [...(chain[exp]?.[t]?.keys() || [])].sort((a, c) => a - c);
    if (ks.length < 2) return null;
    // the bouncing setups' width takes the at-the-money volatility (width0), from the expiration's quotes
    let iv = null;
    if (plan.setup === 'bounce') {
      const rows = (await acct.api().optionChain(sym, exp)).rows, cs = [...(chain[exp]?.C?.keys() || [])];
      const k = cs.length ? nearest(cs, spot) : null;
      for (const x of ['C', 'P']) iv = iv || (+rows[chain[exp]?.[x]?.get(k)]?.impliedVolatility > 0 ? +rows[chain[exp][x].get(k)].impliedVolatility : null);
    }
    const lh = planStrikes(plan, b, spot, ks, () => width0(ks, spot, iv, exp));
    if (!lh) return null;
    const sign = side === 'buy' ? 1 : -1;
    return { legs: legStrikes(pick, lh).map((k, i) => ({ k, r: pick.legs[i].q * sign, t: pick.legs[i].t })), name: nameOf(pick, side), exp };
  }
  // the chart into `div`; resolves to the price it took (null when it drew none)
  async function drawChipChart(div, info, seq) {
    const { s, tf, plan } = info, spot = info.px;
    let all = barsOf(s, tf);
    // a symbol the setups list hasn't loaded (or not on this timeframe): its bars now, as the list loads them
    if (all.length < BB_N + 1 && !(spot > 0)) {
      await loadBands([s], [tf.id]).catch(() => null);
      if (seq !== bbSeq) return null;
      all = barsOf(s, tf);
    }
    if (all.length < BB_N + 1) { div.textContent = `Too few ${tf.label} bars to chart.`; return null; }
    if (!plotly) { await loadScript(PLOTLY_CDN, PLOTLY_SRI); plotly = window.Plotly; }
    const c = colors(), col = c.series[[6, 4, 3, 7, 2][TIMEFRAMES.indexOf(tf) % 5]] || '#6250d6';
    const cl = all.map((x) => x[1]), n = cl.length, first = Math.max(BB_N - 1, n - BB_SHOW);
    // the MA and bands at each bar, from the 72 closes up to it (bbCore's)
    const xs = [], ma = [], lo = [], hi = [];
    for (let i = first; i < n; i++) {
      let sm = 0, ss = 0;
      for (let j = i - BB_N + 1; j <= i; j++) { sm += cl[j]; ss += cl[j] * cl[j]; }
      const m = sm / BB_N, sd = Math.sqrt(Math.max(ss / BB_N - m * m, 0));
      xs.push(all[i][0]); ma.push(m); lo.push(m - BB_K * sd); hi.push(m + BB_K * sd);
    }
    // the stock's price as a click takes it (loadSpot), so the strikes are the ones it loads
    const now = await spotOf(s).then((r) => r.price, () => null);
    if (seq !== bbSeq) return null;
    const last = all[n - 1][0], p0 = now > 0 ? now : spot > 0 ? spot : cl[n - 1];
    const [fc, sk] = await Promise.all([chipForecast(s, tf, p0, last).catch(() => null), plan ? chipStrikes(s, plan, p0).catch(() => null) : info.sk]);
    if (seq !== bbSeq) return null;
    const bb = (y, name, dash, lead) => ({ x: xs, y, mode: 'lines', name, line: { color: col, width: 1.5, dash }, legendgroup: 'bb', showlegend: lead, hovertemplate: `%{y:$.2f}<extra>${name}</extra>` });
    const data = [bb(lo, 'lower band', 'dot', false), bb(hi, 'upper band', 'dot', false), bb(ma, `${tf.label} 72-bar MA`, 'dash', true),
      { x: xs, y: cl.slice(first), mode: 'lines', name: `${s} close`, line: { color: c.ink, width: 1.6 }, hovertemplate: '%{y:$.2f}<extra>close</extra>' }];
    const ys = [...cl.slice(first), ...lo, ...hi];
    if (fc) {
      const fx = [last, ...nextBars(tf, last, BB_AHEAD)];
      const at = (p) => [p0, ...fc.map((q) => moveAt(q, p0, p))];
      const band = (z) => [at(Payoff.N(-z)), at(Payoff.N(z))];
      const mid = at(0.5), [dn, up] = band(2);
      data.push(...Payoff.qcloud(fx, band, c.s3, 'fc'), { x: fx, y: mid, mode: 'lines', name: 'Model forecast (±2σ shaded)', line: { color: c.s3, width: 1.5, dash: 'dashdot' }, legendgroup: 'fc',
        customdata: dn.map((v, i) => [v, up[i]]), hovertemplate: '%{y:$.2f} (±2σ %{customdata[0]:$.2f}–%{customdata[1]:$.2f})<extra>forecast</extra>' });
      ys.push(...dn, ...up);
    }
    // the strikes as the payoff chart draws them (Payoff.figure): bought in the accent color, sold in the loss color
    const shapes = [];
    const tag = (l) => `${l.r > 0 ? '+' : '−'}${l.k}${l.t}`;
    for (const l of sk?.legs || []) {
      const lc = l.r > 0 ? c.accent : c.loss;
      shapes.push({ type: 'line', xref: 'paper', yref: 'y', x0: 0, x1: 1, y0: l.k, y1: l.k, line: { color: rgba(lc, 0.7), width: 4 },
        label: { text: tag(l), textposition: 'start', yanchor: 'bottom', font: { size: 11, color: lc } } });
      ys.push(l.k);
    }
    let y0 = Math.min(...ys), y1 = Math.max(...ys);
    const pad = (y1 - y0) * 0.06;
    y0 -= pad; y1 += pad;
    const daily = tf.id === 'day';
    const layout = {
      paper_bgcolor: 'rgba(0,0,0,0)', plot_bgcolor: 'rgba(0,0,0,0)', font: { family: 'system-ui, sans-serif', size: 12, color: c.ink2 },
      margin: { l: 56, r: 12, t: 18, b: 30 }, height: 260, dragmode: false, hovermode: 'x unified', showlegend: false,
      hoverlabel: { bgcolor: c.surface, bordercolor: c.axis, font: { color: c.ink } },
      xaxis: { ...timeAxis([xs[0], ...(fc ? nextBars(tf, last, BB_AHEAD) : [last])], daily), gridcolor: c.grid, linecolor: c.axis, fixedrange: true },
      yaxis: { gridcolor: c.grid, linecolor: c.axis, tickformat: '$,.2f', range: [y0, y1], fixedrange: true, zeroline: false }, shapes,
    };
    div.textContent = '';
    await plotly.react(div, data, layout, { displaylogo: false, displayModeBar: false, responsive: true });
    if (seq !== bbSeq) return null;
    // what the chart shows, above it
    const what = [`${s} ${tf.label}: the last ${xs.length} bars, the 72-bar MA (dashed) and Bollinger bands (dotted)`];
    if (sk) what.push(`the strikes a click loads (${sk.name}, ${expLabel(sk.exp)})`);
    what.push(fc ? `the Model's forecast of the next ${BB_AHEAD} bars (dash-dotted, ±2σ shaded)` : kalmanish() ? 'no forecast: too few bars for the Model' : 'no forecast at Model: Last trade (pick Kalman filter or a factor model in the header\'s Model)');
    div.previousSibling.textContent = what.join(', ');
    return p0;
  }
  function showChip(chip) {
    clearTimeout(bbHideT);
    if (bbCur === chip) return;
    const info = bbChips.get(chip);
    if (!info) return;
    bbCur = chip;
    const seq = ++bbSeq;
    if (!bbPop) {
      bbPop = el('div', { id: 'bbpop', role: 'tooltip' });
      bbPop.hidden = true;
      bbPop.addEventListener('mouseenter', () => clearTimeout(bbHideT));
      bbPop.addEventListener('mouseleave', hideChipSoon);
    }
    // inside the report's root, whose styles it takes (#tvpop's frame); again after a redraw of the report
    if (!bbPop.isConnected) (box.closest('#report') || document.body).append(bbPop);
    // a setup chip's timeframe is its setup's; the others' the No setup one, picked as they show
    const at = info.tf ? info : { ...info, tf: chipTf(info.s) };
    const name = el('div'), lines = el('div', { class: 'muted sstatus' }, name);
    const fill = (p) => { lines.replaceChildren(name, ...chipLines(info, p).map((l) => el('div', { text: l }))); };
    fill(info.px);
    asset(info.s).then((a) => { if (a?.name && bbCur === chip) name.textContent = a.name; }).catch(() => {});
    const plot = el('div', { text: 'Loading the chart…', class: 'muted' });
    bbPop.replaceChildren(el('div', { class: 'muted sstatus', text: `${info.s} ${at.tf.label}` }), plot, lines);
    bbPop.hidden = false;
    placeChip();
    // the others' price (and MA and band lines) once the chart has it
    drawChipChart(plot, at, seq).then((p) => { if (seq !== bbSeq) return; if (!(info.px > 0) && p > 0) fill(p); placeChip(); })
      .catch((e) => { if (seq === bbSeq) plot.textContent = `The chart could not be drawn: ${e.message || e}`; });
  }
  // under the chip, or above it when it doesn't fit below (as #tvpop)
  function placeChip() {
    if (!bbCur || !bbPop) return;
    const r = bbCur.getBoundingClientRect(), w = bbPop.offsetWidth, h = bbPop.offsetHeight;
    bbPop.style.left = Math.max(8, Math.min(r.left, innerWidth - w - 8)) + 'px';
    bbPop.style.top = (r.bottom + h + 12 < innerHeight ? r.bottom + 6 : Math.max(8, r.top - h - 6)) + 'px';
  }
  function hideChip() {
    bbCur = null; bbSeq++;
    if (bbPop) { if (plotly) bbPop.querySelectorAll('.js-plotly-plot').forEach((d) => plotly.purge(d)); bbPop.hidden = true; bbPop.replaceChildren(); }
  }
  function hideChipSoon() { clearTimeout(bbShowT); clearTimeout(bbHideT); bbHideT = setTimeout(hideChip, 250); }
  const chipOf = (e) => { const c = e.target.closest?.('button.chip'); return c && bbChips.has(c) ? c : null; };
  for (const id of ['sHeld', 'sActive', 'sExt', 'sSetups', 'sFact', 'sSkew', 'sTail']) {
    $(id).addEventListener('mouseover', (e) => {
      const c = chipOf(e);
      if (!c) return;
      clearTimeout(bbShowT); clearTimeout(bbHideT);
      bbShowT = setTimeout(() => showChip(c), 150);     // not for every chip the pointer sweeps past
    });
    $(id).addEventListener('mouseout', (e) => { const c = chipOf(e); if (c && !c.contains(e.relatedTarget)) hideChipSoon(); });
    $(id).addEventListener('focusin', (e) => { const c = chipOf(e); if (c) showChip(c); });
    $(id).addEventListener('focusout', (e) => { if (chipOf(e)) hideChipSoon(); });
  }
  document.addEventListener('keydown', (e) => { if (e.key === 'Escape' && bbCur) hideChip(); });
  window.addEventListener('scroll', () => { if (bbCur) hideChip(); }, { passive: true, capture: true });
  // ---- Breaking from their group (at 3-factor and 5-factor): the held and most active symbols by their own move,
  // what their factors don't explain (the engine's factors module), on each timeframe turned on with its badges
  const FAC_TFS = [{ id: '5m', label: '5m' }, { id: '15m', label: '15m' }, { id: '1h', label: '1h' }, { id: 'day', label: 'Daily' }];
  const FAC_TF_KEY = 'alpaca-analyzer.factfs', FAC_Z = 2;
  const facTfs = new Set((() => { try { return (localStorage.getItem(FAC_TF_KEY) ?? '5m,15m,1h').split(',').filter((x) => FAC_TFS.some((t) => t.id === x)); } catch (_) { return ['5m', '15m', '1h']; } })());
  let facRun = 0, facFor = null;
  function fillFacTfChips() {
    $('sFacTfs').replaceChildren(...FAC_TFS.map((t) => {
      const b = el('button', { type: 'button', class: 'chip small', text: t.label, 'aria-pressed': String(facTfs.has(t.id)) });
      b.addEventListener('click', () => {
        if (facTfs.has(t.id)) facTfs.delete(t.id); else facTfs.add(t.id);
        try { localStorage.setItem(FAC_TF_KEY, [...facTfs].join(',')); } catch (_) { /* storage unavailable */ }
        b.setAttribute('aria-pressed', String(facTfs.has(t.id)));
        renderFactors();
      });
      return b;
    }));
  }
  fillFacTfChips();
  const FAC_NAMES = { market: 'market', size: 'size', value: 'value', profitability: 'profitability', investment: 'investment' };
  const sgn = (x, d = 2) => `${x < 0 ? '−' : x > 0 ? '+' : ''}${Math.abs(x).toFixed(d)}`;
  /** One reading's numbers (the engine's factors::Reading json) as text: its betas, how much they explain, and its own
   *  move on each timeframe. */
  function factorTxt(r) {
    const betas = r.names.map((n, i) => `${FAC_NAMES[n] || n} β ${r.betas[i].toFixed(2).replace('-', '−')}`).join(' · ');
    const z = FAC_TFS.filter((t) => r.z?.[t.id] != null).map((t) => `${t.label} ${sgn(r.z[t.id], 1)}σ`).join(', ');
    return { betas, explains: `explains ${Math.round(100 * r.r2)}% of its 5-minute moves`, z };
  }
  /** The Factors line under the loaded symbol's MA and bands. */
  function factorLine(und) {
    const r = factorK() ? kf.pace[und]?.factors : null;
    if (!r) return null;
    const t = factorTxt(r), today = r.z?.day;
    const flag = today == null ? '' : Math.abs(today) >= FAC_Z ? ` · own move today ${sgn(today, 1)}σ: breaking ${today > 0 ? 'up' : 'down'} from its group` : ` · own move today ${sgn(today, 1)}σ: in line with its group`;
    return `Factors (${r.k}-factor, 5m) · ${t.betas} · ${t.explains}${flag}`;
  }
  const facKey = () => `${model.mode}|${[...new Set([...heldSyms, ...activeSyms, ...extSyms])].join(',')}`;
  let facReads = {};
  function fillFactors() { return screening(fillFactors0); }
  async function fillFactors0() {
    const syms = [...new Set([...heldSyms, ...activeSyms, ...extSyms])];
    $('sFactL').hidden = !factorK() || !syms.length;
    if ($('sFactL').hidden) return;
    $('sFactSum').textContent = `Breaking from their group (${factorK()}-factor)`;
    if (!$('sFactL').open || !acct.api()) return;
    const mod = await engineMod();
    if (!mod) return;
    const run = ++facRun;
    facFor = facKey();
    $('sFactSt').textContent = `Loading 5-minute and daily bars for ${syms.length} symbols and the factor ETFs…`;
    try {
      const api = acct.api();
      const [bars, daily] = await Promise.all([api.intradayBars(syms), api.dailyBars(syms, new Date(Date.now() - 500 * 864e5).toISOString()).catch(() => ({}))]);
      if (run !== facRun) return;
      const req = { model: model.mode, syms: Object.fromEntries(syms.filter((x) => bars[x]?.length).map((x) => [x, { bars: bars[x], daily: daily[x] || [] }])) };
      const f = await kf.factorsFor(api);
      if (f) req.factors = f;
      if (run !== facRun) return;
      facReads = await kf.factors(mod, req);
      if (run !== facRun) return;
      const short = syms.filter((x) => !facReads[x]).length;
      $('sFactSt').textContent = short ? `${short} symbol${short > 1 ? 's have' : ' has'} too few bars, or the factor data couldn't be loaded` : '';
    } catch (e) {
      console.warn('Factors:', e);
      if (run === facRun) $('sFactSt').textContent = 'Could not load the bars (Alpaca\'s rate limit?)';
      return;
    }
    renderFactors();
  }
  // the list from the readings: each symbol under above, below or in line, the timeframes turned on that put it
  // there as badges on its chip
  function renderFactors() {
    const tfs = FAC_TFS.filter((t) => facTfs.has(t.id));
    if (!tfs.length) { $('sFact').replaceChildren(); $('sFactSt').textContent = 'Turn on a timeframe to see who is breaking from their group.'; return; }
    const rows = Object.entries(facReads);
    const groups = [
      ['Above its factors', `Its own move, what its factors don't explain, is at least ${FAC_Z}σ up on these timeframes`, (z) => z >= FAC_Z],
      ['Below its factors', `Its own move is at least ${FAC_Z}σ down on these timeframes`, (z) => z <= -FAC_Z],
    ];
    const out = groups.map(([name, tip, test]) => {
      const list = rows.map(([s, r]) => ({ s, r, on: tfs.filter((t) => r.z?.[t.id] != null && test(r.z[t.id])) })).filter((x) => x.on.length);
      list.sort((a, b) => (b.on.length - a.on.length) || (Math.abs(b.r.z[b.on[0].id]) - Math.abs(a.r.z[a.on[0].id])) || (a.s < b.s ? -1 : 1));
      return list.length ? [name, tip, list] : null;
    }).filter(Boolean);
    const flagged = new Set(out.flatMap((g) => g[2].map((x) => x.s)));
    const calm = rows.filter(([s]) => !flagged.has(s)).map(([s, r]) => ({ s, r, on: [] })).sort((a, b) => (a.s < b.s ? -1 : 1));
    if (calm.length) out.push(['In line with its factors', `Its own move is within ${FAC_Z}σ on every timeframe turned on`, calm]);
    $('sFact').replaceChildren(...out.map(([name, tip, list]) => {
      const n = el('span', { class: 'sgname', text: name });
      n.title = tip;
      return el('div', { class: 'sheld' }, n, el('span', {}, ...list.map(({ s, r, on }) => {
        const c = el('button', { type: 'button', class: 'chip small', text: s });
        for (const t of on) c.append(el('span', { class: 'sbadge pos', text: t.label }));
        const t = factorTxt(r);
        chartChip(c, s, [t.betas, t.explains, `own move: ${t.z}`]);
        c.setAttribute('aria-pressed', String(s === st.und));
        c.addEventListener('click', () => { $('sSym').value = s; loadUnderlying(s); });
        return c;
      })));
    }));    orderBadges();
  }
  $('sFactL').addEventListener('toggle', () => { if ($('sFactL').open) fillFactors(); });
  // ---- Put/call premium skew: the held, open order, typed and most active symbols (as the setups list) by how much
  // richer their calls are priced than their puts, or the reverse, on the first expiration at least a week out (the
  // builder's default): the 25-delta call's implied volatility minus the 25-delta put's, as a share of the
  // at-the-money one (the strike nearest the price, its call and put averaged). A chip loads the debit vertical the
  // way the sentiment points: it buys the strike nearest the price and sells the 25-delta strike, the rich side.
  const SKEW_DELTA = 0.25, SKEW_MIN_DAYS = 7;
  let skewRun = 0, skewFor = null, skewReads = {};
  // a contract's Black-Scholes delta (at the engine's rate, 4%)
  const bsDelta = (s, k, t, v, right) => {
    const d1 = (Math.log(s / k) + (0.04 + v * v / 2) * t) / (v * Math.sqrt(t));
    return right === 'C' ? ncdf(d1) : ncdf(d1) - 1;
  };
  /** One symbol's reading from one expiration's contracts `e` ({C, P}: strike -> contract) and chain snapshots `rows`
   *  with the stock at `spot`: { exp, call: {k, iv}, put: {k, iv}, atm: {k, iv}, skew, lo, hi }, null when it lacks the IVs. */
  function skewOf(e, rows, spot, exp) {
    const t = Math.max(yearsTo(exp), 1 / 252);
    const ivOf = (right, k) => { const v = +rows[e[right].get(k)]?.impliedVolatility; return v > 0 ? v : null; };
    const ks = [...new Set([...e.C.keys(), ...e.P.keys()])].sort((a, b) => a - b);
    if (!ks.length || !(t > 0)) return null;
    const ak = nearest(ks, spot), civ = e.C.has(ak) ? ivOf('C', ak) : null, piv = e.P.has(ak) ? ivOf('P', ak) : null;
    const atm = civ && piv ? (civ + piv) / 2 : civ || piv;
    // the out-of-the-money strike whose delta is nearest 25 (calls above the price, puts below it)
    const at = (right) => {
      let best = null;
      for (const k of e[right].keys()) {
        if (right === 'C' ? k <= ak : k >= ak) continue;
        const iv = ivOf(right, k);
        if (!iv) continue;
        const d = Math.abs(Math.abs(bsDelta(spot, k, t, iv, right)) - SKEW_DELTA);
        if (!best || d < best.d) best = { k, iv, d };
      }
      return best && { k: best.k, iv: best.iv };
    };
    const call = at('C'), put = at('P');
    if (!atm || !call || !put) return null;
    const skew = (call.iv - put.iv) / atm;
    // the vertical: bought at the strike nearest the price, sold at the 25-delta strike of the richer side
    const right = skew >= 0 ? 'C' : 'P';
    if (!e[right].has(ak)) return null;
    const [lo, hi] = right === 'C' ? [ak, call.k] : [put.k, ak];
    return { exp, call, put, atm: { k: ak, iv: atm }, skew, lo, hi };
  }
  const pctTxt = (v, d = 1) => `${(100 * v).toFixed(d)}%`;
  function skewTxt(r) {
    const k = (x) => usd(x).replace('.00', '');
    return [`${expLabel(r.exp)}`,
      `25-delta call ${k(r.call.k)}: IV ${pctTxt(r.call.iv)} · 25-delta put ${k(r.put.k)}: IV ${pctTxt(r.put.iv)} · at the money ${k(r.atm.k)}: IV ${pctTxt(r.atm.iv)}`,
      `skew ${r.skew >= 0 ? '+' : '−'}${pctTxt(Math.abs(r.skew))} of the at-the-money IV: ${r.skew >= 0 ? 'calls' : 'puts'} richer`,
      `click: ${r.skew >= 0 ? 'bull call' : 'bear put'} spread, buy ${k(r.skew >= 0 ? r.lo : r.hi)}, sell ${k(r.skew >= 0 ? r.hi : r.lo)}`].join('\n');
  }
  function fillSkew() { return screening(fillSkew0); }
  async function fillSkew0() {
    const syms = setupSyms();
    $('sSkewL').hidden = !syms.length;
    if (!$('sSkewL').open || !syms.length || !acct.api()) return;
    const run = ++skewRun;
    skewFor = setupsKey();
    const api = acct.api();
    if (!await pricingReady(await engineMod())) { $('sSkewSt').textContent = 'The pricing core could not load.'; return; }
    const px = await api.latestPrices(syms).catch(() => ({}));
    if (run !== skewRun) return;
    const reads = {}, bad = [];
    for (let i = 0; i < syms.length; i++) {
      const s = syms[i];
      $('sSkewSt').textContent = `Loading option quotes for ${syms.length} symbols (${i + 1} of ${syms.length})…`;
      try {
        const chain = await loadContracts(s);
        if (run !== skewRun) return;
        const exps = Object.keys(chain).sort().filter((e) => expClose(e) > Date.now());
        const exp = exps.find((e) => dteOf(e) >= SKEW_MIN_DAYS) || exps[exps.length - 1];
        const spot = px[s];
        if (!exp || !(spot > 0)) { bad.push(s); continue; }
        const rows = (await api.optionChain(s, exp)).rows;
        if (run !== skewRun) return;
        const r = skewOf(chain[exp], rows, spot, exp);
        if (r) reads[s] = r; else bad.push(s);
      } catch (e) {
        if (run !== skewRun) return;
        bad.push(s);
      }
      skewReads = reads;
      renderSkew();
    }
    skewReads = reads;
    renderSkew();
    $('sSkewSt').textContent = bad.length ? `No skew for ${bad.join(', ')}: no price, or no implied volatilities near the 25-delta strikes` : '';
  }
  // the list: each symbol under the side priced richer, largest skew first
  function renderSkew() {
    const rows = Object.entries(skewReads);
    const groups = [
      ['Calls richer (bullish)', 'The 25-delta call is priced at a higher implied volatility than the 25-delta put: the market pays more for upside. A chip loads a bull call spread that sells the rich call', (r) => r.skew > 0],
      ['Puts richer (bearish)', 'The 25-delta put is priced at a higher implied volatility than the 25-delta call: the market pays more for downside. A chip loads a bear put spread that sells the rich put', (r) => r.skew < 0],
    ];
    $('sSkew').replaceChildren(...groups.map(([name, tip, test]) => {
      const list = rows.filter(([, r]) => test(r)).sort((a, b) => (Math.abs(b[1].skew) - Math.abs(a[1].skew)) || (a[0] < b[0] ? -1 : 1));
      if (!list.length) return null;
      const n = el('span', { class: 'sgname', text: name });
      n.title = tip;
      return el('div', { class: 'sheld' }, n, el('span', {}, ...list.map(([s, r]) => {
        const c = el('button', { type: 'button', class: 'chip small', text: s });
        chartChip(c, s, skewTxt(r).split('\n'), vertLegs(r.skew > 0 ? 1 : -1, r));
        c.setAttribute('aria-pressed', String(s === st.und));
        c.addEventListener('click', () => { $('sSym').value = s; loadUnderlying(s, { skew: true, dir: r.skew > 0 ? 1 : -1, exp: r.exp, lo: r.lo, hi: r.hi }); });
        return c;
      })));
    }).filter(Boolean));
    orderBadges();
  }
  $('sSkewL').addEventListener('toggle', () => { if ($('sSkewL').open) fillSkew(); });
  // ---- Put/call tail odds: the same symbols and expiration as the premium skew list, by the market's odds of a move
  // down against a move up of the same size. The price curve of the out-of-the-money puts below the price, and that
  // of the calls above it, are each fitted (least squares, the log of the mid as a parabola in the strike) through up
  // to 15 strikes with a usable quote spread evenly out to the reading point; a price curve's slope at a strike is the
  // discounted chance of finishing beyond it (Breeden-Litzenberger). Both are read at TAIL_Z standard deviations (the
  // at-the-money implied volatility over the time left) in log terms, the same percentage move either way, or as far as
  // both fits reach: near the price a put skew shows as *more* weight just above it, so the tails are where it reads
  // the intuitive way. A chip loads the debit vertical the way the higher odds point: it buys the strike nearest the
  // price and sells the listed strike nearest the reading point.
  const TAIL_N = 15, TAIL_MIN = 5, TAIL_Z = 2;
  let tailRun = 0, tailFor = null, tailReads = {};
  // least-squares parabola through points [x, y]: [a, b, c] of a + b x + c x²
  function fit2(pts) {
    const S = Array(5).fill(0), T = Array(3).fill(0);
    for (const [x, y] of pts) { let p = 1; for (let i = 0; i < 5; i++) { S[i] += p; if (i < 3) T[i] += p * y; p *= x; } }
    const m = [[S[0], S[1], S[2], T[0]], [S[1], S[2], S[3], T[1]], [S[2], S[3], S[4], T[2]]];
    for (let i = 0; i < 3; i++) {
      let r = i; for (let j = i + 1; j < 3; j++) if (Math.abs(m[j][i]) > Math.abs(m[r][i])) r = j;
      [m[i], m[r]] = [m[r], m[i]];
      if (!m[i][i]) return null;
      for (let j = 0; j < 3; j++) if (j !== i) { const f = m[j][i] / m[i][i]; for (let k = i; k < 4; k++) m[j][k] -= f * m[i][k]; }
    }
    return [m[0][3] / m[0][0], m[1][3] / m[1][1], m[2][3] / m[2][2]];
  }
  /** One symbol's reading from one expiration's contracts `e` and chain snapshots `rows` with the stock at `spot`:
   *  { exp, z, down, up, kd, ku, puts: [lo, hi, n], calls: [lo, hi, n], lo, hi, dir }, null when either side has too few
   *  usable quotes. A usable quote: a bid and an ask no wider than half its mid (or 5 cents). */
  function tailOf(e, rows, spot, exp) {
    const t = Math.max(yearsTo(exp), 1 / 252);
    const mid = (right, k) => {
      const q = rows[e[right].get(k)]?.latestQuote, b = +q?.bp, a = +q?.ap;
      return b > 0 && a >= b && a - b <= Math.max(0.5 * (a + b) / 2, 0.05) ? (a + b) / 2 : null;
    };
    const ivOf = (right, k) => { const v = +rows[e[right].get(k)]?.impliedVolatility; return v > 0 ? v : null; };
    const ks = [...new Set([...e.C.keys(), ...e.P.keys()])].sort((a, b) => a - b);
    if (!ks.length || !(t > 0)) return null;
    const ak = nearest(ks, spot);
    const civ = e.C.has(ak) ? ivOf('C', ak) : null, piv = e.P.has(ak) ? ivOf('P', ak) : null;
    const atm = civ && piv ? (civ + piv) / 2 : civ || piv;
    if (!atm) return null;
    const w = atm * Math.sqrt(t);      // 1σ in log terms
    // up to TAIL_N usable strikes on a side, spread evenly from the price out to a little past the reading point
    const pts = (right) => {
      const edge = spot * Math.exp((right === 'P' ? -1 : 1) * 1.2 * TAIL_Z * w);
      const all = [...e[right].keys()].filter((k) => (right === 'P' ? k < spot && k >= edge : k > spot && k <= edge))
        .sort((a, b) => Math.abs(a - spot) - Math.abs(b - spot)).map((k) => [k, mid(right, k)]).filter(([, m]) => m != null);
      if (all.length <= TAIL_N) return all;
      return Array.from({ length: TAIL_N }, (_, i) => all[Math.round(i * (all.length - 1) / (TAIL_N - 1))]);
    };
    const P = pts('P'), Cc = pts('C');
    if (P.length < TAIL_MIN || Cc.length < TAIL_MIN) return null;
    const fp = fit2(P.map(([k, m]) => [k, Math.log(m)])), fc = fit2(Cc.map(([k, m]) => [k, Math.log(m)]));
    if (!fp || !fc) return null;
    // the same log distance both ways: TAIL_Z σ, or as far as both fits reach
    const reach = Math.min(Math.log(spot / Math.min(...P.map((x) => x[0]))), Math.log(Math.max(...Cc.map((x) => x[0])) / spot));
    const d = Math.min(TAIL_Z * w, reach);
    if (!(d > 0)) return null;
    const kd = spot * Math.exp(-d), ku = spot * Math.exp(d);
    // the slope of exp(a + b k + c k²) is the price times b + 2 c k
    const val = (f, k) => Math.exp(f[0] + f[1] * k + f[2] * k * k), g = Math.exp(0.04 * t), clamp = (v) => Math.min(1, Math.max(0, v));
    const down = clamp(g * val(fp, kd) * (fp[1] + 2 * fp[2] * kd)), up = clamp(-g * val(fc, ku) * (fc[1] + 2 * fc[2] * ku));
    const dir = up > down ? 1 : -1, right = dir > 0 ? 'C' : 'P';
    if (!e[right].has(ak)) return null;
    const far = nearest([...e[right].keys()].filter((k) => (dir > 0 ? k > ak : k < ak)), dir > 0 ? ku : kd);
    if (far == null) return null;
    const span = (a) => [Math.min(...a.map((x) => x[0])), Math.max(...a.map((x) => x[0])), a.length];
    return { exp, z: d / w, down, up, kd, ku, puts: span(P), calls: span(Cc), dir, lo: dir > 0 ? ak : far, hi: dir > 0 ? far : ak };
  }
  function tailTxt(r) {
    const k = (x) => usd(x).replace('.00', ''), z = r.z.toFixed(1);
    const gap = Math.abs(r.up - r.down);
    return [`${expLabel(r.exp)}`,
      `fitted through ${r.puts[2]} put mids ${k(r.puts[0])}–${k(r.puts[1])} and ${r.calls[2]} call mids ${k(r.calls[0])}–${k(r.calls[1])}`,
      `odds of finishing below ${k(r.kd)} (−${z}σ): ${pctTxt(r.down)} · above ${k(r.ku)} (+${z}σ): ${pctTxt(r.up)}`,
      `${r.dir > 0 ? 'upside' : 'downside'} odds ${(100 * gap).toFixed(1)} points higher`,
      `click: ${r.dir > 0 ? 'bull call' : 'bear put'} spread, buy ${k(r.dir > 0 ? r.lo : r.hi)}, sell ${k(r.dir > 0 ? r.hi : r.lo)}`].join('\n');
  }
  function fillTail() { return screening(fillTail0); }
  async function fillTail0() {
    const syms = setupSyms();
    $('sTailL').hidden = !syms.length;
    if (!$('sTailL').open || !syms.length || !acct.api()) return;
    const run = ++tailRun;
    tailFor = setupsKey();
    const api = acct.api();
    if (!await pricingReady(await engineMod())) { $('sTailSt').textContent = 'The pricing core could not load.'; return; }
    const px = await api.latestPrices(syms).catch(() => ({}));
    if (run !== tailRun) return;
    const reads = {}, bad = [];
    for (let i = 0; i < syms.length; i++) {
      const s = syms[i];
      $('sTailSt').textContent = `Loading option quotes for ${syms.length} symbols (${i + 1} of ${syms.length})…`;
      try {
        const chain = await loadContracts(s);
        if (run !== tailRun) return;
        const exps = Object.keys(chain).sort().filter((e) => expClose(e) > Date.now());
        const exp = exps.find((e) => dteOf(e) >= SKEW_MIN_DAYS) || exps[exps.length - 1];
        const spot = px[s];
        if (!exp || !(spot > 0)) { bad.push(s); continue; }
        const rows = (await api.optionChain(s, exp)).rows;
        if (run !== tailRun) return;
        const r = tailOf(chain[exp], rows, spot, exp);
        if (r) reads[s] = r; else bad.push(s);
      } catch (e) {
        if (run !== tailRun) return;
        bad.push(s);
      }
      tailReads = reads;
      renderTail();
    }
    tailReads = reads;
    renderTail();
    $('sTailSt').textContent = bad.length ? `No odds for ${bad.join(', ')}: no price, or fewer than ${TAIL_MIN} out-of-the-money puts or calls with a usable quote` : '';
  }
  // the list: each symbol under the side with the higher odds, largest gap first
  function renderTail() {
    const rows = Object.entries(tailReads);
    const groups = [
      ['Upside odds higher (bullish)', 'The call prices imply a better chance of finishing the same distance above the price than the put prices imply below it. A chip loads a bull call spread', (r) => r.dir > 0],
      ['Downside odds higher (bearish)', 'The put prices imply a better chance of finishing the same distance below the price than the call prices imply above it. A chip loads a bear put spread', (r) => r.dir < 0],
    ];
    $('sTail').replaceChildren(...groups.map(([name, tip, test]) => {
      const list = rows.filter(([, r]) => test(r)).sort((a, b) => (Math.abs(b[1].up - b[1].down) - Math.abs(a[1].up - a[1].down)) || (a[0] < b[0] ? -1 : 1));
      if (!list.length) return null;
      const n = el('span', { class: 'sgname', text: name });
      n.title = tip;
      return el('div', { class: 'sheld' }, n, el('span', {}, ...list.map(([s, r]) => {
        const c = el('button', { type: 'button', class: 'chip small', text: s });
        chartChip(c, s, tailTxt(r).split('\n'), vertLegs(r.dir, r));
        c.setAttribute('aria-pressed', String(s === st.und));
        c.addEventListener('click', () => { $('sSym').value = s; loadUnderlying(s, { skew: true, dir: r.dir, exp: r.exp, lo: r.lo, hi: r.hi }); });
        return c;
      })));
    }).filter(Boolean));
    orderBadges();
  }
  $('sTailL').addEventListener('toggle', () => { if ($('sTailL').open) fillTail(); });
  // the Factors line once the engine has read the loaded symbol
  kf.onPace = (u) => { if (u === st.und && factorK()) renderBands(); };
  // the Held row's symbols: those held, and those with open orders to open a position (counts: how many orders)
  async function heldOf() {
    const counts = {};
    for (const o of openingOrders()) if (o.status !== 'pending_cancel') counts[o.und] = (counts[o.und] || 0) + 1;
    return { held: [...new Set([...(await heldUnderlyings()), ...Object.keys(counts)])].sort(), counts };
  }
  // the other lists' chips (most active, extended-hours and index, setups, breaking from their group, premium skew, tail odds) get the Held row's open order badge too
  let orderN = {};
  function orderBadges() {
    for (const id of ['sActive', 'sExt', 'sSetups', 'sFact', 'sSkew', 'sTail']) {
      for (const c of $(id).querySelectorAll('button.chip')) {
        c.querySelector('.sbadge[data-ord]')?.remove();
        const s = c.firstChild.textContent, n = orderN[s];
        if (n) c.append(el('span', { class: 'sbadge', 'data-ord': '', text: String(n) }));
      }
    }
  }
  // the symbols of the open orders the Held row leaves out (stock orders, closing orders), without those in `held`
  async function otherOrderSyms(held) {
    const skip = new Set(held), opt = new Set(), stk = new Set();
    for (const o of (acct.orders?.() || [])) {
      for (const l of (o?.legs?.length ? o.legs : [o])) {
        const sym = l?.symbol || '', m = OCC.exec(sym);
        if (m) opt.add(undOf(m[1])); else if (TICKER.test(sym)) stk.add(sym);
      }
    }
    const stocks = [...stk].filter((x) => !opt.has(x) && !skip.has(x));
    const ok = await Promise.all(stocks.map(tradesOptions));
    return [...new Set([...[...opt].filter((x) => !skip.has(x)), ...stocks.filter((_, i) => ok[i])])].sort();
  }
  async function fillSymbols() {
    const { held, counts } = await heldOf();
    orderSyms = await otherOrderSyms(held);
    orderN = counts;
    orderBadges();
    const posN = {};
    if (st.showPos) for (const u of held) { const n = positionGroups(u).length; if (n) posN[u] = n; }
    $('sHeld').replaceChildren(...held.map((s) => {
      const b = el('button', { type: 'button', class: 'chip small', text: s });
      const tip = [];
      if (posN[s]) { b.append(el('span', { class: 'sbadge pos', text: String(posN[s]) })); tip.push(`${posN[s]} open option position${posN[s] > 1 ? 's' : ''}`); }
      if (counts[s]) b.append(el('span', { class: 'sbadge', text: String(counts[s]) }));    // its count is the tooltip's open order line (chipLines)
      chartChip(b, s, tip.length ? [tip.join(', ')] : []);
      b.setAttribute('aria-pressed', String(s === st.und));
      b.addEventListener('click', () => { $('sSym').value = s; loadUnderlying(s); });
      return b;
    }));
    $('sHeldL').hidden = !held.length;
    heldSyms = held;
    fillActive(held);
    // the order being edited is gone (filled, cancelled or replaced): stop editing it
    if (st.order && !openingOrders().some((o) => o.id === st.order.id)) stopEditing();
    if (st.posx && !positionGroups(st.posx.und).some((x) => x.key === st.posx.key)) stopEditing();
    renderOrders(); renderPositions();
    return held;
  }

  // ------------------------------------------------------------------ open orders
  // Working limit orders whose every leg opens an option position (closing orders are left out), parsed.
  function openingOrders() {
    const out = [];
    for (const o of (acct.orders?.() || [])) {
      if (!o || o.type !== 'limit' || o.limit_price == null) continue;
      const raw = o.legs?.length ? o.legs : [o];
      const legs = [];
      for (const l of raw) {
        const m = OCC.exec(l?.symbol || '');
        if (!m || !/_to_open$/.test(l.position_intent || '')) { legs.length = 0; break; }
        const d = m[2];
        legs.push({ symbol: l.symbol, und: undOf(m[1]), exp: `20${d.slice(0, 2)}-${d.slice(2, 4)}-${d.slice(4, 6)}`, t: m[3], strike: +m[4] / 1000,
          r: (l.side === 'sell' ? -1 : 1) * (o.legs?.length ? (+l.ratio_qty || 1) : 1) });
      }
      if (!legs.length || legs.some((l) => l.und !== legs[0].und)) continue;
      const lim = +o.limit_price;
      // the order's price as the explorer shows a net: per spread, debit positive
      const net = o.order_class === 'mleg' ? lim : (o.side === 'sell' ? -lim : lim);
      out.push({ id: o.id, o, und: legs[0].und, legs, qty: +o.qty, net, exps: [...new Set(legs.map((l) => l.exp))],
        tif: (o.time_in_force || '').toUpperCase(), status: o.status });
    }
    return out;
  }
  const legTxt = (legs) => legs.map((l) => `${l.r > 0 ? 'buy' : 'sell'} ${Math.abs(l.r) > 1 ? Math.abs(l.r) + '× ' : ''}${l.strike}${l.t}`).join(', ');
  let ordQuoteSeq = 0;
  function renderOrders(fetchQuotes = true) {
    // the scanner's Conflicts column follows your orders and positions (no new scan)
    if (sc.rows.length && mineKey() !== sc.mineKey) renderScan();
    const mine = st.und ? openingOrders().filter((x) => x.und === st.und) : [];
    $('sOrders').hidden = !mine.length;
    $('sOrdList').replaceChildren(...mine.map((x) => {
      // the order's limit against the market now (from the latest quotes of its contracts)
      let mid = 0, nat = 0;
      for (const l of x.legs) {
        const q = st.quotes[l.symbol];
        if (!q || q.bid == null || q.ask == null || mid === null) { mid = nat = null; continue; }
        mid += l.r * (q.bid + q.ask) / 2; nat += l.r * (l.r > 0 ? q.ask : q.bid);
      }
      const exp = x.exps.length === 1 ? expLabel(x.exps[0]) : x.exps.map(expLabel).join(' / ');
      const mkt = mid === null ? 'no quote now' : `now mid ${dcTxt(mid)} · natural ${dcTxt(nat)}`;
      // an order whose cancel Alpaca holds until the open: marked, and only Load is offered (it can't be changed)
      const pend = x.status === 'pending_cancel';
      const pendBadge = pend ? el('span', { class: 'xbadge dn', title: 'Alpaca holds the cancel until the market opens; this order can\'t fill meanwhile', text: 'cancel pending' }) : null;
      const li = el('li', {}, el('div', { class: 'soline' }, el('b', { text: `${legTxt(x.legs)} · ${exp} · ×${x.qty}` }, ...[dteBadge(soonest(x.exps)), pendBadge].filter(Boolean).map((b) => (b.style.marginLeft = '6px', b))),
        el('span', { class: 'muted', text: `limit ${dcTxt(x.net)} ${x.tif}${pend ? ' · cancelled at the open' : ''} · ${mkt}` })));
      const editing = st.order?.id === x.id;
      li.classList.toggle('on', editing);
      if (x.exps.length > 1) li.append(el('span', { class: 'muted', text: '(several expirations: change it on the Orders tab)' }));
      else {
        // Load: a copy in the builder (Place order makes a new order); Edit: change this order itself
        const ld = el('button', { type: 'button', text: 'Load', title: 'Copy this order into the builder; Place order makes a new order' });
        ld.addEventListener('click', () => loadOrder(x, false));
        const ed = el('button', { type: 'button', text: editing ? 'Editing' : 'Edit', title: 'Change or replace this order' });
        ed.disabled = editing;
        ed.addEventListener('click', () => loadOrder(x, true));
        // Cancel: the change-order popup, opened at its cancel confirmation (as on the Orders tab)
        const one = x.legs.length === 1;
        const kl = el('button', { type: 'button', text: 'Cancel', title: 'Cancel this order at Alpaca' });
        kl.addEventListener('click', () => acct.edit(x.id, { kill: true, ...(mid === null ? {} : { mid: one ? Math.abs(mid) : mid, natural: one ? Math.abs(nat) : nat }) }));
        if (pend) li.append(ld); else li.append(ld, ed, kl);
      }
      return li;
    }));
    if (fetchQuotes && mine.length) {
      const seq = ++ordQuoteSeq;
      const syms = [...new Set(mine.flatMap((x) => x.legs.map((l) => l.symbol)))];
      loadLatest(syms).then(() => { if (seq === ordQuoteSeq) renderOrders(false); }, () => {});
    }
  }
  // ------------------------------------------------------------------ open positions
  // Option positions in `und`, one group per order that opened them (ratios reduced, quantity = their common
  // factor), from the report's lots; contracts no opening order accounts for, one group per expiration. Shares
  // join a group when they back it as a covered call, protective put or collar.
  function positionGroups(und) {
    const held = new Map();
    let shares = null;
    for (const p of acct.positions() || []) {
      const m = OCC.exec(p.symbol || ''), qty = +p.qty;
      if (!Number.isFinite(qty) || !qty) continue;
      if (!m) { if (p.symbol === und) shares = p; continue; }
      if (undOf(m[1]) !== und) continue;
      const d = m[2];
      held.set(p.symbol, { p, left: qty, exp: `20${d.slice(0, 2)}-${d.slice(2, 4)}-${d.slice(4, 6)}`, t: m[3], strike: +m[4] / 1000 });
    }
    // a leg of `n` contracts of a held position: its share of the position's value, at `basis` (its own cost)
    const leg = (sym, n, basis) => {
      const h = held.get(sym), q = +h.p.qty, value = +h.p.market_value * n / q;
      return { symbol: sym, exp: h.exp, t: h.t, strike: h.strike, n, cost: basis / (n * 100), basis, value, upl: value - basis };
    };
    const raw = [];
    for (const g of (acct.openGroups?.() || [])) {
      if (g?.und !== und) continue;
      const legs = [];
      for (const l of g.legs || []) {
        const h = held.get(l.symbol), n = +l.qty;
        // only what Alpaca still shows as held, the same way round
        if (!h || !n || Math.sign(n) !== Math.sign(h.left)) continue;
        const take = Math.sign(n) * Math.min(Math.abs(n), Math.abs(h.left));
        h.left -= take;
        legs.push(leg(l.symbol, take, (+l.cost || 0) * take / n));
      }
      if (legs.length) raw.push({ key: `${und}:o${g.id}`, legs });
    }
    // what's left: one group per expiration, at Alpaca's average cost
    const byExp = new Map();
    for (const [sym, h] of held) {
      if (Math.abs(h.left) < 1e-9) continue;
      if (!byExp.has(h.exp)) byExp.set(h.exp, []);
      byExp.get(h.exp).push(leg(sym, h.left, +h.p.cost_basis * h.left / +h.p.qty));
    }
    for (const [exp, legs] of [...byExp].sort()) raw.push({ key: `${und}:${exp}`, legs });
    const out = [];
    let sharesLeft = shares ? +shares.qty : 0;
    for (const { key, legs: rl } of raw) {
      const g = rl.reduce((a, l) => gcd(a, Math.round(Math.abs(l.n))), 0) || 1;
      const legs = rl.map((l) => ({ ...l, r: Math.round(l.n / g) })).sort((a, b) => a.exp.localeCompare(b.exp) || a.strike - b.strike || a.t.localeCompare(b.t));
      const exps = [...new Set(legs.map((l) => l.exp))].sort();
      const x = { key, und, exp: exps[0], exps, legs, qty: g,
        basis: legs.reduce((a, l) => a + l.basis, 0), value: legs.reduce((a, l) => a + l.value, 0), upl: legs.reduce((a, l) => a + l.upl, 0) };
      // shares backing it: short calls only, long puts only, or one of each with equal size
      const sc = legs.filter((l) => l.t === 'C' && l.r < 0), lp = legs.filter((l) => l.t === 'P' && l.r > 0);
      const backed = legs.length === 1 ? Math.abs(legs[0].r) === 1 && (sc.length || lp.length)
        : legs.length === 2 && sc.length === 1 && lp.length === 1 && sc[0].r === -1 && lp[0].r === 1;
      if (shares && backed && sharesLeft >= g * 100) {
        sharesLeft -= g * 100;
        x.stock = { qty: g * 100, cost: +shares.avg_entry_price };
        x.legs = [{ t: 'S', r: 1, symbol: und, strike: null }, ...legs];
        x.basis += x.stock.qty * x.stock.cost;
        x.value += x.stock.qty * (+shares.current_price || 0);
        x.upl += x.stock.qty * ((+shares.current_price || 0) - x.stock.cost);
      }
      x.net = legs.reduce((a, l) => a + l.r * l.cost, 0);      // options' cost per unit, debit positive
      out.push(x);
    }
    return out;
  }
  const legTxtP = (legs) => legs.map((l) => (l.t === 'S' ? `${100 * l.r}× shares` : `${l.r > 0 ? '+' : '−'}${Math.abs(l.r) > 1 ? Math.abs(l.r) + '×' : ''}${l.strike}${l.t}`)).join(' ');
  const expsTxt = (x) => x.exps.map(expLabel).join(' / ');
  let posQuoteSeq = 0;
  function renderPositions(fetchQuotes = true) {
    const groups = st.showPos && st.und ? positionGroups(st.und) : [];
    $('sPos').hidden = !groups.length;
    $('sPosList').replaceChildren(...groups.map((x) => {
      // closing it now: sell what's long at the bid, buy back what's short at the ask (natural), or at the entry
      // price (entryPx: the mid or the model value, as the header's Pricing says), which also values it
      const opt = x.legs.filter((l) => l.t !== 'S');
      let mid = 0, nat = 0, ent = 0, legsVal = 0, nModel = 0;
      for (const l of opt) {
        const q = st.quotes[l.symbol];
        if (!q || q.bid == null || q.ask == null || mid === null) { mid = nat = ent = legsVal = null; continue; }
        const e = entryPx(q, st.closed);
        if (useModel(st.closed) && modelPx(q)) nModel++;
        mid -= l.r * (q.bid + q.ask) / 2; nat -= l.r * (l.r > 0 ? q.bid : q.ask);
        legsVal += l.n * e * 100;
      }
      // the entry price of closing it: the legs' added up (netPx)
      if (ent !== null && mid !== null) ent = netPx(opt.map((l) => [-l.r, st.quotes[l.symbol]]), st.closed).entry;
      else ent = null;
      x.close = { mid, nat, ent, value: legsVal };
      const entName = !nModel ? 'mid' : nModel === opt.length ? 'model' : 'model/mid';
      const m = matchStrategy(x.legs);
      const name = m ? (m.pick.id === 'custom' ? 'Custom' : nameOf(m.pick, m.side)) : 'Custom';
      // valued at the entry prices once every leg is quoted (Alpaca's marks until then)
      const optBroker = opt.reduce((a, l) => a + l.value, 0);
      const value = legsVal === null || !opt.length ? x.value : x.value - optBroker + legsVal;
      const upl = Number.isFinite(x.upl) ? x.upl + (value - x.value) : null;
      const li = el('li', {}, el('div', { class: 'soline' },
        el('b', { text: `${name} · ${legTxtP(x.legs)} · ${expsTxt(x)} · ×${x.qty}` }, ...[dteBadge(soonest(x.exps))].filter(Boolean).map((b) => (b.style.marginLeft = '6px', b))),
        el('span', { class: 'muted' }, `cost ${usd(x.basis, 0)} · value ${usd(value, 0)} · `,
          el('span', { class: upl === null ? '' : upl >= 0 ? 'gain' : 'loss', text: `P/L ${upl === null ? '–' : (upl >= 0 ? '+' : '') + usd(upl, 0)}` }),
          ` · close now: ${entName} ${dcTxt(ent)}, natural ${dcTxt(nat)}${x.stock ? ' (options only)' : ''}`)));
      const can = opt.length >= 1 && opt.length <= 4, one = x.exps.length === 1;
      const b = (text, title, fn, ok = can) => { const e = el('button', { type: 'button', text, title }); e.disabled = !ok; e.addEventListener('click', fn); return e; };
      li.append(b('Load', 'Show this position in the builder, at its cost', () => loadPosition(x, 'pos'), can && one),
        b('Close…', 'Close the option legs (the existing closing-order popup)', () => closePosition(x)),
        b('Roll…', 'Close it and open the strategy you set up in the builder, in one order', () => loadPosition(x, 'roll'), can && one));
      li.classList.toggle('on', st.posx?.key === x.key);
      if (!can) li.append(el('span', { class: 'muted', text: '(more than 4 option legs: use the Options tab)' }));
      else if (!one) li.append(el('span', { class: 'muted', text: '(several expirations: use the Options tab)' }));
      return li;
    }));
    if (fetchQuotes && groups.length) {
      const seq = ++posQuoteSeq;
      const syms = [...new Set(groups.flatMap((x) => x.legs.filter((l) => l.t !== 'S').map((l) => l.symbol)))];
      loadLatest(syms).then(() => { if (seq === posQuoteSeq) renderPositions(false); }, () => {});
    }
  }
  function closePosition(x) {
    const opt = x.legs.filter((l) => l.t !== 'S');
    const single = opt.length === 1;
    const per = (v) => (v === null ? null : v / (single ? Math.abs(opt[0].r) : 1));
    const mid = per(x.close?.mid ?? null), nat = per(x.close?.nat ?? null), ent = per(x.close?.ent ?? null);
    const basis = opt.reduce((a, l) => a + l.basis, 0);
    // valued at the entry prices (the header's Pricing) when every leg is quoted, else at Alpaca's marks
    const value = x.close?.value ?? opt.reduce((a, l) => a + l.value, 0);
    const extra = {};
    if (mid !== null) { extra.mid = single ? Math.abs(mid) : mid; extra.natural = single ? Math.abs(nat) : nat; extra.prefill = Math.round((single ? Math.abs(ent) : ent) * 100) / 100; }
    acct.close(opt.map((l) => ({ symbol: l.symbol, qty: l.n })), basis, value,
      `${x.und} close · ${legTxtP(opt)} · ${expsTxt(x)}${x.stock ? ' (the shares stay)' : ''}`, extra);
  }

  // which named strategy (and side) an order's legs are, if any: a leg-for-leg match of type and ratio whose
  // strikes keep that strategy's shape
  function perms(n) {
    if (n <= 1) return [[0].slice(0, n)];
    const out = [];
    for (const p of perms(n - 1)) for (let i = 0; i < n; i++) out.push([...p.slice(0, i), n - 1, ...p.slice(i)]);
    return out;
  }
  function matchStrategy(legs) {
    for (const s0 of STRATEGIES) {
      if (s0.legs.length !== legs.length) continue;
      for (const side of [s0.side, s0.side === 'buy' ? 'sell' : 'buy']) {
        const sign = side === 'buy' ? 1 : -1;
        for (const p of perms(legs.length)) {
          const at = s0.legs.map((l, i) => legs[p[i]]);
          if (!s0.legs.every((l, i) => l.t === at[i].t && l.q * sign === at[i].r)) continue;
          let ok = true;
          for (let i = 0; i < at.length && ok; i++) for (let j = 0; j < at.length; j++) {
            const a = s0.legs[i], b = s0.legs[j];
            if (a.t === 'S' || b.t === 'S') continue;
            if ((a.k < b.k && !(at[i].strike < at[j].strike)) || (a.k === b.k && at[i].strike !== at[j].strike)) { ok = false; break; }
          }
          if (ok) return { pick: s0, side, strikes: at.map((l) => l.strike) };
        }
      }
    }
    if (legs.some((l) => l.t === 'S')) return null;
    // custom: the order's own legs (offsets = strike rank), loaded as they are
    const ks = [...new Set(legs.map((l) => l.strike))].sort((a, b) => a - b);
    const mid = (ks.length - 1) / 2;
    const pick = { id: 'custom', group: '', names: ['Custom strategy', 'Custom strategy'], side: 'buy',
      legs: legs.map((l) => ({ t: l.t, k: ks.indexOf(l.strike) - mid, q: l.r })), fixed: legs.map((l) => l.strike) };
    return { pick, side: 'buy', strikes: pick.fixed };
  }
  const loadPosition = (x, mode) => loadOrder(x, mode);
  async function loadOrder(x, mode) {
    const edit = mode === true || mode === 'edit';
    const exp = x.exps[0];
    if (!st.chain?.[exp]) { status(`Alpaca no longer lists these contracts (${expLabel(exp)}).`, true); return; }
    if (exp !== st.exp) {
      const seq = ++st.loading;
      status(`Loading ${st.und} quotes for ${expLabel(exp)}…`);
      try {
        const q = await loadQuotes(st.und, exp);
        if (st.implied) st.spot = impliedSpot(st.chain[exp], q, exp) || st.spot;
        st.quotes = await withModel(exp, q);
      } catch (e) { if (seq === st.loading) status(`Could not load quotes: ${e.message || e}`, true); return; }
      if (seq !== st.loading) return;
      st.exp = exp; $('sExp').value = exp;
      status(`${st.und} ${priceTxt()} · quotes for ${expLabel(exp)} as of ${quoteTime()}${regimeTxt(st.und)}`);
    }
    const m = matchStrategy(x.legs);
    if (!m) { status('This position mixes shares with options in a way the builder can\'t show.', true); return; }
    st.pick = m.pick; st.side = m.side;
    if (m.pick.id !== 'custom') store.set(PICK_KEY, m.pick.id);
    // order ratios are per spread; the builder's legs carry the strategy's own ratios
    build(true);
    st.legs.forEach((l, i) => { if (l.t !== 'S') l.strike = m.strikes[i]; });
    st.qty = x.legs.length === 1 ? x.qty : x.qty;
    $('sQty').value = st.qty;
    st.order = edit ? { id: x.id, x } : null;
    st.posx = mode === 'pos' || mode === 'roll' ? x : null;
    st.mode = edit ? 'edit' : mode === 'pos' || mode === 'roll' ? mode : null;
    st.stockCost = x.stock ? x.stock.cost : null;
    renderLegs();
    st.sig = legSig(); st.hist = [];
    // an order at its limit; a position at its cost (a roll starts from the mid of the new strategy)
    st.limit = mode === 'roll' ? null : mode === 'pos' ? x.net : x.net * unitOf();
    st.limitAuto = null;
    st.limitName = mode === 'pos' ? 'your cost' : null;
    // a roll: the position's quotes as they are now (its model values are lost once another expiration loads), and the
    // builder moves on to the next expiration at the same strikes
    st.rollQ = mode === 'roll' ? Object.fromEntries(x.legs.filter((l) => l.t !== 'S').map((l) => [l.symbol, { ...st.quotes[l.symbol] }])) : null;
    editingBanner();
    renderOrders(false); renderPositions(false);
    update();
    // the builder is far below the positions list: Roll… brings it into view, where the roll is set up
    if (mode === 'roll') $('sEditing').scrollIntoView({ block: 'center' });
    const exps = [...$('sExp').options].map((o) => o.value), next = exps[exps.indexOf(exp) + 1];
    if (mode === 'roll' && exps.includes(exp) && next) { st.exp = next; $('sExp').value = next; await loadExp(false); }
  }
  function editingBanner() {
    const x = st.order?.x, p = st.posx;
    $('sEditing').hidden = !st.mode;
    $('sOrder').textContent = st.mode === 'edit' ? 'Update order…' : st.mode === 'roll' ? 'Roll…' : 'Place order…';
    $('sEditStop').textContent = st.mode === 'roll' ? 'Cancel roll' : st.mode === 'pos' ? 'Close this view' : 'Stop editing';
    $('sEditing').firstChild.textContent = st.mode === 'edit' ? `Editing your open order: ${legTxt(x.legs)} · ×${x.qty} at ${dcTxt(x.net)} ${x.tif}.`
      : st.mode === 'roll' ? `Rolling your position ${legTxtP(p.legs)} · ${expsTxt(p)} · ×${p.qty}: set up the new strategy below (expiration, strikes, strategy), then Roll… closes the old one and opens it in one order.`
      : st.mode === 'pos' ? `Your position ${legTxtP(p.legs)} · ${expsTxt(p)} · ×${p.qty}, shown at its cost. Place order… would add a new one like it.`
      : '';
  }
  function stopEditing() { st.order = null; st.posx = null; st.mode = null; st.stockCost = null; st.limitName = null; editingBanner(); renderOrders(false); renderPositions(false); }

  function status(t, err) { $('sStatus').textContent = t || ''; $('sStatus').classList.toggle('err', !!err); }

  // A setup chip's strategy (setups list): the setup on timeframe `tf` decides the strategy and side, the expiration
  // (the first at least a third of the MA's 72 bars and 4 trading sessions away) and, once the quotes are in, the strikes (setupStrikes)
  const SETUP_PICK = { trend: { 1: ['call-vert', 'buy'], '-1': ['put-vert', 'buy'] }, revert: { 1: ['call-vert', 'buy'], '-1': ['put-vert', 'buy'] },
    bounce: { 1: ['put-vert', 'sell'], '-1': ['call-vert', 'sell'] }, breakout: { 1: ['call-vert', 'buy'], '-1': ['put-vert', 'buy'] } };
  const SETUP_MIN_SESSIONS = 4;   // never nearer than this many trading sessions (as the scan's DTE), for theta
  function setupExp(exps, tf) {
    const perSession = tf.id === 'day' ? 1 : Math.ceil(390 / tf.min);
    const n = Math.max(Math.round(BB_N / 3 / perSession), SETUP_MIN_SESSIONS);
    const live = exps.filter((e) => expClose(e) > Date.now());
    return live.find((e) => (sessionsTo(e) ?? dteOf(e)) >= n) || live[live.length - 1] || exps[exps.length - 1];
  }
  // a move to a level (the MA, or a band with the trend): the price and the level tend to meet as both move, so the
  // target is 80% of the way from the price to the level when the level is flat or moving away, down to 60% as its
  // slope (the MA's; a band moves with it) over the expiration's bars (a third of 72) would cover the whole gap
  function moveTarget(b, level, spot = st.spot) {
    const gap = b.sd > 0 ? Math.abs(spot - level) / b.sd : 0;
    const toward = b.dMa * Math.sign(spot - level) * BB_N / 3;
    const f = 0.8 - 0.2 * (gap > 0 ? Math.min(1, Math.max(0, toward / gap)) : 0);
    return spot + f * (level - spot);
  }
  // the planned strikes for the builder's legs: each the nearest listed strike to its level (the price, the MA or a
  // band, 60 to 80% of the way: moveTarget); the bouncing setups sell just beyond the band and buy one default width further out; a rejected setup
  // ('breakout', the other way) buys from the price to 2σ beyond it. null when they don't fit.
  function setupStrikes(plan) {
    const b = bandsAll(st.und, st.spot)[plan.tf.id];
    if (!b || !st.spot) return null;
    const t = st.pick.legs[0].t, ks = strikesOf(t);
    if (ks.length < 2) return null;
    const lh = planStrikes(plan, b, st.spot, ks, () => width0(ks));
    return lh && legStrikes(st.pick, lh);
  }
  // the lower and higher strike of a setup's vertical (setupStrikes) among listed strikes `ks` with the stock at
  // `spot`, `width()` the default width (the bouncing setups'); null when they don't fit
  function planStrikes(plan, b, spot, ks, width) {
    const above = (x) => ks.find((k) => k > x), below = (x) => [...ks].reverse().find((k) => k < x);
    let lo, hi;     // the lower and higher strike
    if (plan.setup === 'bounce') {
      const w = width();
      if (plan.dir > 0) { hi = [...ks].reverse().find((k) => k <= b.lo); lo = hi == null ? null : (nearest(ks.filter((k) => k < hi), hi - w) ?? null); }
      else { lo = ks.find((k) => k >= b.hi); hi = lo == null ? null : (nearest(ks.filter((k) => k > lo), lo + w) ?? null); }
    } else {
      const tgt = plan.setup === 'breakout' ? spot + plan.dir * BB_K * b.sd : plan.setup === 'trend' ? moveTarget(b, plan.dir > 0 ? b.hi : b.lo, spot) : moveTarget(b, b.ma, spot);
      const at = nearest(ks, spot);
      let to = nearest(ks, tgt);
      if (plan.dir > 0 && !(to > at)) to = above(at);
      if (plan.dir < 0 && !(to < at)) to = below(at);
      [lo, hi] = plan.dir > 0 ? [at, to] : [to, at];
    }
    if (lo == null || hi == null) return null;
    return [lo, hi];
  }
  // a premium skew or tail odds chip's strikes, when both are still listed
  const skewStrikes = (plan) => (symOf(st.pick.legs[0].t, plan.lo) && symOf(st.pick.legs[0].t, plan.hi) ? legStrikes(st.pick, [plan.lo, plan.hi]) : null);
  // the verticals' legs' strikes from the lower and higher strike: offset 0 the lower strike for calls, the higher for puts
  const legStrikes = (pick, [lo, hi]) => pick.legs.map((l) => (l.t === 'C' ? (l.k === 0 ? lo : hi) : (l.k === 0 ? hi : lo)));
  // typed: the symbol came from the symbol box (it joins the setups list once loaded)
  async function loadUnderlying(sym, plan = null, typed = false) {
    const und = undOf(String(sym || '').trim().toUpperCase());     // a weekly root (VIXW) loads its index
    if (!TICKER.test(und)) { status('Enter a ticker, e.g. SPY.', true); return; }
    const seq = ++st.loading;
    status(`Loading ${und} option contracts…`);
    try {
      const [chain, spot] = await Promise.all([loadContracts(und), loadSpot(und)]);
      if (seq !== st.loading) return;
      const exps = Object.keys(chain).sort();
      if (!exps.length) { status(`Alpaca lists no option contracts for ${und}.`, true); return; }
      if (st.order && st.order.x.und !== und) stopEditing();
      st.und = und; st.chain = chain; st.spot = spot; st.quotes = {}; st.range = null; st.ready = null;
      st.implied = !(spot > 0);       // an index: its price comes from each expiration's quotes (impliedSpot)
      st.close = st.implied ? await indexClose(und) : null;
      if (seq !== st.loading) return;
      if (st.mb?.und !== und) st.mb = null;
      acct.want?.({ stocks: [und] });
      renderBands();
      loadRange(und).then((r) => { if (st.und === und && r) { st.range = r; if (st.ready?.startsWith(und + ' ')) draw(); } }).catch(() => {});
      sc.run++; sc.rows = []; sc.qcache = {}; sc.about = ''; renderScan(); $('scStatus').textContent = ''; $('scStop').hidden = true;
      $('scRun').disabled = false; $('scRun').textContent = `Scan ${und}`;
      // first expiration at least a week out that has quotes (Alpaca can list an expiration whose contracts have
      // none); the first one a week out when none of the next four has any, the nearest one when there is none a week out
      const later = exps.filter((e) => dteOf(e) >= 7);
      st.exp = later[0] || exps[0];
      if (!plan) {
        for (const e of later.slice(0, 4)) {     // a few at most: a feed with no quotes at all isn't downloaded whole
          const q = await loadQuotes(und, e).catch(() => null);
          if (seq !== st.loading) return;
          if (q && Object.values(q).some((x) => x.bid != null || x.ask != null)) { st.exp = e; break; }
        }
      }
      st.plan = null;
      if (plan?.skew && chain[plan.exp]) {
        // a premium skew or tail odds chip: the debit vertical the sentiment points to, on the expiration it was read from
        const id = plan.dir > 0 ? 'call-vert' : 'put-vert';
        st.pick = STRATEGIES.find((x) => x.id === id); st.side = 'buy'; store.set(PICK_KEY, id);
        st.exp = plan.exp;
        st.plan = { ...plan, und, exp: st.exp };
      } else if (plan && SETUP_PICK[plan.setup]) {
        const [id, side] = SETUP_PICK[plan.setup][plan.dir];
        st.pick = STRATEGIES.find((x) => x.id === id); st.side = side; store.set(PICK_KEY, id);
        st.exp = setupExp(exps, plan.tf);
        st.plan = { ...plan, und, exp: st.exp };
      }
      $('sExp').replaceChildren(...exps.map((e) => el('option', { value: e, text: expLabel(e) })));
      $('sExp').value = st.exp;
      $('sExp').disabled = false;
      if (typed) typedSyms.add(und);
      fillSymbols();
      await loadExp(true);
    } catch (e) {
      if (seq === st.loading) status(`Could not load ${und}: ${e.message || e}`, true);
    }
  }
  // quotes of one expiration with each contract's model value (see modelExp)
  async function withModel(exp, q) {
    let mb = null;
    try { st.closed = (await acct.api().clock())?.is_open === false; } catch (_) { /* unknown: keep what we had */ }
    try { mb = await loadMinuteBars(st.und); } catch (_) { /* no model values */ }
    if (st.implied && !mb?.bars?.length) mb = flatBars(q, st.spot);
    if (st.chain?.[exp] && st.spot) {
      await pricingReady(await engineMod());
      modelExp(st.chain[exp], q, st.spot, mb);
      await loadPaceBars(st.und);
      await kfExp(await engineMod(), st.chain[exp], q, st.spot, st.und, Date.now(), acct.api());
    }
    st.mb = mb;
    return q;
  }
  // The card is drawn as soon as the expiration's quotes are in; the model values follow (the limit moving with them
  // while nobody set it, as when the header's Model changes), then the MA and bands of any timeframe not already
  // loaded for the symbol (the setups list's bars are used as they are: the minute timer keeps them current)
  async function loadExp(reset) {
    const seq = ++st.loading;
    const und = st.und, exp = st.exp;
    status(`Loading ${und} quotes for ${expLabel(exp)}…`);
    const done = () => {
      const n = Object.values(st.quotes).filter((x) => x.bid != null || x.ask != null).length;
      status(`${und} ${priceTxt()} · ${n} contracts with quotes on ${expLabel(exp)} · quotes as of ${quoteTime()}${regimeTxt(und)}`);
    };
    try {
      // the default strikes are placed with the pricing core (yearsTo), so it is loaded before the card is built
      const [q] = await Promise.all([loadQuotes(und, exp), engineMod().then(pricingReady)]);
      if (seq !== st.loading) return;
      st.quotes = q;
      if (st.implied) st.spot = impliedSpot(st.chain[exp], q, exp) || st.spot;
      done();
      renderBands();
      build(reset);
      st.ready = `${und} ${exp}`;
      renderOrders(); renderPositions();
      await withModel(exp, q);
      if (seq !== st.loading || st.quotes !== q) return;
      done();
      const n = nets();
      if (st.limitAuto !== null && st.limitAuto !== undefined && st.limit === st.limitAuto && n.entry !== null) st.limit = st.limitAuto = n.entry;
      renderLegs(); update();
      if (st.showPos) renderPositions(false);
      const c = bbCl.get(und) || {};
      const missing = TIMEFRAMES.filter((t) => !(t.id === 'day' ? c.dayBars : c[t.id])).map((t) => t.id);
      if (missing.length) { await loadBands([und], missing); if (st.und === und) { renderBands(); draw(); } }
    } catch (e) {
      if (seq === st.loading) status(`Could not load quotes: ${e.message || e}`, true);
    }
  }
  function quoteTime() {
    const ts = Object.values(st.quotes).map((x) => Date.parse(x.t || '')).filter(Number.isFinite);
    if (!ts.length) return 'unknown';
    return new Date(Math.max(...ts)).toLocaleString([], { weekday: 'short', hour: 'numeric', minute: '2-digit' });
  }

  // ------------------------------------------------------------------ strategy on real contracts
  const strikesOf = (t) => [...(st.chain?.[st.exp]?.[t]?.keys() || [])].sort((a, b) => a - b);
  const symOf = (t, k) => st.chain?.[st.exp]?.[t]?.get(k) || null;
  const nearest = (arr, x) => arr.reduce((b, k) => (Math.abs(k - x) < Math.abs(b - x) ? k : b), arr[0]);
  function atmIv() {
    const ks = strikesOf('C');
    if (!ks.length || !st.spot) return null;
    const k = nearest(ks, st.spot);
    return st.quotes[symOf('C', k)]?.iv || st.quotes[symOf('P', k)]?.iv || null;
  }
  // default strikes, in dollars rather than strike steps (strike spacing is often irregular): each offset
  // aims at the price plus offset × about half an expected move (3% of the price without an IV); nearby
  // listed strikes are tried for every offset and the best-scoring set wins. The score wants mirrored legs
  // equidistant from the body (equal wings, a centered body), the body near the price, widths near the
  // target, and contracts with a live bid and ask. Offsets stay strictly in order; equal offsets share a
  // strike. null when no listed set keeps the shape.
  // the default strikes' width: about half an expected move (3% of the price without an IV), at least a strike step
  function width0(all, spot = st.spot || 0, iv = atmIv(), exp = st.exp) {
    const i0 = all.indexOf(nearest(all, spot));
    const step = all.length > 1 ? Math.abs(all[Math.min(i0 + 1, all.length - 1)] - all[Math.max(i0 - 1, 0)]) / (Math.min(i0 + 1, all.length - 1) - Math.max(i0 - 1, 0)) : 1;
    return Math.max(iv ? 0.5 * spot * iv * Math.sqrt(Math.max(yearsTo(exp), 1 / 252)) : 0.03 * spot, step);
  }
  function defaultStrikes() {
    const spot = st.spot || 0;
    const opt = st.pick.legs.filter((l) => l.t !== 'S');
    if (!opt.length) return st.pick.legs.map(() => null);
    const quoted = (t, k) => { const q = st.quotes[symOf(t, k)]; return !!q && q.bid != null && q.ask != null; };
    const typesAt = new Map();
    for (const l of opt) typesAt.set(l.k, [...new Set([...(typesAt.get(l.k) || []), l.t])]);
    const offs = [...typesAt.keys()].sort((a, b) => a - b);
    const all = [...new Set(opt.flatMap((l) => strikesOf(l.t)))].sort((a, b) => a - b);
    if (!all.length) return null;
    const w0 = width0(all);
    // candidates per offset: the listed strikes nearest its target (listed for every type at that offset)
    const cands = offs.map((k) => {
      const ok = all.filter((x) => typesAt.get(k).every((t) => symOf(t, x)));
      const tgt = spot + k * w0;
      return ok.sort((a, b) => Math.abs(a - tgt) - Math.abs(b - tgt)).slice(0, offs.length > 3 ? 5 : 7);
    });
    const has0 = offs.includes(0);
    let best = null, bestScore = Infinity;
    const pick = new Array(offs.length);
    const score = () => {
      const at = new Map(offs.map((k, i) => [k, pick[i]]));
      let pen = 0;
      for (const [k, x] of at) for (const t of typesAt.get(k)) if (!quoted(t, x)) pen += 100;
      // the body: the shared middle strike, or the midpoint that best centers the mirrored pairs
      const pairs = offs.filter((k) => k > 0 && at.has(-k));
      const c = has0 ? at.get(0) : pairs.length ? pairs.reduce((a, k) => a + (at.get(k) + at.get(-k)) / 2, 0) / pairs.length : spot;
      for (const k of pairs) pen += 10 * Math.abs((at.get(k) - c) - (c - at.get(-k))) / w0;
      pen += 2 * Math.abs(c - spot) / w0;
      // each offset near its target distance from the body
      for (const [k, x] of at) if (k) pen += Math.abs(Math.abs(x - c) - Math.abs(k) * w0) / w0;
      return pen;
    };
    const walk = (i) => {
      if (i === offs.length) { const sc0 = score(); if (sc0 < bestScore) { bestScore = sc0; best = [...pick]; } return; }
      for (const x of cands[i]) {
        if (i && !(x > pick[i - 1])) continue;
        pick[i] = x; walk(i + 1);
      }
    };
    walk(0);
    if (!best) return null;
    const at = new Map(offs.map((k, i) => [k, best[i]]));
    return st.pick.legs.map((l) => (l.t === 'S' ? null : at.get(l.k)));
  }
  // do the chosen strikes keep the strategy's shape? (a higher offset needs a higher strike; equal offsets share one)
  function shapeOk() {
    const legs = st.pick.legs.map((l, i) => ({ k: l.k, strike: st.legs[i]?.strike, t: l.t })).filter((l) => l.t !== 'S');
    for (const a of legs) for (const b of legs) {
      if (a.k < b.k && !(a.strike < b.strike)) return false;
      if (a.k === b.k && a.strike !== b.strike) return false;
    }
    return true;
  }
  function build(reset = true) {
    chipNames();
    $('sSideBuy').classList.toggle('on', st.side === 'buy');
    $('sSideSell').classList.toggle('on', st.side === 'sell');
    if (!st.chain) { st.noFit = false; renderLegs(); update(); return; }
    const sign = st.side === 'buy' ? 1 : -1;
    const planned = reset && st.plan?.und === st.und && st.plan.exp === st.exp ? (st.plan.skew ? skewStrikes(st.plan) : setupStrikes(st.plan)) : null;
    if (reset) st.plan = null;
    const ks = (st.pick.fixed && [...st.pick.fixed]) || planned || defaultStrikes() || st.pick.legs.map(() => null);
    st.noFit = ks.some((k, i) => k === null && st.pick.legs[i].t !== 'S');
    const old = st.legs;
    st.legs = st.pick.legs.map((l, i) => {
      const keep = !reset && old.length === st.pick.legs.length && old[i] && old[i].t === l.t ? old[i].strike : null;
      const strike = l.t === 'S' ? null : (keep != null && symOf(l.t, keep) ? keep : ks[i]);
      return { t: l.t, r: l.q * sign, strike };
    });
    renderLegs(); update();
  }
  function legQuote(l) {
    if (l.t === 'S') return { bid: st.spot, ask: st.spot, iv: null, sym: st.und };
    const sym = symOf(l.t, l.strike);
    const q = (sym && st.quotes[sym]) || {};
    return { bid: q.bid ?? null, ask: q.ask ?? null, iv: q.iv ?? null, eiv: q.iv ? null : (q.tiv || q.eiv || null), est: !q.iv && !q.tiv && !!q.eiv, eivLo: q.eivLo, eivHi: q.eivHi, sym, model: q.model ?? null, band: q.band ?? null, last: q.last ?? null };
  }
  const midOf = (q) => (q.bid != null && q.ask != null ? (q.bid + q.ask) / 2 : null);
  // net premium of the option legs per unit (per share; debit positive): at the mid, at the natural price
  // (pay the ask, take the bid), at the model value, and at the entry price (entryPx: the mid or the model
  // value, as the header's Pricing says)
  // (far: the other side of every leg, the best price the market shows)
  // `est`: a leg's missing bid or ask taken as its model value (for the charts, which then still draw; the figures,
  // the entry price and the order use the market's quotes alone)
  function nets(legs = st.legs, est = false) {
    let mid = 0, nat = 0, far = 0, band = new Map();
    const opt = [];
    for (const l of legs) {
      if (l.t === 'S') continue;
      const q0 = legQuote(l);
      opt.push([l.r, q0]);
      const q = est && q0.model > 0 ? { ...q0, bid: q0.bid ?? q0.model, ask: q0.ask ?? q0.model } : q0;
      const m = midOf(q), n = l.r > 0 ? q.ask : q.bid, f = l.r > 0 ? q.bid : q.ask;
      mid = mid === null || m === null ? null : mid + l.r * m;
      const ex = OCC.exec(q.sym || '')?.[2] ?? '';
      band = band === null || q.band == null ? null : band.set(ex, (band.get(ex) || 0) + l.r * q.band);
      nat = nat === null || n == null ? null : nat + l.r * n;
      far = far === null || f == null ? null : far + l.r * f;
    }
    // at the model value and the entry price: the legs' added up (netPx)
    const { model, entry } = netPx(opt, st.closed);
    // the model value's error band at Model: Kalman filter: the legs' bands with their signs within an expiration
    // (its contracts move together, a spread's legs largely offsetting), expirations as independent errors
    return { mid, nat, far, model, entry, band: model === null || band === null ? null : Math.hypot(...band.values()) };
  }
  // the strategy's price as an order is written: per spread (or per contract for one leg), as a positive
  // debit or credit
  const optLegsOf = () => st.legs.filter((l) => l.t !== 'S');
  function unitOf() {
    const legs = optLegsOf();
    return legs.length === 1 ? Math.abs(legs[0].r) : (legs.reduce((a, l) => gcd(a, Math.abs(l.r)), 0) || 1);
  }
  function dirOf(n) { const v = n.mid ?? n.nat; return v === null || v >= 0 ? 1 : -1; }   // 1 = debit, -1 = credit
  // the limit box shows a positive price labeled debit or credit: the limit's own side once it has one (an
  // open credit order being edited stays a credit while the market quotes a debit), else the market's side
  function limDir(n) { return st.limit !== null && Math.abs(st.limit) > 0.0049 ? Math.sign(st.limit) : dirOf(n); }
  const shown = (v, n) => (v === null ? null : limDir(n) * v / unitOf());
  const fromShown = (v, n) => limDir(n) * v * unitOf();
  const limitOf = (n) => (st.limit ?? n.entry);
  const legSig = () => [st.und, st.exp, ...st.legs.map((l) => `${l.t}${l.r}@${l.strike}`)].join('|');
  function sample(n) {
    const sig = legSig();
    if (sig !== st.sig) {
      st.sig = sig; st.hist = []; st.limit = null; st.limitName = null; st.limitAuto = null;
      st.limitSet = false;     // set once, at the first entry price for these legs; after that only you (or Pricing) change it
      if (st.mode === 'pos') { st.posx = null; st.mode = null; st.stockCost = null; editingBanner(); renderPositions(false); }
    }
    // a leg with no bid or ask has no entry price: the limit starts at the model value (and follows the entry price once there is one)
    const ent = n.entry ?? (st.chain ? n.model : null);
    if (!st.limitSet && st.limit === null && ent !== null) st.limit = st.limitAuto = ent;
    if (st.limit !== null) st.limitSet = true;
    if (n.mid === null || n.nat === null || n.far === null) return;
    const now = Date.now(), last = st.hist[st.hist.length - 1];
    if (last && now - last.t < 1000) { Object.assign(last, n); return; }
    st.hist.push({ t: now, mid: n.mid, nat: n.nat, far: n.far, model: n.model, band: n.band });
    while (st.hist.length > 240) st.hist.shift();   // an hour at one every 15 seconds
  }

  function renderLegs() {
    const h = $('sName'), name = nameOf(st.pick, st.side);
    // the symbol as the report's tabs show it (Alpaca link + TradingView chart icon), redrawn only when it changes
    // so a live update doesn't drop the icon's hover chart
    if (h.dataset.und !== (st.und || '') || h.lastChild?.nodeType !== 3) {
      h.replaceChildren(...(st.und ? [...tickerLinks(st.und), ' · '] : []), name);
      h.dataset.und = !st.und || h.querySelector('a.tk') ? st.und || '' : '';   // plain text: try the links again next time
    } else if (h.lastChild.textContent !== name) h.lastChild.textContent = name;
    stepButtons();
    if (!st.chain) { $('sLegs').replaceChildren(); return; }
    const rows = st.legs.map((l, i) => {
      const q = legQuote(l);
      const what = l.t === 'S' ? `${Math.abs(l.r) * 100} shares` : `${Math.abs(l.r)} ${l.t === 'C' ? 'call' : 'put'}${Math.abs(l.r) > 1 ? 's' : ''}`;
      const tr = el('tr', {}, el('td', { class: l.r > 0 ? 'buy' : 'sell', text: l.r > 0 ? 'Buy' : 'Sell' }), el('td', { text: what }), el('td'),
        el('td', { class: 'num', text: px(q.bid), 'data-v': q.bid ?? '' }), el('td', { class: 'num', text: px(q.ask), 'data-v': q.ask ?? '' }), q.iv || !q.eiv ? el('td', { class: 'num', text: q.iv ? (q.iv * 100).toFixed(1) + '%' : '–' })
          : q.est ? el('td', { class: 'num', title: q.eivLo === q.eivHi ? `Estimated from the ${q.eivLo} strike` : `Estimated from strikes ${q.eivLo}–${q.eivHi}`, text: (q.eiv * 100).toFixed(1) + '%*' })
          : el('td', { class: 'num', title: 'From its last trade', text: (q.eiv * 100).toFixed(1) + '%' }),
        el('td', { class: 'num', text: lastTxt(q.last) }));
      if (l.t === 'S') tr.children[2].textContent = '–';
      else {
        const sel = el('select', { 'aria-label': `Strike, leg ${i + 1}` });
        for (const k of strikesOf(l.t)) {
          const qq = st.quotes[symOf(l.t, k)];
          sel.append(el('option', { value: String(k), text: `${k}${qq && (qq.bid != null || qq.ask != null) ? '' : ' (no quote)'}` }));
        }
        sel.value = String(l.strike);
        sel.addEventListener('change', () => { l.strike = Number(sel.value); renderLegs(); update(); });
        tr.children[2].append(sel);
        if (q.bid == null || q.ask == null) tr.classList.add('noquote');
      }
      return tr;
    });
    // a strike dropdown that had the keyboard keeps it through the redraw, so the arrow keys go on stepping strikes
    const box = $('sLegs'), act = document.activeElement;
    const had = act?.tagName === 'SELECT' && box.contains(act) ? [...box.children].indexOf(act.closest('tr')) : -1;
    box.replaceChildren(...rows);
    if (had >= 0) rows[had]?.querySelector('select')?.focus({ preventScroll: true });
  }
  // a contract's last trade: price · when (weekday and time this week, else the date)
  function lastTxt(x) {
    const t = Date.parse(x?.t || '');
    if (!(x?.p > 0) || !Number.isFinite(t)) return '–';
    const d = new Date(t), when = Date.now() - t < 6 * 864e5
      ? d.toLocaleString([], { weekday: 'short', hour: 'numeric', minute: '2-digit' })
      : d.toLocaleDateString([], { month: 'short', day: 'numeric' });
    return `${x.p.toFixed(2)} · ${when}`;
  }
  // new quotes for the same legs: change the numbers in place (leaves an open strike dropdown alone),
  // green or red for a move up or down
  function refreshLegCells() {
    const rows = $('sLegs').children;
    st.legs.forEach((l, i) => {
      const tr = rows[i];
      if (!tr || l.t === 'S') return;
      const q = legQuote(l);
      [[3, q.bid], [4, q.ask]].forEach(([c, v]) => {
        const td = tr.children[c], was = Number(td.dataset.v);
        td.textContent = px(v);
        td.classList.toggle('up', v != null && Number.isFinite(was) && v > was);
        td.classList.toggle('down', v != null && Number.isFinite(was) && v < was);
        td.dataset.v = v ?? '';
      });
      tr.classList.toggle('noquote', q.bid == null || q.ask == null);
    });
  }

  // the open position in this underlying, for the overlay: every leg at its intrinsic value, at its cost
  function heldLegs() {
    const out = [];
    for (const p of acct.positions() || []) {
      const m = OCC.exec(p.symbol || '');
      const qty = +p.qty, cost = +p.avg_entry_price;
      if (!Number.isFinite(qty) || !qty || !Number.isFinite(cost)) continue;
      if (m && undOf(m[1]) === st.und) out.push({ t: m[3], q: qty, strike: +m[4] / 1000, cost });
      else if (!m && p.symbol === st.und) out.push({ t: 'S', q: qty / 100, cost });
    }
    return out;
  }

  // Rolling a position: what closing it brings in now (paid when negative), in dollars, at the mid, the natural price or
  // the model value (the mid without one); its quotes as loaded, else as they were when Roll… was pressed
  function rollClose(kind) {
    let v = 0;
    for (const l of st.posx.legs) {
      if (l.t === 'S') continue;
      const now = st.quotes[l.symbol] || {}, q = { ...(st.rollQ?.[l.symbol] || {}) };
      if (now.ask != null) Object.assign(q, { bid: now.bid, ask: now.ask });
      if (q.ask == null) return null;
      if (q.bid == null) q.bid = 0;          // no bid (a contract about to expire worthless): it sells for nothing
      const p = kind === 'natural' ? (l.n > 0 ? q.bid : q.ask) : kind === 'model' ? modelPx(q) || (q.bid + q.ask) / 2 : (q.bid + q.ask) / 2;
      v += l.n * p * 100;
    }
    return v;
  }
  // the roll's rows, one value per price column (`cols`, update's): closing the old position now (your limit's column
  // closes it at the mid, as the roll order is priced), its P/L against its cost, the roll's net cash, and the new
  // position's chance of profit and expected P/L at expiration (the scan's figures, see oddsBase)
  function rollRows(cols) {
    const old = st.posx.legs.filter((l) => l.t !== 'S'), basis = old.reduce((a, l) => a + l.basis, 0);
    const kindOf = (x) => (x.name === 'natural' || x.name === 'model' ? x.name : 'mid');
    const signed = (v) => (v === null ? '–' : (v >= 0 ? '+' : '') + usd(v, 0));
    const base = oddsBase(st.exp, st.quotes, st.spot, st.closed);
    const legs = st.legs.filter((l) => l.t !== 'S').map((l) => ({ t: l.t, q: l.r, strike: l.strike, cost: 0 }));
    const odds = (net) => {
      if (!base || net === null || !legs.length) return null;
      const a = analyze(legs, -net * 100), { edges, win } = profitZones(legs, net, a);
      return { pop: popOn(edges, win, base.cdf), ev: (legs.reduce((t, l) => t + l.q * base.ev0(l.t, l.strike), 0) - net) * 100 * st.qty };
    };
    const close = cols.map((x) => (x.pos ? null : rollClose(kindOf(x))));
    const od = cols.map((x) => (x.pos ? null : odds(x.net)));
    return [
      ['Close now', close.map((v, i) => (cols[i].pos ? '' : signed(v)))],
      ['Close now P/L', close.map((v, i) => (cols[i].pos ? '' : signed(v === null ? null : v - basis)))],
      ['Roll net', close.map((v, i) => (cols[i].pos ? '' : signed(v === null || cols[i].net === null ? null : v - cols[i].net * st.qty * 100)))],
      ['Chance of profit (new)', od.map((o, i) => (cols[i].pos ? '' : o ? `${(o.pop * 100).toFixed(0)}%` : '–'))],
      ['Expected P/L (new)', od.map((o, i) => (cols[i].pos ? '' : signed(o ? o.ev : null)))],
    ];
  }
  // the trade as P/L legs (shares at the current price) plus the option premium as a constant
  function tradeAt(net) {
    if (net === null) return null;
    const legs = st.legs.map((l) => ({ t: l.t, q: l.r * st.qty, strike: l.strike, cost: l.t === 'S' ? (st.stockCost ?? st.spot ?? 0) : 0 }));
    return { legs, c: -net * st.qty * 100 };
  }

  function update() {
    const n = nets(), ne = nets(st.legs, true);
    if (st.chain) sample(ne);
    const optLegs = optLegsOf();
    const missing = st.chain ? optLegs.filter((l) => { const q = legQuote(l); return q.bid == null || q.ask == null; }) : [];
    const lim = limitOf(n);
    const at = { mid: tradeAt(n.mid), nat: tradeAt(n.nat), model: n.model === null ? null : tradeAt(n.model), lim: st.limit !== null && n.mid !== null && Math.abs(lim - n.mid) > 1e-9 ? tradeAt(lim) : null };
    // the charts' prices: a leg's missing bid or ask taken as its model value (nets' est)
    const chartAt = { mid: tradeAt(ne.mid), nat: tradeAt(ne.nat), model: at.model, lim: st.limit !== null && ne.mid !== null && Math.abs(lim - ne.mid) > 1e-9 ? tradeAt(lim) : null };
    st.view = { at, chartAt };
    // every figure at your limit (when it isn't the mid), at the mid, at the natural price and at the model value
    const limName = st.limitName || 'your limit';
    // model: Black-Scholes at the stock's latest price with the volatility each leg's last trade implies (see modelExp)
    // (a limit at the model value is marked in the model column rather than repeated in a column of its own)
    const limIsModel = !!at.lim && n.model !== null && Math.abs(lim - n.model) < 0.005;
    const cols = [...(at.lim && !limIsModel ? [[limName, lim, at.lim]] : []), ['mid', n.mid, at.mid], ['natural', n.nat, at.nat], ['model', n.model, at.model, limIsModel]]
      .map(([name, net, t, hl]) => ({ name, net, s: t && analyze(t.legs, t.c), hl: hl || name === limName }));
    // with your open position in this name (not when the builder already shows that position)
    const held = st.showPos && st.mode !== 'pos' && st.mode !== 'roll' ? heldLegs() : [];
    const prim = at.lim || at.mid;
    if (held.length && prim) cols.push({ name: `+ your position`, net: null, pos: true, s: analyze([...held, ...prim.legs], prim.c) });
    st.view.held = held;
    const all = (f) => cols.map((x) => (x.s ? f(x.s, x.net) : '–'));
    const prof = (s) => (s.maxP === null ? 'Unlimited' : s.maxP <= 0.5 ? 'none' : usd(s.maxP, 0));
    const loss = (s) => (s.maxL === null ? 'Unlimited' : s.maxL >= -0.5 ? 'none' : usd(s.maxL, 0));
    const ror = (s) => (s.maxP !== null && s.maxP > 0.5 && s.maxL !== null && s.maxL < -0.5 ? (s.maxP / -s.maxL).toFixed(2) : s.maxP === null ? '∞' : '–');
    const tot = (v) => (v === null ? '–' : usd(Math.abs(v * st.qty * 100), 0));
    const sm = cols.find((x) => x.name === 'mid')?.s;
    // one row per figure, one column per price (filled at your limit, at the mid, at the natural price)
    const rows = !st.chain ? [] : [
      ['Premium', cols.map((x) => (x.pos ? '' : x.name === 'model' && n.band !== null && x.net !== null ? `${dcTxt(x.net)} ±${usd(n.band)}` : dcTxt(x.net)))],
      [`Total for ${st.qty}`, cols.map((x) => (x.pos ? '' : tot(x.net)))],
      ['Max profit', all(prof), 'gain'],
      ['Max loss', all(loss), 'loss'],
      [`Breakeven${sm && sm.be.length > 1 ? 's' : ''} (exp)`, all((s) => (s.be.length ? s.be.map((x) => x.toFixed(2)).join(', ') : 'none'))],
      ['Reward / risk', all(ror)],
      ...(st.mode === 'roll' && st.posx ? rollRows(cols) : []),
    ];
    // a price at which the trade can't make money (a debit above what it can ever be worth, or a credit below
    // what it can cost): usually a very wide or stale quote
    const hopeless = cols.filter((x) => !x.pos && x.s && x.s.maxP !== null && x.s.maxP <= 0.5);
    $('sStats').replaceChildren(...(!rows.length ? [] : [el('table', { class: 'sstat' },
      el('thead', {}, el('tr', {}, el('th', { text: 'At expiration, filled at' }), ...cols.map((x) => el('th', { class: 'num' + (x.hl ? ' lim' : ''), text: indName(x.name),
        // a limit still following the entry price (nobody set it) moves with the header's Pricing
        ...(x.hl && !x.pos && st.limit !== null && st.limit === st.limitAuto ? { title: "Your limit follows the entry price. Depends on the header's Pricing: switching Mid / Model changes it." }
          : indName(x.name) !== x.name ? { title: IND_TIP } : {}) })))),
      el('tbody', {}, ...rows.map(([k, vs, cls]) => el('tr', {}, el('th', { text: k }),
        ...vs.map((v, i) => el('td', { class: 'num' + (cls && v !== 'none' && v !== '–' ? ' ' + cls : '') + (cols[i].hl ? ' lim' : ''), text: v })))))),
    ]));
    const inp = $('sLimit');
    const shownLim = st.chain && lim !== null ? shown(lim, n) : null;
    if (document.activeElement !== inp) inp.value = shownLim === null ? '' : shownLim.toFixed(2);
    inp.disabled = shownLim === null;
    $('sLimitSide').textContent = shownLim === null ? '' : `${limDir(n) > 0 ? 'debit' : 'credit'}${st.limit === null ? (useModel(st.closed) && n.model !== null ? ' (model)' : ' (mid)') : ''}`;
    $('sLimitMid').disabled = st.limit === null;
    $('sLimitModel').disabled = !st.chain || n.model === null || (st.limit !== null && Math.abs(st.limit - n.model) < 0.005);
    $('sOrder').disabled = !(st.chain && (!missing.length || lim !== null) && optLegs.length && acct.api());
    const name = nameOf(st.pick, st.side);
    const wide = st.chain && n.nat !== null && n.far !== null && Math.abs(n.nat - n.far) > Math.max(0.5 * Math.abs(n.mid ?? 0), 0.5);
    const qAge = Date.now() - Math.max(0, ...optLegs.map((l) => Date.parse(st.quotes[symOf(l.t, l.strike)]?.t || '') || 0));
    const stale = qAge > 15 * 60e3 ? ` The quotes are from ${quoteTime()} (the market is closed or these contracts haven't traded since).` : '';
    $('sNote').textContent = !st.chain ? '' : hopeless.length && !st.noFit && shapeOk()
      ? `At the ${hopeless.map((x) => x.name).join(' and the ')} price this trade can't make money: it costs more than it can ever pay. ` +
        (wide ? `The bid/ask is very wide (${usd(Math.abs(n.nat - n.far))} from natural to far side).` : '') + stale
      : st.noFit
      ? `${st.und} doesn't list enough strikes near the money on ${expLabel(st.exp)} for ${an(name)}: try another expiration.`
      : !shapeOk() ? `These strikes don't make ${an(name)}: each leg needs its own strike in order${st.pick.legs.some((l, i, a) => a.findIndex((x) => x.k === l.k && x !== l) >= 0) ? ', and the body legs one shared strike' : ''}. Reset strikes to fix it.`
      : missing.length
      ? `No live bid and ask for ${missing.map((l) => `${l.strike}${l.t}`).join(', ')}: ${lim === null ? 'pick another strike to price and place this strategy.' : "there's no mid or natural price, so the order goes at your limit. The charts take the model value in its place."}`
      : (st.legs.some((l) => l.t === 'S') ? 'The order covers the option legs only: the shares are bought or held separately.' : '') +
        (wide ? ` The bid/ask is very wide (${usd(Math.abs(n.nat - n.far))} from natural to far side): the mid is only a guess at a fill.` : '') + stale;
    draw();
  }

  // the payoff chart (and the clouds of the live price chart) are the shared one's (payoff.js)
  const colors = () => Payoff.colors();
  const rgba = (col, a) => Payoff.rgba(col, a);
  // a line with its uncertainty: the cloud (see payoff.js) under it, then the line, dash-dotted in the model's color;
  // `trace`: the line's own name, hover and data
  const cloudLine = (xs, ys, sd, col, trace) => [...Payoff.cloud(xs, ys, sd, col, trace.name), { x: xs, y: ys, mode: 'lines', line: { color: col, width: 1.5, dash: 'dashdot' }, legendgroup: trace.name, ...trace }];
  // the trade filled at net premium `prem` (per spread, + debit) as the payoff chart's leg set (see payoff.js's pnl):
  // each option leg at its volatility now (the model's at Model: Kalman filter, with its standard error), the shares
  // at their cost; null when a leg has no volatility to value it at
  function beforeExp(prem) {
    const kalman = kalmanish(), now = Date.now();
    const T = yearsTo(st.exp, now);
    const m = { legs: [], shares: 0, cost: prem * st.qty * 100 };
    for (const l of st.legs) {
      if (l.t === 'S') { const sh = l.r * st.qty * 100; m.shares += sh; m.cost += sh * (st.stockCost ?? st.spot ?? 0); continue; }
      const q = st.quotes[symOf(l.t, l.strike)];
      const iv = (kalman && q?.miv) || q?.iv || q?.tiv || q?.eiv;
      if (!(iv > 0)) return null;
      m.legs.push([l.strike, l.t === 'C' ? 1 : 0, l.r * st.qty * 100, T, iv, kalman && q?.ksd > 0 ? q.ksd : 0]);
    }
    return m;
  }
  // each trading day's close after today and before expiration (at most 12, thinned out evenly, keeping the last):
  // its time from now in years (as beforeExp's) and its label
  function laterDays() {
    const d = expDays();
    if (!d || !st.exp) return [];
    const hol = new Set(d.holidays || []), now = Date.now(), out = [], T = yearsTo(st.exp, now);
    for (let t = Date.parse(d.today + 'T12:00:00Z') + 864e5; t < Date.parse(st.exp + 'T12:00:00Z'); t += 864e5) {
      const day = new Date(t), wd = day.getUTCDay(), iso = day.toISOString().slice(0, 10);
      if (wd === 0 || wd === 6 || hol.has(iso)) continue;
      const close = expClose(iso);
      if (close <= now) continue;
      out.push({ dt: T - yearsTo(iso, now), label: day.toLocaleDateString('en-US', { weekday: 'short', month: '2-digit', day: '2-digit', timeZone: 'UTC' }) });
    }
    return Payoff.thin(out, 12);
  }
  let legShapes = [];   // shape index -> leg index (the draggable strike handles)
  let shiftAt = null;   // the shift handle's place {x, y} as last drawn
  let drawing = Promise.resolve();
  function draw() {
    const run = () => drawNow().catch((e) => { console.error(e); $('sChart').textContent = 'The chart could not be drawn: ' + (e.message || e); });
    drawing = drawing.then(run, run);
    return drawing;
  }
  async function drawNow() {
    const chart = $('sChart');
    if (box.offsetParent === null) return;     // its tab isn't showing; drawn when it is
    // a message instead of the chart (the chart's own element is left to Plotly)
    // (the live price panel too: hidden when these legs have no mid, natural and far side, rather than left showing the last legs')
    const say = (t) => { if (plotly) plotly.purge(chart); chart.hidden = true; $('sChartMsg').textContent = t; $('sChartMsg').hidden = false; drawQuotes(); };
    if (!st.chain || !st.view) { say(st.chain ? '' : 'Pick a symbol above to load its option chain.'); return; }
    if (!plotly) {
      try { await loadScript(PLOTLY_CDN, PLOTLY_SRI); plotly = window.Plotly; } catch (e) { say('The chart library could not be loaded.'); return; }
    }
    const at = st.view.chartAt;
    const w = at.mid || at.nat;
    if (!w) { say('No bid and ask for these contracts: pick other strikes or another expiration.'); return; }
    chart.hidden = false; $('sChartMsg').hidden = true;
    const ks = st.legs.filter((l) => l.t !== 'S').map((l) => l.strike);
    const s0 = analyze(w.legs, w.c);
    const pts = [st.spot || ks[0], ...ks, ...s0.be, st.close?.close].filter((v) => v > 0);
    let lo = Math.min(...pts), hi = Math.max(...pts);
    const pad = Math.max((hi - lo) * 0.6, (st.spot || hi) * 0.08);
    lo = Math.max(0, lo - pad); hi += pad;
    // at Model: Kalman filter, where the stock is likely to finish by expiration (its fat-tailed moves, see kf.pace),
    // shaded below: the view widens to take in all of it, out to the same reach as ±2σ
    const mq = kalmanish() && st.spot ? kf.pace[st.und]?.moves?.[st.exp] : null;
    if (mq?.length > 1) {
      const [a, b] = [moveAt(mq, st.spot, ncdf(-2)), moveAt(mq, st.spot, ncdf(2))], m = (b - a) * 0.03;
      lo = Math.max(0, Math.min(lo, a - m)); hi = Math.max(hi, b + m);
    }
    const xs = [];
    for (let i = 0; i <= 400; i++) xs.push(lo + (hi - lo) * i / 400);
    for (const k of ks) if (k > lo && k < hi) xs.push(k);
    xs.sort((a, b) => a - b);
    const lines = [];
    const ym = at.mid ? xs.map((x) => pnlAt(at.mid.legs, x, at.mid.c)) : null;
    if (ym) lines.push({ kind: at.lim ? 'mid' : 'main', name: 'Filled at mid', y: ym, tag: 'mid' });
    if (at.lim) lines.push({ kind: 'main', name: st.limitName ? `At ${st.limitName}` : 'Filled at your limit', y: xs.map((x) => pnlAt(at.lim.legs, x, at.lim.c)), tag: st.limitName || 'your limit' });
    if (at.nat) lines.push({ kind: 'nat', name: 'Filled at natural', y: xs.map((x) => pnlAt(at.nat.legs, x, at.nat.c)), tag: 'natural' });
    // at Model: Kalman filter, the P/L filled at the model value, in a cloud of its uncertainty (the model premium's
    // standard error, which shifts the whole curve)
    const nm = nets(st.legs, true);
    if (kalmanish() && at.model && nm.band !== null) {
      lines.push({ kind: 'model', name: 'Filled at model (±2σ shaded)', y: xs.map((x) => pnlAt(at.model.legs, x, at.model.c)), sd: nm.band * st.qty * 100, tag: 'model' });
    }
    // its value before expiration (filled at your limit, or the mid): now, or at the next open while the market is
    // closed, and at each later trading day's close, fading out
    const prem = at.lim ? limitOf(nm) : nm.mid;
    const m = prem === null ? null : beforeExp(prem);
    let mark = null;
    if (m) {
      const sd = xs.map((x) => Payoff.band(m, x));
      lines.push({ kind: 'open', name: (st.closed ? 'At next open (est.' : 'Now (est.') + (sd.some((v) => v > 0) ? ', ±2σ shaded)' : ')'), y: xs.map((x) => Payoff.pnl(m, x)),
        sd: sd.some((v) => v > 0) ? sd : null, tag: st.closed ? 'next open' : 'now', group: 'open' });
      for (const d of laterDays()) lines.push({ kind: 'day', name: "Each later trading day's close (est.)", y: xs.map((x) => Payoff.pnl(m, x, 0, d.dt)), tag: `${d.label} close` });
      if (st.spot) mark = { x: st.spot, y: Payoff.pnl(m, st.spot) };
    }
    const yf = at.lim ? xs.map((x) => pnlAt(at.lim.legs, x, at.lim.c)) : ym;
    const held = st.view.held || [];
    if (held.length) {
      const hp = xs.map((x) => pnlAt(held, x));
      lines.push({ kind: 'pos', name: 'Your open position', y: hp, tag: 'open position' });
      if (yf) lines.push({ kind: 'comb', name: `Position + this trade (${at.lim ? (st.limitName || 'your limit') : 'mid'})`, y: hp.map((v, i) => v + yf[i]), tag: 'combined' });
    }
    // where the stock may be at expiration, and at the next open while the market is closed (Model: Kalman filter)
    const xc = [];
    if (mq?.length > 1) xc.push({ qs: mq, when: 'exp' });
    const oq = kalmanish() && st.closed ? kf.pace[st.und]?.moves?.open : null;
    if (oq?.length > 1) xc.push({ qs: oq, when: 'open' });
    // the shift handle: on the solid P/L line, midway between the outer strikes
    const sx = (Math.min(...ks) + Math.max(...ks)) / 2, fill = at.lim || at.mid;
    const shift = ks.length && fill ? { x: sx, y: pnlAt(fill.legs, sx, fill.c) } : null;
    const fig = Payoff.figure({ x: xs, range: [lo, hi], lines, mark, be: s0.be, shift, spot: st.spot, spotText: st.spot ? `${st.implied ? 'implied' : 'spot'} ${usd(st.spot)}` : '',
      close: st.close ? { x: st.close.close, text: `close ${usd(st.close.close)}`, name: `Last close ${usd(st.close.close)} (${closeDay(st.close)})` } : null, dayRange: st.range, bands: bandsOf(st.und), xc,
      strikes: st.legs.map((l, i) => (l.t === 'S' ? null : { k: l.strike, r: l.r, t: l.t, i })).filter(Boolean), editable: true,
      xTitle: `${st.und} price at expiration (${expLabel(st.exp)})`, yTitle: `Profit / loss ($, quantity ${st.qty})` });
    const { data, layout } = fig;
    legShapes = fig.legShapes; shiftAt = shift;
    await plotly.react(chart, data, layout, { displaylogo: false, responsive: true, edits: { shapePosition: true },
      modeBarButtonsToRemove: ['select2d', 'lasso2d', 'zoom2d', 'pan2d', 'zoomIn2d', 'zoomOut2d', 'autoScale2d', 'resetScale2d'] });
    if (!chart.__shiftHooked) { chart.__shiftHooked = true; hookShift(chart); }
    // hooked again whenever Plotly has dropped the handlers (it does when it purges the chart, or plots it anew)
    if (!chart._ev || chart.__stratHooked !== chart._ev) {
      chart.on('plotly_relayout', onDrag);
      chart.on('plotly_afterplot', () => Payoff.syncShade(chart, plotly));
      chart.__stratHooked = chart._ev;
    }
    drawn = true;
    drawQuotes();
  }

  // ------------------------------------------------------------------ live price panel
  let qchartHooked = false;
  function liveStats(n) {
    const h = st.hist;
    if (!h.length) return 'waiting for quotes';
    const last = h[h.length - 1];
    const d = dirOf(n), u = unitOf();
    const v = (x) => d * x / u;
    const parts = [`spread ${usd(Math.abs(v(last.nat) - v(last.far)))} wide (natural to far side)`];
    // a leg's missing bid or ask is its model value here (nets' est)
    const est = optLegsOf().flatMap((l) => { const q = legQuote(l); return [q.bid == null ? `${l.strike}${l.t}'s bid` : null, q.ask == null ? `${l.strike}${l.t}'s ask` : null].filter(Boolean); });
    if (est.length) parts.push(`${est.join(' and ')} at the model value`);
    const win = h.filter((p) => last.t - p.t <= 60000);
    // while the market is closed nothing is downloaded (see poll): the quotes kept since the close
    if (st.liveClosed) { parts.push(`market closed, quotes from ${quoteTime()}`); return parts.join(' · '); }
    if (h.length < 2 || last.t - h[0].t < 4000) parts.push('measuring how fast it moves…');
    else {
      const first = win[0], mids = win.map((p) => v(p.mid));
      const span = Math.max(1, (last.t - first.t) / 1000);
      const ch = v(last.mid) - v(first.mid);
      parts.push(`mid ${ch >= 0 ? '+' : '−'}${usd(Math.abs(ch))} over the last ${Math.round(span)} s, range ${usd(Math.max(...mids) - Math.min(...mids))}`);
      const ticks = win.slice(1).filter((p, i) => Math.abs(p.mid - win[i].mid) > 1e-9).length;
      parts.push(`changed in ${ticks} of ${win.length - 1} updates`);
    }
    parts.push(`as of ${new Date(last.t).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit', second: '2-digit' })}`);
    return parts.join(' · ');
  }
  async function drawQuotes(c = colors()) {
    const n = nets(st.legs, true);
    const live = $('sLive');
    if (!st.chain || n.mid === null || n.nat === null || n.far === null || !plotly) { live.hidden = true; return; }
    live.hidden = false;
    $('sLiveStat').textContent = liveStats(n);
    $('sLiveStat').title = indicative() ? IND_TIP : '';
    if (dragging) return;     // don't redraw under the pointer
    const d = dirOf(n), u = unitOf(), v = (x) => d * x / u;
    // one sample (always, while the market is closed: nothing new comes in) is drawn as a flat line over 15 seconds
    const one = st.hist.length ? st.hist[st.hist.length - 1] : { t: Date.now(), ...n };
    const h = st.hist.length > 1 ? st.hist : [{ ...one, t: one.t - 15e3 }, one];
    const xs = h.map((p) => new Date(p.t));
    const lim = v(limitOf(n));
    // at Model: Kalman filter, the model value over time in a cloud of its uncertainty (see cloud)
    const km = kalmanish() ? h.filter((p) => p.model != null && p.band != null) : [];
    const ys = h.flatMap((p) => [v(p.nat), v(p.far)]).concat(lim, km.flatMap((p) => [v(p.model) - 2 * p.band / u, v(p.model) + 2 * p.band / u]));
    let lo = Math.min(...ys), hi = Math.max(...ys);
    const pad = Math.max((hi - lo) * 0.15, 0.02);
    lo = Math.max(0, lo - pad); hi += pad;
    const word = d > 0 ? 'debit' : 'credit';
    const step = { shape: 'hv', width: 1.5 };
    const data = [
      { x: xs, y: h.map((p) => v(p.nat)), mode: 'lines', name: indicative() ? 'Natural (ind)' : `Natural (fills now)`, line: { ...step, color: c.s2, dash: 'dash' }, hovertemplate: `%{y:$.2f}<extra>${indName('natural')}</extra>` },
      { x: xs, y: h.map((p) => v(p.mid)), mode: 'lines', name: indicative() ? 'Mid (ind)' : 'Mid', line: { ...step, color: c.accent, width: 2.5 }, hovertemplate: `%{y:$.2f}<extra>${indName('mid')}</extra>` },
      { x: xs, y: h.map((p) => v(p.far)), mode: 'lines', name: 'Far side', line: { ...step, color: c.muted, dash: 'dot' }, hovertemplate: '%{y:$.2f}<extra>far side</extra>' },
    ];
    if (km.length) {
      const kx = km.map((p) => new Date(p.t)), ky = km.map((p) => v(p.model));
      const sd = km.map((p) => p.band / u);
      data.push(...cloudLine(kx, ky, sd, c.s3, { name: 'Model (±2σ shaded)', customdata: sd, hovertemplate: '%{y:$.2f} ±%{customdata:$.2f}<extra>model</extra>' }));
    }
    const layout = {
      paper_bgcolor: 'rgba(0,0,0,0)', plot_bgcolor: 'rgba(0,0,0,0)', font: { family: 'system-ui, sans-serif', size: 12, color: c.ink2 },
      margin: { l: 70, r: 20, t: 10, b: 60 }, height: 220, dragmode: false, hovermode: 'x unified',
      hoverlabel: { bgcolor: c.surface, bordercolor: c.axis, font: { color: c.ink } },
      xaxis: { type: 'date', gridcolor: c.grid, linecolor: c.axis, fixedrange: true, tickformat: '%H:%M:%S' },
      yaxis: { title: { text: `${word} per ${optLegsOf().length === 1 ? 'contract' : 'spread'}` }, gridcolor: c.grid, linecolor: c.axis, tickformat: '$.2f', range: [lo, hi], fixedrange: true, zeroline: false },
      legend: { orientation: 'h', x: 0, y: -0.25, yanchor: 'top' },
      shapes: [{ type: 'line', xref: 'paper', yref: 'y', x0: 0, x1: 1, y0: lim, y1: lim, editable: true, line: { color: rgba(c.ink, 0.75), width: 4 },
        label: { text: `your limit ${usd(lim)} ${word} (drag)`, textposition: 'start', yanchor: 'bottom', font: { size: 11, color: c.ink } } }],
    };
    const q = $('sQChart');
    await plotly.react(q, data, layout, { displaylogo: false, responsive: true, edits: { shapePosition: true }, displayModeBar: false });
    if (!qchartHooked) { qchartHooked = true; q.on('plotly_relayout', onLimitDrag); }
  }
  // the limit line was dragged: the new limit, to the cent, per spread
  function onLimitDrag(ev) {
    const y = ev?.['shapes[0].y0'] ?? ev?.['shapes[0].y1'];
    if (y === undefined) return;
    const n = nets(st.legs, true);
    if (n.mid === null) return;
    const v = Math.max(0, Math.round(+y * 100) / 100);
    st.limit = dirOf(n) * v * unitOf(); st.limitAuto = null;     // the chart's axis is per spread on the market's side
    update();
  }
  function setLimitFromInput() {
    const n = nets(st.legs, true);
    const v = Number($('sLimit').value);
    if (n.mid === null || $('sLimit').value === '' || !(v >= 0)) { update(); return; }
    st.limit = fromShown(Math.round(v * 100) / 100, n); st.limitAuto = null;
    update();
  }

  // live quotes for the chosen legs, every 15 seconds while the explorer is on screen and the market is open
  let dragging = false, polling = false;
  async function poll() {
    if (polling || dragging || !st.chain || document.hidden || box.offsetParent === null || !acct.api()) return;
    const syms = optLegsOf().map((l) => symOf(l.t, l.strike)).filter(Boolean);
    if (!syms.length) return;
    polling = true;
    const sig = legSig();
    try {
      // while the market is closed the quotes kept since the close don't change: nothing to download or redraw
      const until = await closedUntil(st.und);
      const closed = !!until && syms.every((s) => closedQuotes.get(s)?.until === until);
      if (closed !== !!st.liveClosed) { st.liveClosed = closed; $('sLiveStat').textContent = liveStats(nets(st.legs, true)); }
      if (closed) return;
      await loadLatest(syms);
      // at Model: Kalman filter, the new quotes go into the filters and the legs' model values follow them
      if (kalmanish() && st.chain?.[st.exp] && st.spot) {
        modelExp(st.chain[st.exp], st.quotes, st.spot, st.mb);
        await kfExp(await engineMod(), st.chain[st.exp], st.quotes, st.spot, st.und, Date.now(), acct.api());
      }
      if (sig !== legSig() || dragging) return;
      refreshLegCells();
      update();
    } catch (e) {
      $('sLiveStat').textContent = `Live quotes failed: ${e.message || e}`;
    } finally { polling = false; }
  }
  setInterval(poll, 15e3);
  // the shift handle, dragged: every option leg moves by the same number of listed strikes (each along its own
  // calls' or puts' list), the count that brings the handle's price (midway between the outer strikes) nearest the
  // pointer; the strikes follow the pointer while it moves
  let shifting = null;
  function shiftTo(x) {
    const { legs, lists, at, x0 } = shifting;
    const mid = (ks) => (Math.min(...ks) + Math.max(...ks)) / 2;
    let best = 0, gap = Math.abs(x - x0);
    for (let n = -Math.min(...at); at.every((j, i) => j + n < lists[i].length); n++) {
      const g = Math.abs(mid(at.map((j, i) => lists[i][j + n])) - x);
      if (g < gap - 1e-9) { gap = g; best = n; }
    }
    if (best === shifting.n) return;
    shifting.n = best;
    legs.forEach((l, i) => { l.strike = lists[i][at[i] + best]; });
    renderLegs(); update();
  }
  // the ▼ ▲ buttons by Strike: every option leg one listed strike lower or higher (each along its own list), when all
  // of them have one
  function stepOf() {
    const legs = st.chain ? st.legs.filter((l) => l.t !== 'S') : [];
    const lists = legs.map((l) => strikesOf(l.t)), at = legs.map((l, i) => lists[i].indexOf(l.strike));
    return legs.length && at.every((j) => j >= 0) ? { legs, lists, at } : null;
  }
  function stepAll(n) {
    const s = stepOf();
    if (!s || !s.at.every((j, i) => j + n >= 0 && j + n < s.lists[i].length)) return;
    s.legs.forEach((l, i) => { l.strike = s.lists[i][s.at[i] + n]; });
    renderLegs(); update();
  }
  function stepButtons() {
    const s = stepOf();
    $('sStrikeDn').disabled = !s || s.at.some((j) => j < 1);
    $('sStrikeUp').disabled = !s || s.at.some((j, i) => j >= s.lists[i].length - 1);
  }
  // the chart's x-axis as it was drawn: its pixel offset and length, and its price range
  const xAxisOf = (chart) => { const xa = chart._fullLayout?.xaxis; return xa ? { off: xa._offset, len: xa._length, r: [...xa.range] } : null; };
  const nearHandle = (chart, e) => {
    const xa = chart._fullLayout?.xaxis, ya = chart._fullLayout?.yaxis;
    if (!shiftAt || !xa || !ya) return false;
    const b = chart.getBoundingClientRect();
    return Math.hypot(e.clientX - b.left - xa._offset - xa.l2p(shiftAt.x), e.clientY - b.top - ya._offset - ya.l2p(shiftAt.y)) <= 14;
  };
  function hookShift(chart) {
    chart.addEventListener('pointerdown', (e) => {
      if (e.button !== 0 || !nearHandle(chart, e)) return;
      const legs = st.legs.filter((l) => l.t !== 'S');
      const lists = legs.map((l) => strikesOf(l.t)), at = legs.map((l, i) => lists[i].indexOf(l.strike));
      if (!legs.length || at.some((j) => j < 0)) return;
      e.preventDefault(); e.stopPropagation();
      shifting = { legs, lists, at, n: 0, x0: shiftAt.x, ax: xAxisOf(chart) };
      chart.setPointerCapture(e.pointerId);
    }, true);
    chart.addEventListener('pointermove', (e) => {
      if (!shifting) { chart.style.cursor = nearHandle(chart, e) ? 'ew-resize' : ''; return; }
      const { off, len, r } = shifting.ax, b = chart.getBoundingClientRect();
      shiftTo(r[0] + (e.clientX - b.left - off) / len * (r[1] - r[0]));
    }, true);
    const end = () => { shifting = null; };
    chart.addEventListener('pointerup', end, true);
    chart.addEventListener('pointercancel', end, true);
  }
  // a strike handle was dragged: snap that leg to the nearest listed strike
  function onDrag(ev) {
    let changed = false;
    for (const [key, v] of Object.entries(ev || {})) {
      const m = /^shapes\[(\d+)\]\.x0$/.exec(key);
      if (!m) continue;
      changed = true;
      const li = legShapes[+m[1]];
      if (li === undefined) continue;          // not a strike handle: redrawn where it belongs
      const l = st.legs[li];
      const ks = strikesOf(l.t);
      if (ks.length) l.strike = nearest(ks, +v);
    }
    if (changed) { renderLegs(); update(); }
  }

  // ------------------------------------------------------------------ order
  // Roll: one order that closes the position's option legs and opens the builder's (a contract in both at
  // the same size drops out); more than 4 legs -> close first, then place the new one
  async function rollOrder() {
    const x = st.posx;
    const old = x.legs.filter((l) => l.t !== 'S');
    const neu = st.legs.filter((l) => l.t !== 'S');
    try { await loadLatest(old.map((l) => l.symbol)); } catch (_) { /* priced from what is loaded */ }
    const n = nets(neu);
    if (n.mid === null || n.nat === null) return;
    const by = new Map();      // symbol -> signed contracts, closing or opening
    for (const l of old) by.set(l.symbol, { symbol: l.symbol, close: -l.n, open: 0 });
    for (const l of neu) {
      const sym = symOf(l.t, l.strike);
      const e = by.get(sym) || { symbol: sym, close: 0, open: 0 };
      e.open += l.r * st.qty; by.set(sym, e);
    }
    const legs = [];
    let mixed = false;
    for (const e of by.values()) {
      if (e.close && e.open) { if (Math.abs(e.close + e.open) < 1e-9) continue; mixed = true; }
      if (e.close) legs.push({ symbol: e.symbol, n: e.close, intent: 'close' });
      else if (e.open) legs.push({ symbol: e.symbol, n: e.open, intent: 'open' });
    }
    if (!legs.length) { status('The new strategy is the same as the position: nothing to roll.', true); return; }
    if (mixed || legs.length > 4 || legs.length < 2 || !legs.some((l) => l.intent === 'close')) {
      $('sNote').textContent = `This roll needs ${legs.length} legs${mixed ? ' and changes the size of a contract it keeps' : ''}, more than one Alpaca order can hold (up to 4), so it is two orders: close the position first (opening now), then press Place order… for the new strategy.`;
      closePosition(x);
      st.mode = null; st.posx = null; editingBanner();
      return;
    }
    const q = legs.reduce((a, l) => gcd(a, Math.round(Math.abs(l.n))), 0) || 1;
    const order = { order_class: 'mleg', qty: String(q), legs: legs.map((l) => {
      const side = l.n > 0 ? 'buy' : 'sell';
      return { symbol: l.symbol, side, position_intent: `${side}_to_${l.intent}`, ratio_qty: String(Math.round(Math.abs(l.n) / q)) };
    }) };
    // price per order unit (debit positive): closing at the quotes plus opening at your limit / mid / natural
    const qt = (sym) => st.quotes[sym] || {};
    const closeAt = (how) => old.reduce((a, l) => {
      const b = { ...qt(l.symbol) };
      if (a === null || b.ask == null) return null;
      if (b.bid == null) b.bid = 0;          // no bid (a contract about to expire worthless): it sells for nothing
      const p = how === 'mid' ? (b.bid + b.ask) / 2 : (l.n > 0 ? b.bid : b.ask);
      return a - l.n * p;
    }, 0);
    const cm = closeAt('mid'), cn = closeAt('nat');
    if (cm === null) { status('No live ask for the position\'s contracts: refresh quotes and try again.', true); return; }
    const per = (closeAmt, openNet) => (closeAmt + openNet * st.qty) / q;
    const pay = analyze(neu.map((l) => ({ t: l.t, q: l.r * st.qty, strike: l.strike, cost: 0 })));
    acct.roll(order, {
      label: `${st.und} roll · close ${legTxtP(old)} ${expLabel(x.exp)} → ${nameOf(st.pick, st.side)} ${neu.map((l) => `${l.r > 0 ? '+' : '−'}${l.strike}${l.t}`).join(' ')} ${expLabel(st.exp)}`,
      mid: per(cm, n.mid), natural: per(cn, n.nat),
      prefill: Math.round(per(cm, limitOf(n)) * 100) / 100,
      closeNet: cm / q,
      maxloss: pay.maxL,
    });
  }
  function placeOrder() {
    if (st.mode === 'roll' && st.posx) { rollOrder(); return; }
    const legs = st.legs.filter((l) => l.t !== 'S');
    const n = nets(legs);
    // a leg with no bid or ask leaves no mid or natural price: the order goes at your limit alone
    if (!legs.length || limitOf(n) === null) return;
    const g = legs.reduce((a, l) => gcd(a, Math.abs(l.r)), 0) || 1;
    const sell = (l) => l.r < 0;
    const ol = legs.map((l) => ({ symbol: symOf(l.t, l.strike), side: sell(l) ? 'sell' : 'buy', position_intent: sell(l) ? 'sell_to_open' : 'buy_to_open', ratio_qty: String(Math.abs(l.r) / g) }));
    if (ol.some((l) => !l.symbol)) return;
    const single = legs.length === 1;
    const qty = single ? st.qty * Math.abs(legs[0].r) : st.qty * g;
    const per = (v) => v / (single ? Math.abs(legs[0].r) : g);   // per spread (or per contract) as the order is priced
    // the option legs' own worst case at a zero premium, for the buying-power check (null = unlimited)
    const pay = analyze(legs.map((l) => ({ t: l.t, q: l.r * st.qty, strike: l.strike, cost: 0 })));
    const order = single
      ? { order_class: 'simple', symbol: ol[0].symbol, side: ol[0].side, position_intent: ol[0].position_intent, qty: String(qty) }
      : { order_class: 'mleg', qty: String(qty), legs: ol };
    const mid = n.mid === null ? null : per(n.mid), nat = n.nat === null ? null : per(n.nat);
    const ref = {
      label: `${st.und} ${nameOf(st.pick, st.side)} · ${expLabel(st.exp)} · ${legs.map((l) => `${l.r > 0 ? 'buy' : 'sell'} ${Math.abs(l.r) / g > 1 ? Math.abs(l.r) / g + '× ' : ''}${l.strike}${l.t}`).join(', ')}`,
      mid: single && mid !== null ? Math.abs(mid) : mid, natural: single && nat !== null ? Math.abs(nat) : nat,
      prefill: Math.round((single ? Math.abs(per(limitOf(n))) : per(limitOf(n))) * 100) / 100,
      maxloss: pay.maxL,
    };
    if (!st.order) { acct.place(order, ref); return; }
    // editing an open order: the same contracts, sides, ratios and quantity -> change its limit in place;
    // anything else -> cancel it and place this one (the original is put back if this one is rejected)
    const x = st.order.x;
    const key = (o) => (o.legs?.length ? o.legs : [o]).map((l) => `${l.symbol}:${l.side}:${o.legs?.length ? (+l.ratio_qty || 1) : 1}`).sort().join(',') + '×' + o.qty;
    if (key(order) === key(x.o)) { acct.edit(x.id, ref); return; }
    // options buying power the original holds now (released when it is cancelled)
    const held = analyze(x.legs.map((l) => ({ t: l.t, q: l.r * x.qty, strike: l.strike, cost: 0 })), -x.net * x.qty * 100);
    ref.held = Math.max(Math.max(0, x.net) * x.qty * 100, held.maxL === null ? 0 : -held.maxL);
    acct.swap(x.id, order, ref);
  }


  // ------------------------------------------------------------------ scanner
  // Every defined-risk strategy on the listed, quoted contracts of every listed expiration, both
  // sides, quantity 1, ranked by expected P/L under the distribution that expiration's smile prices in.
  const sc = { run: 0, rows: [], key: 'ev', dir: -1, qcache: {} };
  const SCAN_STRIKES = 30, SCAN_CHUNK = 200, SCAN_POOL = 40000;   // rows are drawn SCAN_CHUNK at a time as the table scrolls
  const RR_UP = 1.1, RR_DOWN = 0.9;     // the reward/risk cap: 10% a session up, 10% a session down
  function strikeCombos(id, ks, spot) {
    const n = ks.length, out = [];
    const lo = ks.filter((k) => k <= spot), hi = ks.filter((k) => k >= spot);
    const W = 8;
    switch (id) {
      case 'call': case 'put': for (const k of ks) out.push([k]); break;
      case 'straddle': for (const k of ks) out.push([k, k]); break;
      case 'call-vert': case 'call-ratio':
        for (let i = 0; i < n; i++) for (let j = i + 1; j <= Math.min(n - 1, i + W); j++) out.push([ks[i], ks[j]]); break;
      case 'put-vert': case 'put-ratio':
        for (let i = 0; i < n; i++) for (let j = i + 1; j <= Math.min(n - 1, i + W); j++) out.push([ks[j], ks[i]]); break;
      case 'strangle': case 'risk-reversal': for (const p of lo) for (const c of hi) if (p < c) out.push([p, c]); break;
      case 'iron-condor':
        for (const p2 of lo) for (const c1 of hi) {
          if (!(p2 < c1)) continue;
          const i = ks.indexOf(p2), j = ks.indexOf(c1);
          for (let w = 1; w <= 5 && i - w >= 0 && j + w < n; w++) out.push([ks[i - w], p2, c1, ks[j + w]]);
        }
        break;
      case 'iron-fly':
        for (let i = 0; i < n; i++) for (let w = 1; w <= 6 && i - w >= 0 && i + w < n; w++) out.push([ks[i - w], ks[i], ks[i], ks[i + w]]); break;
      case 'call-fly':
        for (let i = 0; i < n; i++) for (let w = 1; w <= 6 && i - w >= 0 && i + w < n; w++) out.push([ks[i - w], ks[i], ks[i + w]]); break;
      case 'put-fly':
        for (let i = 0; i < n; i++) for (let w = 1; w <= 6 && i - w >= 0 && i + w < n; w++) out.push([ks[i + w], ks[i], ks[i - w]]); break;
      default: break;
    }
    // wings of equal width (strike spacing is often irregular)
    const eq = (a, b) => Math.abs(a - b) < 1e-6;
    if (id === 'iron-condor' || id === 'iron-fly') return out.filter((x) => eq(x[1] - x[0], x[3] - x[2]));
    if (id === 'call-fly') return out.filter((x) => eq(x[1] - x[0], x[2] - x[1]));
    if (id === 'put-fly') return out.filter((x) => eq(x[0] - x[1], x[1] - x[2]));
    return out;
  }
  // The distribution the chance of profit and expected P/L are read from, for expiration `exp` (the scan's and a roll's):
  // `ev0(t, k)`, a contract's expected payoff per share, and `cdf(x)`, the chance the stock finishes at or below x; `mq`:
  // the engine's moves when they are used. null without the expiration's chain or the stock's price.
  function oddsBase(exp, quotes, spot, closed) {
    const atModel = useModel(closed);
    const chain = st.chain?.[exp];
    if (!chain || !spot) return null;
    const T = yearsTo(exp);
    const q = (t, k) => quotes[chain[t].get(k)];
    const all = [...chain.C.keys()].sort((a, b) => a - b);
    const ivOf = (x) => (atModel ? x?.miv || x?.iv : x?.iv);
    // the market's smile: every strike's own IV (chance of profit and expected P/L price each strike at its
    // own IV, not the at-the-money one for all)
    const sm = smile(all.map((k) => [k, ivOf(q('C', k)), chain.P.has(k) ? ivOf(q('P', k)) : null]), spot);
    const ev0 = (t, k) => bs(spot, k, T, volAt(sm, k), t);   // expected payoff per share
    // at Model: Kalman filter, from the stock's fat-tailed moves to this expiration when the engine has them
    const mq = kalmanish() ? kf.pace[st.und]?.moves?.[exp] : null;
    // otherwise from the smile, centered where the stock's pull toward its fair value takes it
    const pl = kf.pull[st.und];
    const mu = pl ? pl.gap * (1 - Math.exp(-pl.rate * T)) : 0;
    const cdf = mq?.length > 1 ? (x) => moveCdf(mq, spot, x) : (x) => smileCdf(sm, spot, T, x, mu);
    return { ev0, mq, cdf };
  }
  // chance of profit: the stretches between breakevens where the P/L at expiration of `legs` filled at `net` (per
  // unit, debit positive; `a`: their analyze) is positive
  function profitZones(legs, net, a) {
    const edges = [0, ...a.be, Infinity];
    const win = edges.slice(0, -1).map((e, i) => pnlAt(legs, edges[i + 1] === Infinity ? e * 1.5 + 1 : (e + edges[i + 1]) / 2, -net * 100) > 0);
    return { edges, win };
  }
  // the chance of finishing in those stretches under `cf` (kept in order so no stretch counts below zero)
  function popOn(edges, win, cf) {
    const F = edges.map(cf);
    for (let i = 1; i < F.length; i++) F[i] = Math.max(F[i], F[i - 1]);
    let p = 0;
    for (let i = 0; i < edges.length - 1; i++) if (win[i]) p += F[i + 1] - F[i];
    return p;
  }
  // `closed`: whether the market is closed. Each contract is priced at its entry price (entryPx: the model
  // value, from its last trade in the latest session at the stock's price now, or the mid, as the header's
  // Pricing says); at the model, the smile is the one those trades imply
  function scanExp(exp, quotes, spot, closed, rv) {
    const atModel = useModel(closed);
    const REACH_LO = ncdf(-REACH_SD), REACH_HI = ncdf(REACH_SD);   // the model's ±REACH_SD range, as chances
    const chain = st.chain[exp];
    // time to the expiration's close, in trading time (as every price is)
    const T = yearsTo(exp);
    const q = (t, k) => quotes[chain[t].get(k)];
    const ok = (x) => x && x.bid > 0 && x.ask > 0;
    // at-the-money IV of this expiration
    const all = [...chain.C.keys()].sort((a, b) => a - b);
    if (!all.length) return [];
    const atm = nearest(all, spot);
    const ivOf = (x) => (atModel ? x?.miv || x?.iv : x?.iv);
    const iv = ivOf(q('C', atm)) || ivOf(q('P', atm));
    if (!iv) return [];
    const sig = iv * Math.sqrt(T);
    // strikes quoted on both sides within two standard deviations, thinned to at most SCAN_STRIKES
    let ks = all.filter((k) => ok(q('C', k)) && ok(q('P', k)) && Math.abs(Math.log(k / spot)) <= 2 * sig);
    if (ks.length > SCAN_STRIKES) {
      const step = ks.length / SCAN_STRIKES, i0 = ks.indexOf(nearest(ks, spot));
      const keep = new Set();
      for (let i = i0; i < ks.length; i += step) keep.add(ks[Math.round(i)]);
      for (let i = i0; i >= 0; i -= step) keep.add(ks[Math.round(i)]);
      ks = ks.filter((k) => keep.has(k));
    }
    const { ev0, mq, cdf } = oddsBase(exp, quotes, spot, closed);
    // and how uncertain the chance of profit is there: the moves one standard error of the filtered pace (rel)
    // larger and smaller (moves k times as large: the price at x is as likely as at spot·(x/spot)^(1/k) was)
    const rel = mq?.length > 1 ? Math.min(Math.max(kf.pace[st.und]?.rel ?? 0, 0), 0.9) : 0;
    const cdfAt = (k) => (x) => (x > 0 && Number.isFinite(x) ? moveCdf(mq, spot, spot * Math.exp(Math.log(x / spot) / k)) : cdf(x));
    const kModel = kalmanish() && atModel;
    const days = Math.max(1, sessionsTo(exp) ?? Math.round(dteOf(exp) * 5 / 7));   // trading sessions to expiration, at least 1
    const out = [];
    for (const s0 of OFFERED) {
      if (s0.legs.some((l) => l.t === 'S')) continue;
      for (const ksets of strikeCombos(s0.id, ks, spot)) {
        for (const side of ['buy', 'sell']) {
          const sign = side === 'buy' ? 1 : -1;
          // defined risk: every sold call and every sold put is covered by a bought one
          if (['C', 'P'].some((t) => s0.legs.reduce((a, l) => a + (l.t === t ? l.q * sign : 0), 0) < 0)) continue;
          // the natural price (buy at the ask, sell at the bid) and each leg's bid/ask width as a share of its mid,
          // for the Natural, Spread and Max spread figures
          let nat = 0, exp0 = 0, expRv = 0, wide = 0, band = kModel ? 0 : null;
          const legs = s0.legs.map((l, i) => {
            const x = q(l.t, ksets[i]), r = l.q * sign, mid = (x.bid + x.ask) / 2;
            // at Model: Kalman filter, priced at the model: its error band (the legs' with their signs: one
            // expiration's contracts move together, like Premium's)
            if (band !== null && modelPx(x) !== null && x.band != null) band += r * x.band; nat += r * (r > 0 ? x.ask : x.bid); exp0 += r * ev0(l.t, ksets[i]);
            if (rv) expRv += r * bs(spot, ksets[i], T, rv, l.t);
            wide += (x.ask - x.bid) / mid / s0.legs.length;
            return { t: l.t, q: r, strike: ksets[i], cost: 0 };
          });
          // priced at the legs' entry prices added up (netPx)
          const net = netPx(s0.legs.map((l, i) => [l.q * sign, q(l.t, ksets[i])]), closed).entry;
          const a = analyze(legs, -net * 100);
          if (a.maxL === null || !(a.maxP === null || a.maxP > 0.5) || a.maxL > -0.5) continue;
          // reward for reward/risk: the best P/L with the underlying at most 10% a session up or down
          // (compounded) by expiration, so unlimited-profit strategies get a finite, comparable figure
          const lo = spot * RR_DOWN ** days, hi = spot * RR_UP ** days;
          const capP = Math.max(...[lo, hi, ...a.ks.filter((k) => k > lo && k < hi)].map((x) => pnlAt(legs, x, -net * 100)));
          const capped = a.maxP === null || capP < a.maxP - 0.005;
          // outlook: the P/L at expiration averaged over moves up (½ to 2 standard deviations) against the same
          // moves down, and against no move (a single point misses strategies that only pay on bigger moves)
          const avg = (dir) => [0.5, 1, 1.5, 2].reduce((t, m) => t + pnlAt(legs, spot * Math.exp(dir * m * sig), -net * 100), 0) / 4;
          const pu = avg(1), pd = avg(-1), p0 = pnlAt(legs, spot, -net * 100);
          // directional when the gap between up and down is at least a third of how much the moves change the P/L
          // in all (a long strangle a little off center pays more one way, but it is still a bet on movement)
          const swing = Math.abs(pu - p0) + Math.abs(pd - p0), tilt = swing / 3;
          const outlook = swing > 0.01 && pu - pd > tilt ? 'Bullish' : swing > 0.01 && pd - pu > tilt ? 'Bearish' : p0 >= (pu + pd) / 2 ? 'Neutral' : 'Volatile';
          // the move the price needs to reach the profit zone by expiration, in standard deviations (that
          // expiration's at-the-money IV over the time left): 0 when it's already in it
          const beMove = p0 > 0 ? 0 : a.be.length ? Math.min(...a.be.map((b) => Math.abs(Math.log(b / spot)))) / sig : Infinity;
          const { edges, win } = profitZones(legs, net, a);
          const popOf = (cf) => popOn(edges, win, cf);
          const pop = popOf(cdf);
          // whether any of the profit zone lies within the model's ±REACH_SD range of the price at expiration (the same
          // distribution as the chance of profit), so the scan can leave out candidates that only pay far from it
          const F = edges.map(cdf);
          for (let i = 1; i < F.length; i++) F[i] = Math.max(F[i], F[i - 1]);
          const near = win.some((w, i) => w && F[i] < REACH_HI && F[i + 1] > REACH_LO);
          // its uncertainty at Model: Kalman filter: half the change over the pace's error, with the moves' sampling error
          const popSd = rel > 0 ? Math.hypot((popOf(cdfAt(1 + rel)) - popOf(cdfAt(1 - rel))) / 2, Math.sqrt(pop * (1 - pop) / mq.length)) : null;
          band = band ? Math.abs(band) : null;
          out.push({ id: s0.id, side, exp, dte: sessionsTo(exp), ks: ksets, syms: s0.legs.map((l, i) => chain[l.t].get(ksets[i])), qs: legs.map((l) => l.q), name: nameOf(s0, side), outlook, net, nat, spr: (nat - net) * 100, sprPct: wide, maxP: a.maxP, maxL: a.maxL,
            rr: capP / -a.maxL, rrCap: capped, pop, popSd, band, beMove, near, ev: (exp0 - net) * 100, evIv: (exp0 - net) * 100, evRv: rv ? (expRv - net) * 100 : null,
            strikes: legs.map((l) => `${l.q > 0 ? '+' : '−'}${Math.abs(l.q) > 1 ? Math.abs(l.q) + '×' : ''}${l.strike}${l.t}`).join(' ') });
        }
      }
    }
    return out;
  }
  const dteIn = (dte, lim) => dte === null || ((lim.minDte == null || dte >= lim.minDte) && (lim.maxDte == null || dte <= lim.maxDte));
  // a column filter as typed: >=40, <=10, >5, <5, =3, 100..400 (both ends included; also 100-400 or 100 to 400),
  // ..30, 5.., or a number on its own (that value); $, %, σ, commas and spaces are ignored. null when empty, false
  // when it can't be read
  const FNUM = '(-?(?:\\d+\\.?\\d*|\\.\\d+))';
  const F_ONE = new RegExp(`^(>=|<=|>|<|=)?${FNUM}$`), F_RANGE = new RegExp(`^${FNUM}?(?:\\.\\.|-|to)${FNUM}?$`);
  function parseFilt(raw) {
    const s = raw.replace(/[\s$,%σ]/g, '').replace(/≥/g, '>=').replace(/≤/g, '<=').replace(/−/g, '-').replace(/[–—]/g, '..').toLowerCase();
    if (!s) return null;
    let m = F_ONE.exec(s);
    if (m) {
      const v = Number(m[2]), op = m[1] || '=';
      return { lo: op === '<' || op === '<=' ? null : v, hi: op === '>' || op === '>=' ? null : v, loX: op === '>', hiX: op === '<' };
    }
    m = F_RANGE.exec(s);
    if (!m || (m[1] === undefined && m[2] === undefined)) return false;
    let lo = m[1] === undefined ? null : Number(m[1]), hi = m[2] === undefined ? null : Number(m[2]);
    if (lo !== null && hi !== null && lo > hi) [lo, hi] = [hi, lo];
    return { lo, hi, loX: false, hiX: false };
  }
  const inFilt = (f, v) => v != null && !Number.isNaN(v) && (f.lo === null || (f.loX ? v > f.lo + 1e-9 : v >= f.lo - 1e-9)) && (f.hi === null || (f.hiX ? v < f.hi - 1e-9 : v <= f.hi + 1e-9));
  // each column's filter: the value it compares (a number, or text for the boxes that match what's typed in it)
  const FILT_OF = {
    rank: (r) => r.rank, name: (r) => r.name, exp: (r) => expLabel(r.exp), dte: (r) => r.dte, strikes: (r) => r.strikes,
    net: (r) => Math.abs(r.net), nat: (r) => Math.abs(r.nat), spr: (r) => r.spr, sprPct: (r) => r.sprPct * 100,
    maxP: (r) => (r.maxP === null ? Infinity : r.maxP), maxL: (r) => -r.maxL, rr: (r) => r.rr, beMove: (r) => r.beMove,
    pop: (r) => r.pop * 100, ev: (r) => r.ev,
  };
  const FILT_TEXT = new Set(['name', 'exp', 'strikes']);
  const filtBoxes = () => $('scRows').closest('table').querySelectorAll('input.sfin');
  // every filter typed under the columns ({ k, f } or { k, text }), the Outlook dropdown's, and the DTE range
  // (whole sessions) the scan downloads
  const scanLimits = () => {
    const fs = [];
    let minDte = null, maxDte = null;
    for (const inp of filtBoxes()) {
      const k = inp.dataset.f;
      if (FILT_TEXT.has(k)) { const t = inp.value.trim().toLowerCase(); if (t) fs.push({ k, text: t }); continue; }
      const f = parseFilt(inp.value);
      if (!f) continue;
      fs.push({ k, f });
      if (k === 'dte') {
        minDte = f.lo === null ? null : f.loX ? Math.floor(f.lo) + 1 : Math.ceil(f.lo - 1e-9);
        maxDte = f.hi === null ? null : f.hiX ? Math.ceil(f.hi) - 1 : Math.floor(f.hi + 1e-9);
      }
    }
    return { fs, minDte, maxDte, outlook: $('scOutlook').value };
  };
  const passes = (r, lim) => lim.fs.every((x) => (x.k === 'dte' ? dteIn(r.dte, lim) : x.text ? String(FILT_OF[x.k](r)).toLowerCase().includes(x.text) : inFilt(x.f, FILT_OF[x.k](r))));
  // the pool: the best SCAN_POOL by expected P/L at implied volatility, and the best by it at realized volatility
  function topOf(rs, rv) {
    const a = [...rs].sort((x, y) => y.evIv - x.evIv).slice(0, SCAN_POOL);
    if (!rv) return a;
    const keep = new Set(a);
    for (const r of [...rs].sort((x, y) => y.evRv - x.evRv).slice(0, SCAN_POOL)) keep.add(r);
    return [...keep];
  }
  // the fixed ranks, and the line under the scan saying how it's priced
  function finishScan(rows, inp) {
    const { und, exps, spot, closed, mb, rv, at } = inp;
    rows = topOf(rows, rv);
    // the fixed ranks: by expected P/L at implied volatility, and at realized volatility
    rows.sort((a, b) => b.evRv - a.evRv).forEach((r, i) => { r.rankRv = rv ? i + 1 : null; });
    rows.sort((a, b) => b.evIv - a.evIv).forEach((r, i) => { r.rankIv = i + 1; r.rank = r.rankIv; });
    sc.rows = rows;
    sc.rv = rv;
    let modeled = 0, quoted = 0;
    if (useModel(closed)) {
      for (const exp of exps) for (const x of Object.values(sc.qcache[und + exp] || {})) if (x.bid > 0 && x.ask > 0) { quoted++; if (x.model > 0) modeled++; }
    }
    const mkt = closed ? 'market closed: ' : '';
    sc.about = useModel(closed)
      ? `${und} over ${exps.length} expirations, ${mkt}priced at the model value from each contract's last trade in the ${mb?.session ? `${new Date(mb.session + 'T12:00:00Z').toLocaleDateString('en-US', { weekday: 'short', month: 'short', day: 'numeric', timeZone: 'UTC' })} ` : ''}session at ${und} $${spot.toFixed(2)} (${modeled.toLocaleString()} of ${quoted.toLocaleString()} quoted contracts; the mid for the rest), as of ${at}`
      : `${und} over ${exps.length} expirations, ${mkt}priced at the mid, quotes as of ${at}`;
    renderScan();
  }
  // the header's Pricing changed: the last scan again, from the quotes it downloaded
  function repriceScan() {
    const inp = sc.inputs;
    if (!inp || inp.und !== st.und || inp.run !== sc.run || !st.chain) return;
    const rows = [];
    for (const exp of inp.exps) {
      const quotes = sc.qcache[inp.und + exp];
      if (!quotes || !st.chain[exp]) continue;
      const spot = st.implied ? impliedSpot(st.chain[exp], quotes, exp) || inp.spot : inp.spot;     // an index: as the scan priced it
      rows.push(...scanExp(exp, quotes, spot, inp.closed, inp.rv));
    }
    finishScan(rows, inp);
  }
  function runScan() { return screening(runScan0); }
  async function runScan0() {
    if (!st.chain || !st.spot) return;
    const run = ++sc.run, und = st.und;
    let spot = st.spot;
    // the DTE range limits which expirations are downloaded (in trading sessions, as the DTE column)
    const lim = scanLimits();
    const exps = Object.keys(st.chain).sort().filter((e) => dteIn(sessionsTo(e), lim));
    if (!exps.length) { $('scStatus').textContent = `No ${und} expiration within that DTE range.`; return; }
    $('scRun').disabled = true; $('scStop').hidden = false;
    sc.qcache = {};                           // fresh quotes on every scan
    sc.inputs = null;
    let rows = [], done = 0, closed = false, mb = null, chains = {};
    // the clock, the minute bars and every expiration's chain in one download, all at the same time
    const until = await closedUntil(und);
    const fresh = exps.filter((e) => !(until && closedChains.get(`${und} ${e}`)?.until === until));
    await Promise.all([
      acct.api().clock().then((c) => { closed = c?.is_open === false; }, () => { /* unknown: open */ }),
      loadMinuteBars(und).then((x) => { mb = x; }, () => { mb = null; }),
      fresh.length ? acct.api().optionChains(und, fresh).then((x) => { chains = x; }, () => { /* each expiration on its own */ }) : null,
    ]);
    if (closed) { try { spot = (await loadSpot(und)) || spot; } catch (_) { /* keep the price we have */ } }
    await pricingReady(await engineMod());
    // the stock's realized volatility, from its 5-minute bars (the engine's, with the first expiration's filters)
    let rv = null;
    const keepTop = () => { if (rows.length > SCAN_POOL * 3) rows = topOf(rows, rv); };
    try {
      for (const exp of exps) {
        if (run !== sc.run || und !== st.und) return;
        $('scStatus').textContent = `Scanning ${und}: ${expLabel(exp)} (${++done} of ${exps.length})…`;
        const quotes = await loadQuotes(und, exp, chains[exp]);
        sc.qcache[und + exp] = quotes;
        if (run !== sc.run) return;
        if (st.implied) { spot = impliedSpot(st.chain[exp], quotes, exp) || spot; mb = flatBars(quotes, spot); }
        modelExp(st.chain[exp], quotes, spot, mb);
        await loadPaceBars(und);
        await kfExp(await engineMod(), st.chain[exp], quotes, spot, und, Date.now(), acct.api());
        if (rv === null) rv = kf.rv[und] ?? null;
        rows.push(...scanExp(exp, quotes, spot, closed, rv));
        keepTop();
        await new Promise((r) => setTimeout(r, 0));
      }
      const at = new Date().toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
      sc.inputs = { run, und, exps, spot, closed, mb, rv, at };
      finishScan(rows, sc.inputs);
    } catch (e) {
      if (run === sc.run) $('scStatus').textContent = `Scan failed: ${e.message || e}`;
    } finally {
      if (run === sc.run) { $('scRun').disabled = !st.chain; $('scStop').hidden = true; }
    }
  }
  // contracts you hold (+1 long, -1 short) or have an open order on (the sides: +1 buy, -1 sell)
  function mineMap() {
    const mine = new Map();
    const at = (sym) => { if (!mine.has(sym)) mine.set(sym, { held: 0, ord: new Set() }); return mine.get(sym); };
    for (const p of acct.positions() || []) if (OCC.test(p.symbol || '') && +p.qty) at(p.symbol).held = Math.sign(+p.qty);
    mine.sigs = new Set();      // the legs of each open order, to spot candidates already placed
    for (const o of acct.orders?.() || []) {
      const ls = o.legs?.length ? o.legs : [o];
      for (const l of ls) if (OCC.test(l.symbol || '')) at(l.symbol).ord.add(l.side === 'sell' ? -1 : 1);
      mine.sigs.add(orderSig(ls.map((l) => l.symbol), ls.map((l) => (l.side === 'sell' ? -1 : 1) * (o.legs?.length ? (+l.ratio_qty || 1) : 1))));
    }
    return mine;
  }
  // contracts and signed ratios (reduced), in a fixed order
  function orderSig(syms, qs) {
    const g = qs.reduce((a, q) => gcd(a, Math.round(Math.abs(q))), 0) || 1;
    return syms.map((x, i) => `${x}:${Math.round(qs[i]) / g}`).sort().join(',');
  }
  const mineKey = (m = mineMap()) => [...m].map(([x, v]) => `${x}:${v.held}:${[...v.ord].sort()}`).sort().join(',') + '|' + [...m.sigs].sort().join('|');
  // the filters, sort and conflict marks apply to the scanned pool as they change (no new scan)
  function renderScan() {
    const tbl = $('scRows').closest('table');
    const lim = scanLimits();
    // Combinations: priced at realized volatility swaps in that expected P/L and its rank
    const combo = $('scCombo').value, byRv = combo === 'rv' && !!sc.rv;
    for (const r of sc.rows) { r.rank = byRv ? r.rankRv : r.rankIv; r.ev = byRv ? r.evRv : r.evIv; }
    const k = sc.key, d = sc.dir;
    const val = (r) => (k === 'exp' ? r.exp : k === 'name' || k === 'strikes' || k === 'outlook' ? r[k] : k === 'maxL' ? r.maxL : k === 'conf' ? r.conf : r[k] ?? Infinity);
    const mine = mineMap();
    sc.mineKey = mineKey(mine);
    const occTxt = (sym) => { const m = OCC.exec(sym); return m ? `${+m[4] / 1000}${m[3]}` : sym; };
    const showMine = $('scMine').checked, showOver = $('scOverlap').checked, showFar = $('scFar').checked;
    let pool = sc.rows.filter((r) => passes(r, lim) && (!lim.outlook || r.outlook === lim.outlook) && (showFar || r.near));
    // best on every count: within each expiration, drop a candidate another one matches or beats on reward/risk,
    // breakeven move, max loss and spread, and beats on at least one
    if (combo === 'best') {
      const byExp = new Map();
      for (const r of pool) { if (!byExp.has(r.exp)) byExp.set(r.exp, []); byExp.get(r.exp).push(r); }
      const beats = (a, b) => a.rr >= b.rr - 1e-9 && a.beMove <= b.beMove + 1e-9 && a.maxL >= b.maxL - 1e-9 && a.spr <= b.spr + 1e-9
        && (a.rr > b.rr + 1e-9 || a.beMove < b.beMove - 1e-9 || a.maxL > b.maxL + 1e-9 || a.spr < b.spr - 1e-9);
      const best = new Set();
      for (const rs of byExp.values()) {
        // highest reward/risk first: only a candidate at least that high can beat one, and the ones kept so far
        // are enough to check (anything a dropped one beats, the candidate that beat it also beats)
        rs.sort((a, b) => b.rr - a.rr || a.beMove - b.beMove || b.maxL - a.maxL || a.spr - b.spr);
        const front = [];
        for (const r of rs) if (!front.some((f) => beats(f, r))) { front.push(r); best.add(r); }
      }
      pool = pool.filter((r) => best.has(r));
    }
    // conflicts with your account: buying a contract you have a sell order on (or selling one you have a buy
    // order on) is a wash Alpaca refuses; trading against a contract you hold closes it instead of opening
    for (const r of pool) {
      r.mine = [];
      r.open = mine.sigs.has(orderSig(r.syms, r.qs));
      r.syms.forEach((x, i) => {
        const m = mine.get(x), dir = Math.sign(r.qs[i]);
        if (!m) return;
        if (m.ord.has(-dir)) r.mine.push(`wash: ${occTxt(x)} ${dir > 0 ? 'sell' : 'buy'} order`);
        if (m.held === -dir) r.mine.push(`closes ${occTxt(x)} held`);
      });
    }
    if (!showMine) pool = pool.filter((r) => !r.mine.length);
    // conflicts between candidates, by their fixed rank in the scan: trading a contract the other way from a
    // higher-ranked candidate (both can't be open at once: the orders would wash)
    const used = new Map();     // contract -> { 1: rank of the first row buying it, -1: of the first selling it }
    const kept = [];
    for (const r of [...pool].sort((a, b) => a.rank - b.rank)) {
      let hit = null;
      r.syms.forEach((x, i) => { const u = used.get(x)?.[-Math.sign(r.qs[i])]; if (u && (hit === null || u < hit)) hit = u; });
      r.over = hit;
      if (hit && !showOver) continue;
      kept.push(r);
      r.syms.forEach((x, i) => { const u = used.get(x) || {}; u[Math.sign(r.qs[i])] ??= r.rank; used.set(x, u); });
    }
    for (const r of kept) r.conf = r.mine.length + (r.over ? 1 : 0);
    kept.sort((a, b) => { const x = val(a), y = val(b); return (x < y ? -1 : x > y ? 1 : 0) * d; });
    const rows = kept;
    const byRank = new Map(sc.rows.map((r) => [r.rank, r]));
    if (sc.about) {
      $('scStatus').textContent = !sc.rows.length ? 'No defined-risk candidates with live quotes.'
        : !rows.length ? `Nothing of ${sc.rows.length.toLocaleString()} candidates matches these filters (${sc.about}).`
        : `${byRv ? `Expected P/L and # at ${st.und}'s 20-day realized volatility, ${(sc.rv * 100).toFixed(0)}%. ` : combo === 'rv' ? `No realized volatility for ${st.und}: expected P/L at implied volatility. ` : ''}${!showOver ? `${kept.length.toLocaleString()} with no wash between them, from ` : ''}${pool.length.toLocaleString()} matching of ${sc.rows.length.toLocaleString()} candidates (${sc.about}).`;
    }
    for (const th of tbl.querySelectorAll('th')) {
      if (th.dataset.k === k) th.setAttribute('aria-sort', d > 0 ? 'ascending' : 'descending'); else th.removeAttribute('aria-sort');
    }
    const rowOf = (r) => {
      const over = r.over ? byRank.get(r.over) : null;
      const tag = over ? el('span', { class: 'sflag', text: `overlaps #${r.over}`, title: `Would wash with #${r.over}: ${over.name} · ${expLabel(over.exp)} · ${over.strikes}` }) : null;
      tag?.addEventListener('click', (e) => {
        e.stopPropagation();
        const at = rows.findIndex((x) => x.rank === r.over);
        if (at >= 0) more(at + 1);
        const to = $('scRows').querySelector(`tr[data-rank="${r.over}"]`), wrap = tbl.parentElement;
        if (to) { wrap.scrollTop = to.offsetTop - tbl.tHead.offsetHeight; to.focus({ preventScroll: true }); }
      });
      const tr = el('tr', { tabindex: '0', title: 'Load into the builder', 'data-rank': String(r.rank) },
        el('td', { class: 'num', text: String(r.rank) }),
        el('td', { text: r.name }), el('td', { text: r.outlook }), el('td', { text: expLabel(r.exp) }), el('td', { class: 'num', text: r.dte === null ? '–' : String(r.dte) }), el('td', { text: r.strikes }),
        el('td', { class: 'num', text: dcTxt(r.net) + (r.band ? ` ±${usd(r.band)}` : '') }),
        el('td', { class: 'num', text: dcTxt(r.nat) }),
        el('td', { class: 'num', text: usd(r.spr, 0) }),
        el('td', { class: 'num', text: (r.sprPct * 100).toFixed(0) + '%' }),
        el('td', { class: 'num gain', text: r.maxP === null ? 'Unlimited' : usd(r.maxP, 0) }),
        el('td', { class: 'num loss', text: usd(r.maxL, 0) }),
        el('td', r.rrCap ? { class: 'num', title: 'Reward capped at a 10% move per trading session, up or down, compounded to expiration', text: r.rr.toFixed(2) + '*' } : { class: 'num', text: r.rr.toFixed(2) }),
        el('td', { class: 'num', text: Number.isFinite(r.beMove) ? r.beMove.toFixed(2) + 'σ' : '–' }),
        el('td', { class: 'num', text: (r.pop * 100).toFixed(0) + '%' + (r.popSd ? ` ±${r.popSd < 0.005 ? '<1' : (r.popSd * 100).toFixed(0)}%` : '') }),
        el('td', { class: 'num ' + (r.ev >= 0 ? 'gain' : 'loss'), text: usd(r.ev, 0) + (r.band ? ` ±${usd(r.band * 100, 0)}` : '') }),
        el('td', {}, ...(r.open ? [el('span', { class: 'sflag', text: 'Open', title: 'You have an open order for this candidate' })] : []), ...r.mine.map((t) => el('span', { class: 'sflag mine', text: t })),
          ...(tag ? [tag] : [])));
      const go = () => loadCandidate(r);
      tr.addEventListener('click', go);
      tr.addEventListener('keydown', (e) => { if (e.key === 'Enter') go(); });
      return tr;
    };
    // every matching row, drawn a chunk at a time as the table scrolls near its end (thousands at once would stall the page)
    const more = (upTo) => {
      const n = $('scRows').children.length, to = Math.min(rows.length, Math.max(upTo || 0, n + SCAN_CHUNK));
      if (to > n) $('scRows').append(...rows.slice(n, to).map(rowOf));
    };
    $('scRows').replaceChildren();
    sc.more = () => { const w = tbl.parentElement; if (w.scrollTop + w.clientHeight >= w.scrollHeight - 400) more(); };
    more();
  }
  function loadCandidate(r) {
    const q = sc.qcache[st.und + r.exp];
    if (!q || !st.chain?.[r.exp]) return;
    st.pick = STRATEGIES.find((x) => x.id === r.id); st.side = r.side; store.set(PICK_KEY, r.id);
    st.exp = r.exp; st.quotes = q; $('sExp').value = r.exp;
    if (sc.inputs) st.closed = sc.inputs.closed;
    build(true);
    st.legs.forEach((l, i) => { if (l.t !== 'S') l.strike = r.ks[i]; });
    renderLegs(); update();     // the page stays where it is: the builder below updates in place
  }
  $('scRun').addEventListener('click', runScan);
  $('scRows').closest('table').parentElement.addEventListener('scroll', () => sc.more?.(), { passive: true });
  // a filter box that can't be read is marked, and left out until it can
  for (const inp of filtBoxes()) inp.addEventListener('input', () => { inp.classList.toggle('bad', !FILT_TEXT.has(inp.dataset.f) && parseFilt(inp.value) === false); if (sc.rows.length) renderScan(); });
  for (const id of ['scOutlook', 'scCombo', 'scMine', 'scOverlap', 'scFar']) $(id).addEventListener('input', () => { if (sc.rows.length) renderScan(); });
  $('scStop').addEventListener('click', () => { sc.run++; $('scStop').hidden = true; $('scRun').disabled = !st.chain; $('scStatus').textContent = 'Stopped.'; });
  for (const th of $('scRows').closest('table').querySelectorAll('th[data-k]')) {
    th.addEventListener('click', () => {
      sc.dir = sc.key === th.dataset.k ? -sc.dir : (['rank', 'name', 'outlook', 'exp', 'dte', 'strikes'].includes(th.dataset.k) ? 1 : -1);
      sc.key = th.dataset.k; renderScan();
    });
  }

  // ------------------------------------------------------------------ wiring
  $('sLoad').addEventListener('click', () => loadUnderlying($('sSym').value, null, true));
  $('sSym').addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); loadUnderlying($('sSym').value, null, true); } });
  $('sExp').addEventListener('change', () => { st.exp = $('sExp').value; loadExp(false); });
  $('sRequote').addEventListener('click', async () => {
    if (!st.und) return;
    try { st.spot = (await loadSpot(st.und)) || st.spot; } catch (_) { /* keep the old price */ }
    const und = st.und;
    loadRange(und).then((r) => { if (st.und === und && r) { st.range = r; draw(); } }).catch(() => {});
    loadExp(false);
  });
  $('sSideBuy').addEventListener('click', () => { if (st.side !== 'buy') { st.side = 'buy'; build(false); } });
  $('sSideSell').addEventListener('click', () => { if (st.side !== 'sell') { st.side = 'sell'; build(false); } });
  $('sQty').addEventListener('change', () => { const q = Math.round(Number($('sQty').value)); st.qty = q >= 1 && q <= 1000 ? q : 1; $('sQty').value = st.qty; update(); });
  $('sShowPos').addEventListener('change', () => { st.showPos = $('sShowPos').checked; fillSymbols(); update(); });
  $('sReset').addEventListener('click', () => build(true));
  $('sStrikeDn').addEventListener('click', () => stepAll(-1));
  $('sStrikeUp').addEventListener('click', () => stepAll(1));
  $('sOrder').addEventListener('click', placeOrder);
  $('sEditStop').addEventListener('click', stopEditing);
  // the limit takes each keystroke (quote updates never change it: see sample)
  $('sLimit').addEventListener('input', () => {
    const n = nets(st.legs, true);
    const v = Number($('sLimit').value);
    if (n.mid === null || $('sLimit').value === '' || !(v >= 0)) return;
    st.limit = fromShown(Math.round(v * 100) / 100, n); st.limitAuto = null;
    update();
  });
  $('sLimit').addEventListener('change', setLimitFromInput);
  $('sLimit').addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); $('sLimit').blur(); setLimitFromInput(); } });
  $('sLimitMid').addEventListener('click', () => { const n = nets(); if (n.mid !== null) { st.limit = n.mid; st.limitAuto = null; } update(); });
  $('sLimitModel').addEventListener('click', () => { const n = nets(); if (n.model !== null) { st.limit = Math.round(n.model * 100) / 100; st.limitAuto = null; } update(); });
  box.addEventListener('pointerdown', (e) => { if (e.target.closest('.js-plotly-plot')) dragging = true; });
  addEventListener('pointerup', () => { if (dragging) { dragging = false; } }, true);
  const redraw = () => { if (drawn) update(); };
  new MutationObserver(redraw).observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
  matchMedia('(prefers-color-scheme: dark)').addEventListener('change', redraw);

  const TAB = 'explorer';
  return {
    /** Add the explorer as a tab of a freshly drawn report (before its script runs, so the report's own
     *  tab switching picks it up): just before "Method & data checks", or last. The panel keeps its state
     *  across report redraws. */
    mount(root) {
      const nav = root.querySelector('nav');
      const first = root.querySelector('section.tab');
      if (!nav || !first) return;
      const a = el('a', { href: '#' + TAB, 'data-tab': TAB, text: 'Strategy explorer' });
      const notesA = nav.querySelector('a[data-tab="notes"]');
      const links = nav.querySelectorAll('a[data-tab]');
      if (notesA) notesA.before(a); else if (links.length) links[links.length - 1].after(a); else return;
      const sec = el('section', { id: TAB, class: 'tab' }, el('h2', { text: 'Strategy explorer' }), box);
      box.hidden = false;
      const notes = root.querySelector('section.tab#notes');
      if (notes) notes.before(sec); else [...root.querySelectorAll('section.tab')].pop().after(sec);
      restoreScroll();
      // the symbol lists only while the explorer's tab shows (switching to it fills them, see shown)
      requestAnimationFrame(() => { if (box.offsetParent !== null) fillSymbols(); });
    },
    /** Open order `id` in the explorer to change it (the Orders tab's Explore button). False
     *  when the explorer can't show it (not an opening order, or legs in several expirations). */
    edit(id) {
      const x = openingOrders().find((o) => o.id === id);
      if (!x || x.exps.length > 1) return false;
      st.pendingEdit = x.und;
      document.querySelector('#report nav a[data-tab="' + TAB + '"]')?.click();
      (async () => {
        try {
          if (st.und !== x.und) { $('sSym').value = x.und; await loadUnderlying(x.und); }
          if (st.und === x.und) await loadOrder(x, 'edit');
        } finally { st.pendingEdit = null; }
        box.scrollIntoView({ block: 'start' });
      })();
      return true;
    },
    /** The header's Pricing changed (pricing.mode, from `prev`): the scan and the builder again, with no new
     *  download. A limit that was only following the entry price follows the new one. */
    repriced(prev) {
      // nothing to redo where the method stays the same (Auto and Model while the market is closed)
      const same = (closed) => PRICINGS.includes(prev) && (prev === 'model' || (prev === 'auto' && !!closed)) === useModel(closed);
      if (!same(sc.inputs?.closed)) repriceScan();
      if (same(st.closed)) return;
      if (st.showPos) renderPositions(false);
      if (!st.chain) return;
      const n = nets();
      if (st.limitAuto !== null && st.limitAuto !== undefined && st.limit === st.limitAuto && n.entry !== null) st.limit = st.limitAuto = n.entry;
      update();
    },
    /** The header's Model changed (model.mode): the model values again from what's already downloaded (the
     *  builder's expiration and the last scan), then the scan and the builder. */
    async remodeled() {
      // the stock's moves were the other Model's
      for (const k of Object.keys(kf.pace)) delete kf.pace[k];
      fillFactors();
      renderBands();
      const mod = await engineMod();
      await pricingReady(mod);
      if (st.chain?.[st.exp] && st.spot && st.quotes) {
        modelExp(st.chain[st.exp], st.quotes, st.spot, st.mb);
        await loadPaceBars(st.und);
        await kfExp(mod, st.chain[st.exp], st.quotes, st.spot, st.und, Date.now(), acct.api());
      }
      const inp = sc.inputs;
      if (inp && inp.und === st.und && st.chain) {
        for (const exp of inp.exps) {
          const quotes = sc.qcache[inp.und + exp];
          if (!quotes || !st.chain[exp]) continue;
          // (an index: each expiration at its own implied price, as the scan priced it)
          const spot = st.implied ? impliedSpot(st.chain[exp], quotes, exp) || inp.spot : inp.spot;
          modelExp(st.chain[exp], quotes, spot, st.implied ? flatBars(quotes, spot) : inp.mb);
          await kfExp(mod, st.chain[exp], quotes, spot, inp.und, Date.now(), acct.api());
        }
      }
      if (useModel(sc.inputs?.closed)) repriceScan();
      if (!useModel(st.closed)) return;
      if (st.showPos) renderPositions(false);
      if (!st.chain) return;
      const n = nets();
      if (st.limitAuto !== null && st.limitAuto !== undefined && st.limit === st.limitAuto && n.entry !== null) st.limit = st.limitAuto = n.entry;
      update();
    },
    /** The header's Feed changed (feed.mode): the MA and bands from the new feed's bars. The rest of the explorer's
     *  downloads use it from their next one on. */
    async refed() {
      if (st.und) { await loadBands([st.und]); renderBands(); if (st.chain) draw(); }
      if ($('sSetupsL').open) fillSetups();
    },
    /** The symbols the explorer offers (for the Backtesting tab's chips, so both list the same): held and with open
     *  orders, then Cboe's most active options ({symbols: [{symbol, volume}], when}) without those. */
    async heldSymbols() { return (await heldOf()).held; },
    activeSymbols: (held) => activeOf(held),
    /** A symbol chip's tooltip: the asset's name, as on the explorer's chips. */
    nameChip: (b, sym) => nameChip(b, sym),
    /** The report switched to tab `id`. */
    shown(id) {
      if (id !== TAB) return;
      restoreScroll();
      fillSymbols();
      if (!st.und && !st.pendingEdit) {
        build();
        fillSymbols().then((held) => { if (!st.und && !st.pendingEdit && held.length) { $('sSym').value = held[0]; loadUnderlying(held[0]); } });
        return;
      }
      requestAnimationFrame(update);
    },
  };
}
