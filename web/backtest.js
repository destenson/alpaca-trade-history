// The Backtesting tab: the header Model's stock model replayed bar by bar over the last trading days of a symbol,
// against what its price then did. The engine does the work (engine/src/backtest.rs, through the model interface in
// engine/src/stockmodel.rs), one trading day at a time, every day asked at once and split over its workers (one per CPU core but one), so the charts fill in as the days come in;
// this file downloads the bars, keeps each finished day's forecasts for the page's life, and draws the answer.

import { INTRADAY_DAYS } from './data.js';
import { model, feed } from './strategies.js';
import { isTradingDay, prevTradingDay, nyDay, nyAt, REGULAR_OPEN, REGULAR_CLOSE } from './hours.js';

const TAB = 'backtest';
/** The bars each timeframe a model reads (the engine's backtest::TIMEFRAMES ids) is downloaded as. */
const SRC = { '5m': '5Min', '15m': '15Min', '1h': '1Hour' };
/** Each timeframe the tab backtests on (the engine's backtest::TIMEFRAMES): its bar in minutes (0: a session), its chip, its bars in a full session,
 *  and its Period choices in trading days (the first the default). The engine makes their bars from the ones the
 *  model reads, so a longer timeframe downloads nothing else, just more days of them. */
const TFS = {
  '5m': { mins: 5, label: '5m', per: 78, periods: [1, 5, 10, 20] },
  '15m': { mins: 15, label: '15m', per: 26, periods: [5, 10, 20, 40] },
  '1h': { mins: 60, label: '1h', per: 7, periods: [10, 20, 40, 60] },
  '2h': { mins: 120, label: '2h', per: 4, periods: [20, 40, 60, 120] },
  '4h': { mins: 240, label: '4h', per: 2, periods: [40, 60, 120, 250] },
  '1d': { mins: 0, label: 'Daily', per: 1, periods: [60, 120, 250] },
};
/** How often the charts are drawn again while a replay is still coming in. */
const DRAW_MS = 1500;
/** The daily closes a model gets, in calendar days before the stretch (the app downloads 150 for the fair value). */
const DAILY_DAYS = 150;
/** The tab's own choices (timeframe, forecast ahead, each timeframe's period), kept in this browser. */
const KEY = 'alpaca-analyzer.backtest';
const TICKER = /^[A-Z][A-Z0-9.]{0,9}$/;

const $ = (id) => document.getElementById(id);
function el(tag, attrs = {}, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) if (k === 'text') e.textContent = v; else if (v != null) e.setAttribute(k, v);
  e.append(...kids);
  return e;
}

/** A chart's time axis without nights, weekends and holidays: `times` are New York wall-clock text, oldest first
 *  ("YYYY-MM-DD HH:MM", or "YYYY-MM-DD" for daily bars: `daily`, which leaves the nights in). */
export function timeAxis(times, daily = false) {
  const breaks = [{ bounds: ['sat', 'mon'] }, ...(daily ? [] : [{ bounds: [16.01, 9.5], pattern: 'hour' }])];
  if (times.length) {
    const hol = [];
    for (let d = times[0].slice(0, 10), end = times[times.length - 1].slice(0, 10); d < end;) {
      const n = new Date(d + 'T12:00:00Z'); n.setUTCDate(n.getUTCDate() + 1); d = n.toISOString().slice(0, 10);
      const wd = n.getUTCDay();
      if (wd > 0 && wd < 6 && !isTradingDay(d)) hol.push(d);
    }
    // intraday: only the holiday's session hours, as Plotly draws lines backwards across breaks that overlap (the
    // hour pattern already takes out 16:01 to 9:30)
    if (hol.length) breaks.push(daily ? { values: hol, dvalue: 864e5 } : { values: hol.map((d) => `${d} 09:30`), dvalue: (16.01 - 9.5) * 36e5 });
  }
  return { type: 'date', rangebreaks: breaks, hoverformat: daily ? '%a %b %-d' : '%a %b %-d, %H:%M' };
}

/** `acct`: api() (the Alpaca client), engine() (the compiled engine), call(which, req, stale) (the backtest workers), workers (how many),
 *  traded() (every symbol in the trade history), explorer (the Strategy explorer, for its symbol lists). */
export function initBacktest(acct) {
  const box = $('bt');
  if (!box) return { mount() {}, shown() {}, remodeled() {}, refed() {} };
  let saved = {};
  try { saved = JSON.parse(localStorage.getItem(KEY) || '{}') || {}; } catch (_) { /* none */ }
  const st = { sym: null, tf: TFS[saved.tf] ? saved.tf : null, tfs: null, run: 0, answer: null, unavailable: null };
  // each timeframe's period (the one saved before there were timeframes was the 5-minute one's)
  const periods = { ...(saved.period ? { '5m': saved.period } : {}), ...(saved.periods || {}) };
  // Forecast ahead as picked (on daily bars, made at the session's close, "To the session's close" shows as 6 bars)
  st.ahead = ['1', '2', '4', '6', '12', 'close'].includes(saved.ahead) ? saved.ahead : $('bAhead').value;
  const save = () => { try { localStorage.setItem(KEY, JSON.stringify({ tf: st.tf, ahead: st.ahead, periods })); } catch (_) { /* storage unavailable */ } };
  // the Period choices of the timeframe picked, and Forecast ahead's
  function fillPeriods() {
    const t = TFS[st.tf] || TFS['5m'], sel = $('bPeriod');
    const want = t.periods.map(String).includes(String(periods[st.tf])) ? String(periods[st.tf]) : String(t.periods[0]);
    if ([...sel.options].map((o) => o.value).join() !== t.periods.join()) {
      sel.replaceChildren(...t.periods.map((n) => el('option', { value: String(n), text: n === 1 ? 'Last trading day' : `Last ${n} trading days` })));
    }
    sel.value = want;
    const closeOpt = $('bAhead').querySelector('option[value="close"]');
    closeOpt.hidden = closeOpt.disabled = st.tf === '1d';
    $('bAhead').value = st.tf === '1d' && st.ahead === 'close' ? '6' : st.ahead;
  }
  fillPeriods();
  // each finished trading day's forecasts: symbol|model|timeframe|feed|day -> points (a day still trading isn't kept)
  const days = new Map();
  let sec = null, tiles = null;
  const cards = {};

  // ------------------------------------------------------------------ symbols
  function chip(s, title = '') {
    const b = el('button', { type: 'button', class: 'chip small', text: s });
    if (title) b.title = title;
    acct.explorer.nameChip(b, s);
    b.setAttribute('aria-pressed', String(s === st.sym));
    b.addEventListener('click', () => { $('bSym').value = s; load(s); });
    return b;
  }
  let fillRun = 0;
  async function fillSymbols() {
    const run = ++fillRun;
    const held = await acct.explorer.heldSymbols().catch(() => []);
    if (run !== fillRun) return held;
    $('bHeld').replaceChildren(...held.map((s) => chip(s)));
    $('bHeldL').hidden = !held.length;
    const traded = (acct.traded() || []).filter((s) => TICKER.test(s) && !held.includes(s)).sort();
    $('bTraded').replaceChildren(...traded.map((s) => chip(s)));
    $('bTradedL').hidden = !traded.length;
    acct.explorer.activeSymbols(held).then(({ symbols, when }) => {
      if (run !== fillRun) return;
      $('bActive').replaceChildren(...symbols.map(({ symbol: s, volume }) => chip(s, `${(+volume).toLocaleString()} contracts in Cboe's most active options${when ? `, updated ${when}` : ''}`)));
      $('bActiveL').hidden = !symbols.length;
    }).catch(() => {});
    return held;
  }
  const markChips = () => box.querySelectorAll('#bHeld button.chip, #bActive button.chip, #bTraded button.chip').forEach((c) => c.setAttribute('aria-pressed', String(c.firstChild.textContent === st.sym)));
  function fillTfs() {
    const tfs = st.tfs || [];
    $('bTfs').parentElement.hidden = !tfs.length;
    $('bTfs').replaceChildren(...tfs.map((id) => {
      const b = el('button', { type: 'button', class: 'chip small', text: TFS[id]?.label || id, 'aria-pressed': String(id === st.tf) });
      b.addEventListener('click', () => { if (st.tf === id) return; st.tf = id; fillPeriods(); save(); fillTfs(); if (st.sym) load(st.sym); });
      return b;
    }));
  }

  // ------------------------------------------------------------------ the replay
  const status = (t, err = false) => { $('bStatus').textContent = t; $('bStatus').classList.toggle('err', err); };
  // the last `n` trading days up to today (today only once its regular session has opened)
  function lastDays(n) {
    const now = Date.now();
    let d = nyDay(now);
    if (!isTradingDay(d) || now < nyAt(d, REGULAR_OPEN)) d = prevTradingDay(d);
    const out = [d];
    while (out.length < n) out.unshift(prevTradingDay(out[0]));
    return out;
  }
  async function load(sym) {
    sym = String(sym || '').trim().toUpperCase();
    if (!TICKER.test(sym)) { status('Type a stock symbol.', true); return; }
    st.sym = sym;
    markChips();
    const run = ++st.run;
    const api = acct.api();
    const mod = await acct.engine().catch(() => null);
    if (!api || !mod) { status('Analyze your account first: the backtest downloads bars with your keys.', true); return; }
    const mid = model.mode, fd = feed.mode;
    // what the model can be replayed on: asked with no bars first, for its timeframes (and whether it can be at all)
    let first;
    const now0 = new Date().toISOString();
    try { first = await acct.call(0, { model: mid, tf: st.tf, from: now0, to: now0 }); }
    catch (e) { if (run === st.run) status(e.message, true); return; }
    if (run !== st.run) return;
    st.tfs = (first.tfs || []).filter((id) => TFS[id]);
    if (!st.tfs.includes(st.tf)) { st.tf = st.tfs.includes(first.bars_tf) ? first.bars_tf : st.tfs[0] || null; fillPeriods(); }
    fillTfs();
    const tf = st.tf, src = first.bars_tf;
    const ds = lastDays(+$('bPeriod').value);
    const from = nyAt(ds[0], REGULAR_OPEN);
    if (first.unavailable) { st.unavailable = first.unavailable; st.answer = null; status(first.unavailable); render(); return; }
    st.unavailable = null;
    status(`Downloading ${sym}'s bars…`);
    let bars, daily;
    try {
      const r = await api.stockBars([sym], SRC[src], new Date(from - INTRADAY_DAYS * 864e5).toISOString());
      bars = (r.bars[sym] || []).map((b) => ({ t: b.t, c: b.c }));
      daily = (await api.dailyBars([sym], new Date(from - DAILY_DAYS * 864e5).toISOString()))[sym] || [];
    } catch (e) { if (run === st.run) status(`Couldn't download ${sym}'s bars: ${e.message}`, true); return; }
    if (run !== st.run) return;
    if (!bars.length) { status(`No ${src} bars for ${sym}.`, true); st.answer = null; render(); return; }
    const pts = [];
    const lastT = Date.parse(bars[bars.length - 1].t);
    // the scoring takes only the bars from the stretch on
    const scored = bars.filter((x) => Date.parse(x.t) >= from);
    let drawn = 0;
    // every day not kept yet is asked for at once, split into enough pieces of its session for every backtest worker
    // to have one (a piece's forecasts are those of the bars starting in it, so the pieces make the same day), and
    // taken in order as they finish
    const stale = () => run !== st.run;
    const mins = TFS[tf]?.mins || 0, per = TFS[tf]?.per || 1;
    const pieces = Math.max(1, Math.min(per, Math.ceil((acct.workers || 1) / ds.length)));
    const asked = ds.map((day) => {
      if (days.has([sym, mid, tf, fd, day].join('|'))) return null;
      const a = nyAt(day, REGULAR_OPEN), b = nyAt(day, REGULAR_CLOSE);
      const dayBars = bars.filter((x) => { const t = Date.parse(x.t); return t > a - INTRADAY_DAYS * 864e5 - 864e5 && t < b; });
      const cut = (j) => (j === pieces ? b : a + Math.round((j * per) / pieces) * mins * 6e4);
      const calls = [];
      for (let j = 0; j < pieces; j++) {
        calls.push(acct.call(0, { model: mid, tf, window_days: INTRADAY_DAYS, from: new Date(cut(j)).toISOString(), to: new Date(cut(j + 1)).toISOString(), bars: dayBars, daily }, stale));
      }
      const all = Promise.all(calls).then((outs) => outs.flatMap((o) => o.points || []));
      all.catch(() => {});
      return all;
    });
    for (let i = 0; i < ds.length; i++) {
      const day = ds[i];
      const k = [sym, mid, tf, fd, day].join('|');
      let p = days.get(k);
      if (!p) {
        status(`Replaying the model on ${sym}: day ${i + 1} of ${ds.length}…`);
        const b = nyAt(day, REGULAR_CLOSE);
        try { p = await asked[i]; }
        catch (e) { if (run === st.run) status(e.message, true); return; }
        if (run !== st.run) return;
        if (lastT >= b) days.set(k, p);   // the day is over in the bars: its forecasts won't change
      }
      pts.push(...p);
      // drawn after each day while that's quick, then every DRAW_MS (scoring a long stretch takes a moment)
      const last = i + 1 === ds.length;
      if (pts.length && (last || Date.now() - drawn >= DRAW_MS)) {
        await score(run, sym, scored, pts, last ? null : `Replaying the model on ${sym}: day ${i + 2} of ${ds.length}…`, tf, src);
        drawn = Date.now();
      }
      if (run !== st.run) return;
    }
    if (!pts.length) { status(`Not enough bars to replay the model on ${sym}.`, true); st.answer = null; render(); }
  }
  // score the forecasts so far and draw them; `more`: the status while more days are coming
  async function score(run, sym, bars, pts, more, tf, src) {
    let s;
    try { s = await acct.call(1, { tf, bars_tf: src, bars, points: pts, ahead: $('bAhead').value === 'close' ? 'close' : +$('bAhead').value }); }
    catch (e) { if (run === st.run) { st.answer = null; status(more || e.message, !more); render(); } return; }
    if (run !== st.run) return;
    st.answer = { ...s, sym, bars, pts, src, ahead: $('bAhead').value };
    const d0 = s.closes[0]?.[0]?.slice(0, 10), d1 = s.closes[s.closes.length - 1]?.[0]?.slice(0, 10);
    // (with the years when the stretch crosses one)
    const yrs = d0?.slice(0, 4) !== d1?.slice(0, 4);
    const fmt = (d) => new Date(d + 'T12:00:00Z').toLocaleDateString(undefined, { weekday: 'short', month: 'short', day: 'numeric', ...(yrs ? { year: 'numeric' } : {}), timeZone: 'UTC' });
    status(more || `${sym}: ${s.stats.n.toLocaleString()} forecasts on ${s.tf === '1d' ? 'daily' : s.tf} bars, ${fmt(d0)}${d1 !== d0 ? ` to ${fmt(d1)}` : ''}, by the header's Model, each from only the bars before it.`);
    render();
  }
  // a new Forecast ahead only scores again (the forecasts cover every horizon)
  async function rescore() {
    const a = st.answer;
    save();
    if (!a) return;
    await score(st.run, a.sym, a.bars, a.pts, null, a.tf, a.src);
  }

  // ------------------------------------------------------------------ the tiles and charts
  const tok = (n) => getComputedStyle(document.documentElement).getPropertyValue('--' + n).trim();
  function rgba(hex, a) {
    const m = /^#?([0-9a-f]{6})$/i.exec(hex.trim());
    if (!m) return hex;
    const v = parseInt(m[1], 16);
    return `rgba(${v >> 16},${(v >> 8) & 255},${v & 255},${a})`;
  }
  // the report's own chart look (engine/templates/report.html, layoutFor)
  function layout(l) {
    const axis = (x) => ({ gridcolor: tok('grid'), linecolor: tok('axis'), zerolinecolor: tok('axis'), tickfont: { color: tok('muted'), size: 11 },
      title: { font: { color: tok('ink-2'), size: 12 } }, automargin: true, showline: false, ...x, ...(x?.title ? { title: { font: { color: tok('ink-2'), size: 12 }, ...x.title } } : {}) });
    return { paper_bgcolor: 'rgba(0,0,0,0)', plot_bgcolor: 'rgba(0,0,0,0)', font: { family: 'system-ui, -apple-system, Segoe UI, sans-serif', color: tok('ink'), size: 12 },
      legend: { orientation: 'h', y: 1.02, yanchor: 'bottom', x: 0, font: { color: tok('ink-2'), size: 12 } },
      hoverlabel: { bgcolor: tok('surface'), bordercolor: tok('axis'), font: { color: tok('ink'), size: 12 } },
      ...l, xaxis: axis(l.xaxis), yaxis: axis(l.yaxis) };
  }
  const line = (y, color) => ({ type: 'line', xref: 'paper', x0: 0, x1: 1, y0: y, y1: y, line: { color, width: 1, dash: 'dot' } });
  function plot(id, data, l) {
    const d = cards[id]?.querySelector('.plot');
    if (!d || typeof Plotly === 'undefined' || d.offsetParent === null) return;
    Plotly.react(d, data, layout(l), { displaylogo: false, responsive: true, modeBarButtonsToRemove: ['lasso2d', 'select2d', 'autoScale2d'] });
  }
  function tile(label, value, sub, tip) {
    return el('div', { class: 'tile' }, el('div', { class: 'tl', 'data-tip': tip, tabindex: '0', text: label }), el('div', { class: 'tv', text: value }), el('div', { class: 'td', text: sub }));
  }
  const pct = (x, d = 0) => (x == null ? '–' : `${(x * 100).toFixed(d)}%`);
  function render() {
    if (!sec) return;
    const a = st.answer, show = !!a && !st.unavailable;
    tiles.hidden = !show;
    for (const c of Object.values(cards)) c.hidden = !show;
    if (show) cards.tod.hidden = !(a.by_time || []).length;
    if (!show || sec.offsetParent === null) return;
    const s = a.stats, tf = a.tf, close = a.ahead === 'close', daily = tf === '1d', tfName = daily ? 'daily' : tf;
    const aheadTxt = close ? 'to the session\'s close' : daily ? `${a.ahead} trading days ahead`
      : tf.endsWith('m') ? `${a.ahead} bars (${a.ahead * parseInt(tf, 10)} minutes) ahead` : `${a.ahead} ${tf} bars ahead`;
    const skill = s.rms0 > 0 ? s.rms / s.rms0 - 1 : null;
    tiles.replaceChildren(
      tile('Inside ±1σ', pct(s.in1), `ideal 68% · ${s.n.toLocaleString()} forecasts`, 'The share of outcomes that landed inside the forecast\'s ±1σ band (between its 16th and 84th percentiles). A well-sized band holds 68%.'),
      tile('Inside ±2σ', pct(s.in2), 'ideal 95%', 'The share of outcomes inside the ±2σ band (between its 2.3rd and 97.7th percentiles). A well-sized band holds 95%.'),
      tile('Band size', s.size.toFixed(2), `ideal 1.00${Math.abs(s.size - 1) < 0.05 ? '' : s.size > 1 ? ' · above: the band is too narrow' : ' · below: the band is too wide'}`, 'The standard deviation of the errors, each in its own forecast\'s σ (half the ±1σ band\'s width). 1 means the bands are the right width.'),
      tile('Bias', `${s.bias >= 0 ? '+' : '−'}${Math.abs(s.bias).toFixed(2)}σ`, 'ideal 0', 'The average error in σ: positive means the price tended to end above the forecast\'s center, negative below it.'),
      tile('Error vs no move', skill == null ? '–' : `${skill > 0 ? '+' : skill < 0 ? '−' : ''}${Math.abs(skill * 100).toFixed(1)}%`, `RMS error ${pct(s.rms, 2)} vs ${pct(s.rms0, 2)}`, 'The root mean square error of the forecast\'s center against assuming the price stays where it was, as a share of the latter. Negative: the center beats no move.'),
      tile('Direction right', pct(s.dir), `of ${s.called.toLocaleString()} forecasts that called a move`, 'Of the forecasts whose center was above or below the price then, the share whose outcome moved the same way.'));
    const sub = (id, t) => { cards[id].querySelector('.sub').textContent = t; };
    sub('price', close
      ? `Each ${tfName} close (solid) and the session's close (stepped), against the ±1σ and ±2σ bands of the forecast of the session's close made at each bar, at the time it was made. Circled: sessions' closes outside ±2σ.`
      : `Each ${tfName} close (solid) against the model's forecasts ${a.ahead} bars ahead, one made at every bar, each spreading out from the price it was made at toward its target: the cloud is darker where the forecasts put more chance, and turns orange where several overlap on the same prices. The latest ones run past the last close. Circled: closes outside the ±2σ of the forecast made ${a.ahead} bars earlier.`);
    sub('err', `Each outcome minus its forecast's center, ${aheadTxt}, in units of the forecast's σ. Dotted lines at ±1σ and ±2σ; red bars land outside ±2σ.`);
    const rs = a.rolling_sessions || 1, rn = rs * (TFS[tf]?.per || 1);
    cards.cov.querySelector('h3').textContent = rs === 1 ? 'Band coverage, rolling one session' : `Band coverage, rolling ${rs} sessions`;
    sub('cov', `The share of the last ${rs === 1 ? 'session\'s' : `${rs} sessions'`} worth of forecasts (${rn}) whose outcome landed inside each band (fewer at the start). A good band stays near its dotted line: 68% for ±1σ, 95% for ±2σ.`);
    sub('ahead', `The root mean square error of the forecast's center, 1 to 12 bars ahead, against assuming no move. Below the dotted line, the model's center adds something.`);
    sub('hist', `The errors ${aheadTxt}, in σ, against a normal curve. Wider than the curve: the bands are too narrow; fat tails: moves the model doesn't expect.`);
    sub('covAhead', `The share of forecasts whose outcome landed inside each band, 1 to 12 bars ahead. A good band stays near its dotted line at every distance: 68% for ±1σ, 95% for ±2σ.`);
    sub('calib', `The share of outcomes ${aheadTxt} inside each level's band, from 10% to 98%, each band read between the forecast's own percentiles. A well-sized forecast sits on the dotted diagonal; below it, the bands are too narrow; above, too wide.`);
    sub('tod', `The share of forecasts ${aheadTxt} whose outcome landed inside each band, by the half hour of the session each was made in (named by the half hour's end, New York time). Dotted: 68% for ±1σ, 95% for ±2σ.`);
    sub('vol', `The forecasts ${aheadTxt} in thirds by their own σ, from the calmest to the busiest, and the share of each third whose outcome landed inside each band. Dotted: 68% for ±1σ, 95% for ±2σ.`);
    sub('brk', `The forecasts ${aheadTxt} whose target is in the session they were made in, against those whose target is past a night's break, and the share of each whose outcome landed inside each band. Dotted: 68% for ±1σ, 95% for ±2σ.`);
    const ink = tok('ink'), s1 = tok('series-1'), s2 = tok('series-2'), loss = tok('loss'), muted = tok('muted');
    const fc = a.fc, xs = fc.map((f) => (close ? f.made : f.at));
    // the bands: forecasts of the session's close, a session at a time (a cloud doesn't bridge the nights); forecasts
    // some bars ahead, one cloud of every bar's forecast from when it was made, so each starts on the price it was
    // made at instead of trailing the price by the bars ahead
    const bands = [];
    let shown = fc.map((f, i) => i);
    if (close) {
      for (const [lo, hi, alpha, name] of [[0, 4, 0.10, '±2σ'], [1, 3, 0.20, '±1σ']]) {
        let first = true;
        for (const day of [...new Set(xs.map((x) => x.slice(0, 10)))]) {
          const ix = xs.map((x, i) => (x.startsWith(day) ? i : -1)).filter((i) => i >= 0);
          bands.push({ type: 'scatter', mode: 'lines', x: ix.map((i) => xs[i]), y: ix.map((i) => fc[i].q[lo]), line: { width: 0 }, hoverinfo: 'skip', showlegend: false, legendgroup: name },
            { type: 'scatter', mode: 'lines', x: ix.map((i) => xs[i]), y: ix.map((i) => fc[i].q[hi]), line: { width: 0 }, fill: 'tonexty', fillcolor: rgba(s1, alpha), name, legendgroup: name, showlegend: first, hoverinfo: 'skip' });
          first = false;
        }
      }
    } else {
      shown = shown.filter((i) => fc[i].path && fc[i].path.length);
      // the scored forecasts', then the latest bars', whose outcomes are still ahead (past the last close)
      const fans = [...shown.map((i) => fc[i]), ...(a.pending || []).filter((f) => f.path && f.path.length)];
      // every bar's fan as a density: at each bar ahead, each fan's lognormal (centered on its median, its σ half the
      // ±1σ band's width in log terms) summed over the fans that reach that bar, on a grid of prices, so the cloud
      // fades smoothly toward its edges and grows denser where fans overlap
      const cols = [...new Set(fans.flatMap((f) => f.path.map((p) => p[0])))].sort();
      const at = new Map(cols.map((c, k) => [c, k]));
      let lo = Infinity, hi = -Infinity;
      for (const f of fans) for (const p of f.path) { lo = Math.min(lo, p[1][0]); hi = Math.max(hi, p[1][4]); }
      for (const c of a.closes) { lo = Math.min(lo, c[1]); hi = Math.max(hi, c[1]); }
      const ROWS = 200, ys = Array.from({ length: ROWS }, (_, r) => lo + ((hi - lo) * r) / (ROWS - 1));
      const z = ys.map(() => cols.map(() => 0));
      for (const f of fans) {
        for (const [t, q] of f.path) {
          const k = at.get(t), m = Math.log(q[2]), sd = (Math.log(q[3]) - Math.log(q[1])) / 2;
          if (!(sd > 0)) continue;
          for (let r = 0; r < ROWS; r++) { const u = (Math.log(ys[r]) - m) / sd; if (u > -3 && u < 3) z[r][k] += Math.exp(-0.5 * u * u); }
        }
      }
      const top = Math.max(1, +a.ahead || 1);
      bands.push({ type: 'heatmap', x: cols, y: ys, z: z.map((row) => row.map((v) => (v > 0.01 ? Math.min(v, top) : null))), zmin: 0, zmax: top, zsmooth: 'best', showscale: false, hoverinfo: 'skip', name: 'Forecasts\' spread', showlegend: true,
        colorscale: [[0, rgba(s1, 0)], [0.2, rgba(s1, 0.3)], [0.5, rgba(s1, 0.6)], [0.8, rgba(s2, 0.7)], [1, rgba(s2, 0.95)]] });
    }
    const out = shown.filter((i) => fc[i].actual < fc[i].q[0] || fc[i].actual > fc[i].q[4]);
    const price = [...bands,
      { type: 'scatter', mode: 'lines', name: `${a.sym} close`, x: a.closes.map((c) => c[0]), y: a.closes.map((c) => c[1]), line: { color: ink, width: 1.6 }, hovertemplate: '%{y:$.2f}<extra>close</extra>' }];
    if (close) price.push({ type: 'scatter', mode: 'lines', name: 'Session\'s close', x: xs, y: fc.map((f) => f.actual), line: { color: tok('series-2'), width: 1.4, shape: 'hv' }, hovertemplate: '%{y:$.2f}<extra>session\'s close</extra>' });
    price.push({ type: 'scatter', mode: 'markers', name: 'Outside ±2σ', x: out.map((i) => (close ? xs[i] : fc[i].at)), y: out.map((i) => fc[i].actual), marker: { color: loss, size: 7, symbol: 'circle-open', line: { width: 2, color: loss } }, hovertemplate: '%{y:$.2f}<extra>outside ±2σ</extra>' });
    plot('price', price, { height: 380, margin: { l: 50, r: 16, t: 30, b: 36 }, hovermode: 'x unified', xaxis: timeAxis(a.closes.map((c) => c[0]), daily), yaxis: { tickprefix: '$' } });
    const ex = fc.map((f) => f.made);
    plot('err', [{ type: 'bar', name: 'Error (σ)', x: ex, y: a.z, marker: { color: a.z.map((z) => (Math.abs(z) > 2 ? loss : s1)) }, hovertemplate: '%{y:.2f}σ<extra>made %{x}</extra>' }],
      { height: 300, margin: { l: 44, r: 16, t: 30, b: 36 }, showlegend: false, bargap: 0.15, xaxis: timeAxis(ex, daily), yaxis: { title: { text: 'outcome − forecast, in σ' } }, shapes: [-2, -1, 1, 2].map((y) => line(y, muted)) });
    const rx = a.rolling.map((r) => r[0]);
    plot('cov', [{ type: 'scatter', mode: 'lines', name: 'Inside ±1σ', x: rx, y: a.rolling.map((r) => r[1] * 100), line: { color: s1, width: 1.6 }, hovertemplate: '%{y:.0f}%<extra>inside ±1σ</extra>' },
      { type: 'scatter', mode: 'lines', name: 'Inside ±2σ', x: rx, y: a.rolling.map((r) => r[2] * 100), line: { color: s2, width: 1.6 }, hovertemplate: '%{y:.0f}%<extra>inside ±2σ</extra>' }],
    { height: 300, margin: { l: 44, r: 16, t: 30, b: 36 }, xaxis: timeAxis(rx, daily), yaxis: { ticksuffix: '%', range: [0, 102] }, shapes: [line(68, s1), line(95, s2)] });
    const modelName = $('modelSel')?.selectedOptions?.[0]?.textContent || 'Model';
    plot('ahead', [{ type: 'scatter', mode: 'lines+markers', name: modelName, x: a.by_ahead.map((r) => r[0]), y: a.by_ahead.map((r) => r[1] * 100), line: { color: s1, width: 1.6 }, hovertemplate: '%{y:.3f}%<extra>model</extra>' },
      { type: 'scatter', mode: 'lines+markers', name: 'No move (the price then)', x: a.by_ahead.map((r) => r[0]), y: a.by_ahead.map((r) => r[2] * 100), line: { color: muted, width: 1.4, dash: 'dot' }, marker: { color: muted }, hovertemplate: '%{y:.3f}%<extra>no move</extra>' }],
    { height: 300, margin: { l: 44, r: 16, t: 30, b: 40 }, xaxis: { title: { text: daily ? 'trading days ahead' : `bars ahead (${tf})` }, dtick: 1 }, yaxis: { title: { text: 'RMS error' }, ticksuffix: '%' } });
    const ca = a.cov_ahead || [];
    plot('covAhead', [{ type: 'scatter', mode: 'lines+markers', name: 'Inside ±1σ', x: ca.map((r) => r[0]), y: ca.map((r) => r[1] * 100), customdata: ca.map((r) => r[3]), line: { color: s1, width: 1.6 }, hovertemplate: '%{y:.0f}% of %{customdata:,}<extra>inside ±1σ</extra>' },
      { type: 'scatter', mode: 'lines+markers', name: 'Inside ±2σ', x: ca.map((r) => r[0]), y: ca.map((r) => r[2] * 100), customdata: ca.map((r) => r[3]), line: { color: s2, width: 1.6 }, marker: { color: s2 }, hovertemplate: '%{y:.0f}% of %{customdata:,}<extra>inside ±2σ</extra>' }],
    { height: 300, margin: { l: 44, r: 16, t: 30, b: 40 }, xaxis: { title: { text: daily ? 'trading days ahead' : `bars ahead (${tf})` }, dtick: 1 }, yaxis: { ticksuffix: '%', range: [0, 102] }, shapes: [line(68, s1), line(95, s2)] });
    const cb = a.calib || [];
    plot('calib', [{ type: 'scatter', mode: 'lines+markers', name: modelName, x: cb.map((r) => r[0] * 100), y: cb.map((r) => r[1] * 100), line: { color: s1, width: 1.6 }, hovertemplate: '%{y:.0f}% inside<extra>%{x}% band</extra>' },
      { type: 'scatter', mode: 'lines', name: 'Well sized', x: [0, 100], y: [0, 100], line: { color: muted, width: 1.4, dash: 'dot' }, hoverinfo: 'skip' }],
    { height: 300, margin: { l: 44, r: 16, t: 30, b: 40 }, xaxis: { title: { text: 'band level' }, ticksuffix: '%', range: [0, 100] }, yaxis: { title: { text: 'outcomes inside' }, ticksuffix: '%', range: [0, 102] } });
    // the time of day, the volatility thirds and the overnight break: each group's coverage, as bars
    const groups = (id, rows, l, extra = () => '') => plot(id, [
      { type: 'bar', name: 'Inside ±1σ', x: rows.map((r) => r[0]), y: rows.map((r) => r[1] * 100), customdata: rows.map((r) => `${r[3].toLocaleString()} forecasts${extra(r)}`), marker: { color: s1 }, hovertemplate: '%{y:.0f}%<extra>inside ±1σ · %{customdata}</extra>' },
      { type: 'bar', name: 'Inside ±2σ', x: rows.map((r) => r[0]), y: rows.map((r) => r[2] * 100), customdata: rows.map((r) => `${r[3].toLocaleString()} forecasts${extra(r)}`), marker: { color: s2 }, hovertemplate: '%{y:.0f}%<extra>inside ±2σ · %{customdata}</extra>' }],
    { height: 300, margin: { l: 44, r: 16, t: 30, b: 40 }, barmode: 'group', bargap: 0.25, yaxis: { ticksuffix: '%', range: [0, 102] }, shapes: [line(68, s1), line(95, s2)], ...l });
    if (!cards.tod.hidden) groups('tod', a.by_time, { xaxis: { title: { text: 'made by (New York time)' }, type: 'category' } });
    const sdPct = (x) => `${((Math.exp(x) - 1) * 100).toFixed(2)}%`;
    groups('vol', a.by_vol || [], { xaxis: { type: 'category' } }, (r) => ` · σ ${sdPct(r[4])} to ${sdPct(r[5])}`);
    groups('brk', a.by_break || [], { xaxis: { type: 'category' } }, (r) => ` · band size ${r[4].toFixed(2)}`);
    const nx = Array.from({ length: 81 }, (_, i) => -4 + i / 10);
    plot('hist', [{ type: 'histogram', name: 'Errors', x: a.z, histnorm: 'probability density', xbins: { start: -4, end: 4, size: 0.4 }, marker: { color: s1, opacity: 0.75 } },
      { type: 'scatter', mode: 'lines', name: 'Normal (a well-sized band)', x: nx, y: nx.map((x) => Math.exp(-x * x / 2) / Math.sqrt(2 * Math.PI)), line: { color: s2, width: 1.6 }, hoverinfo: 'skip' }],
    { height: 300, margin: { l: 44, r: 16, t: 30, b: 40 }, bargap: 0.05, xaxis: { title: { text: 'outcome − forecast, in σ' }, range: [-4, 4] }, yaxis: { title: { text: 'density' } } });
  }

  // ------------------------------------------------------------------ wiring
  $('bLoad').addEventListener('click', () => load($('bSym').value));
  $('bSym').addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); load($('bSym').value); } });
  $('bAhead').addEventListener('change', () => { st.ahead = $('bAhead').value; rescore(); });
  $('bPeriod').addEventListener('change', () => { if (st.tf) periods[st.tf] = +$('bPeriod').value; save(); if (st.sym) load(st.sym); });
  const redraw = () => { if (st.answer) render(); };
  new MutationObserver(redraw).observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
  matchMedia('(prefers-color-scheme: dark)').addEventListener('change', redraw);

  return {
    /** Add the tab to a freshly drawn report (before its script runs, so its tab switching picks it up): after the
     *  Strategy explorer, before "Method & data checks". The controls and the last answer survive report redraws. */
    mount(root) {
      const nav = root.querySelector('nav');
      if (!nav || !root.querySelector('section.tab')) return;
      const a = el('a', { href: '#' + TAB, 'data-tab': TAB, text: 'Backtesting' });
      const notesA = nav.querySelector('a[data-tab="notes"]');
      const links = nav.querySelectorAll('a[data-tab]');
      if (notesA) notesA.before(a); else if (links.length) links[links.length - 1].after(a); else return;
      const card = (id, title, wide = false) => (cards[id] = el('figure', { class: wide ? 'card wide' : 'card', hidden: '' }, el('h3', { text: title }), el('p', { class: 'sub' }), el('div', { class: 'plot', id: 'bt_' + id })));
      tiles = el('div', { class: 'tiles', hidden: '' });
      sec = el('section', { id: TAB, class: 'tab' }, el('h2', { text: 'Backtesting' }), box, tiles,
        card('price', 'Price and the model\'s forecast', true), card('err', 'Forecast error'), card('cov', 'Band coverage, rolling one session'),
        card('ahead', 'Error by how far ahead'), card('covAhead', 'Band coverage by how far ahead'), card('hist', 'Error distribution'),
        card('calib', 'Calibration across band levels'), card('tod', 'Band coverage by time of day'), card('vol', 'Band coverage by volatility'),
        card('brk', 'Band coverage across the overnight break'));
      box.hidden = false;
      const notes = root.querySelector('section.tab#notes');
      if (notes) notes.before(sec); else [...root.querySelectorAll('section.tab')].pop().after(sec);
      requestAnimationFrame(() => { if (sec.offsetParent !== null) { fillSymbols(); render(); } });
    },
    /** The report switched to tab `id`. */
    shown(id) {
      if (id !== TAB) return;
      fillSymbols().then((held) => { if (!st.sym && held.length) { $('bSym').value = held[0]; load(held[0]); } });
      requestAnimationFrame(render);
    },
    /** The header's Model changed: replay the new one. */
    remodeled() { if (st.sym) load(st.sym); },
    /** The header's Feed changed: replay on its bars. */
    refed() { if (st.sym) load(st.sym); },
  };
}
