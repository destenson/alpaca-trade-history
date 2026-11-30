// Strategy explorer, a tab of the report in the web app: pick a common options strategy and see its P/L
// at expiration. Strikes come from the underlying price and a spacing, premiums from Black-Scholes at the
// IV and days to expiry given (each strike and premium can be typed over). Nothing here talks to Alpaca.

// the same pinned build (and SRI hash) the report uses: engine/src/report/mod.rs
const PLOTLY_CDN = 'https://cdn.jsdelivr.net/npm/plotly.js-dist-min@2.35.2/plotly.min.js';
const PLOTLY_SRI = 'sha384-cCVCZkAjYNxaYKbM8lsArLznDF/SvMFr1jcZrvOpSTCa0W40ZAdLzHCEulnUa5i7';
const PICK_KEY = 'alpaca-analyzer.strategies.pick';

// legs: k = strike offset in spacings from the at-the-money strike; q = contracts (or 100-share lots
// for 'S'), negative = sold. Stock legs have no strike.
const C = (k, q = 1) => ({ t: 'C', k, q }), P = (k, q = 1) => ({ t: 'P', k, q }), S = (q = 1) => ({ t: 'S', k: 0, q });
export const STRATEGIES = [
  { id: 'long-call', name: 'Long call', group: 'Bullish', legs: [C(0)],
    about: 'Buy a call. Profit grows without limit above the strike plus the premium; the most you can lose is the premium.' },
  { id: 'bull-call', name: 'Bull call spread', group: 'Bullish', legs: [C(0), C(1, -1)],
    about: 'Buy a call, sell a higher-strike call. A cheaper bullish bet with capped profit and capped loss (a debit).' },
  { id: 'bull-put', name: 'Bull put spread', group: 'Bullish', legs: [P(0, -1), P(-1)],
    about: 'Sell a put, buy a lower-strike put. Collects a credit that you keep if the stock stays above the short strike.' },
  { id: 'short-put', name: 'Cash-secured put', group: 'Bullish', legs: [P(-1, -1)],
    about: 'Sell a put below the market. Keep the premium if the stock stays above the strike; otherwise you buy shares at the strike.' },
  { id: 'risk-reversal', name: 'Risk reversal', group: 'Bullish', legs: [P(-1, -1), C(1)],
    about: 'Sell an out-of-the-money put to pay for an out-of-the-money call. Behaves like stock outside the two strikes.' },

  { id: 'long-put', name: 'Long put', group: 'Bearish', legs: [P(0)],
    about: 'Buy a put. Profit grows as the stock falls below the strike minus the premium; the most you can lose is the premium.' },
  { id: 'bear-put', name: 'Bear put spread', group: 'Bearish', legs: [P(0), P(-1, -1)],
    about: 'Buy a put, sell a lower-strike put. A cheaper bearish bet with capped profit and capped loss (a debit).' },
  { id: 'bear-call', name: 'Bear call spread', group: 'Bearish', legs: [C(0, -1), C(1)],
    about: 'Sell a call, buy a higher-strike call. Collects a credit that you keep if the stock stays below the short strike.' },
  { id: 'short-call', name: 'Naked call', group: 'Bearish', legs: [C(1, -1)],
    about: 'Sell a call without owning shares. Keep the premium if the stock stays below the strike; the risk above it is unlimited.' },

  { id: 'iron-condor', name: 'Iron condor', group: 'Neutral', legs: [P(-2), P(-1, -1), C(1, -1), C(2)],
    about: 'A bull put spread plus a bear call spread. Collects a credit that you keep if the stock ends between the short strikes.' },
  { id: 'iron-fly', name: 'Iron butterfly', group: 'Neutral', legs: [P(-1), P(0, -1), C(0, -1), C(1)],
    about: 'Sell an at-the-money straddle and buy wings to cap the risk. The most profit is right at the middle strike.' },
  { id: 'call-fly', name: 'Long call butterfly', group: 'Neutral', legs: [C(-1), C(0, -2), C(1)],
    about: 'Buy one low and one high call, sell two in the middle. A small debit that pays most if the stock ends at the middle strike.' },
  { id: 'short-straddle', name: 'Short straddle', group: 'Neutral', legs: [C(0, -1), P(0, -1)],
    about: 'Sell a call and a put at the same strike. Most profit if the stock ends at the strike; unlimited risk on a big move.' },
  { id: 'short-strangle', name: 'Short strangle', group: 'Neutral', legs: [P(-1, -1), C(1, -1)],
    about: 'Sell an out-of-the-money put and call. Keep the credit if the stock stays between the strikes; unlimited risk outside.' },

  { id: 'long-straddle', name: 'Long straddle', group: 'Big move', legs: [C(0), P(0)],
    about: 'Buy a call and a put at the same strike. Profits from a large move either way; loses the premium if the stock sits still.' },
  { id: 'long-strangle', name: 'Long strangle', group: 'Big move', legs: [P(-1), C(1)],
    about: 'Buy an out-of-the-money put and call. Cheaper than a straddle, but the stock has to move further to profit.' },
  { id: 'call-ratio', name: 'Call ratio spread (1×2)', group: 'Big move', legs: [C(0), C(1, -2)],
    about: 'Buy one call, sell two higher calls. Little or no cost; profits on a modest rise, unlimited risk on a large one.' },

  { id: 'covered-call', name: 'Covered call', group: 'With shares', legs: [S(), C(1, -1)],
    about: 'Own 100 shares and sell a call against them. The premium is extra income; gains above the strike are given up.' },
  { id: 'protective-put', name: 'Protective put', group: 'With shares', legs: [S(), P(-1)],
    about: 'Own 100 shares and buy a put as insurance. Losses stop below the strike; the premium is the cost.' },
  { id: 'collar', name: 'Collar', group: 'With shares', legs: [S(), P(-1), C(1, -1)],
    about: 'Own 100 shares, buy a put and sell a call to pay for it. Both the loss and the gain are capped.' },
];

// ------------------------------------------------------------------------------- pricing
function erf(x) {      // Abramowitz-Stegun 7.1.26, |error| < 1.5e-7
  const s = Math.sign(x); x = Math.abs(x);
  const t = 1 / (1 + 0.3275911 * x);
  const y = 1 - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t * Math.exp(-x * x);
  return s * y;
}
const ncdf = (x) => 0.5 * (1 + erf(x / Math.SQRT2));
export function bs(s, k, t, sigma, right, r) {
  if (t <= 0 || sigma <= 0) return right === 'C' ? Math.max(s - k, 0) : Math.max(k - s, 0);
  const v = sigma * Math.sqrt(t);
  const d1 = (Math.log(s / k) + (r + 0.5 * sigma * sigma) * t) / v, d2 = d1 - v;
  return right === 'C' ? s * ncdf(d1) - k * Math.exp(-r * t) * ncdf(d2) : k * Math.exp(-r * t) * ncdf(-d2) - s * ncdf(-d1);
}
// strike grid like listed options: finer for cheap stocks
const strikeStep = (s) => (s < 25 ? 0.5 : s < 200 ? 1 : s < 500 ? 5 : 10);
const roundTo = (x, step) => Math.round(x / step) * step;
const autoSpacing = (s) => Math.max(strikeStep(s), roundTo(s * 0.05, strikeStep(s)));

// P/L at expiration (dollars) of the position at underlying price x
function pnlAt(legs, x) {
  let v = 0;
  for (const l of legs) {
    const n = l.q * 100;
    if (l.t === 'S') v += n * (x - l.cost);
    else v += n * ((l.t === 'C' ? Math.max(x - l.strike, 0) : Math.max(l.strike - x, 0)) - l.prem);
  }
  return v;
}
// estimated P/L today (Black-Scholes at the same IV), for the dashed curve
function pnlNow(legs, x, t, iv, r) {
  let v = 0;
  for (const l of legs) {
    const n = l.q * 100;
    v += l.t === 'S' ? n * (x - l.cost) : n * (bs(x, l.strike, t, iv, l.t, r) - l.prem);
  }
  return v;
}

/** Max profit / loss (null = unlimited), breakevens and net premium of a position at expiration. The
 *  payoff is piecewise linear between strikes, so its extremes and zero crossings sit on the knots. */
export function analyze(legs) {
  const ks = [...new Set(legs.filter((l) => l.t !== 'S').map((l) => l.strike))].sort((a, b) => a - b);
  const knots = [0, ...ks.filter((k) => k > 0)];
  const top = (ks.length ? ks[ks.length - 1] : legs.find((l) => l.t === 'S')?.cost || 100) * 2 + 1;
  knots.push(top);
  const vals = knots.map((x) => pnlAt(legs, x));
  const slopeHi = pnlAt(legs, top + 1) - vals[vals.length - 1];
  const eps = 1e-6;
  let maxP = Math.max(...vals), maxL = Math.min(...vals);
  if (slopeHi > eps) maxP = null;
  if (slopeHi < -eps) maxL = null;
  const be = [];
  for (let i = 0; i + 1 < knots.length; i++) {
    const [a, b, va, vb] = [knots[i], knots[i + 1], vals[i], vals[i + 1]];
    if (Math.abs(va) < eps && i > 0 && !be.includes(a)) { if (Math.sign(vals[i - 1]) !== Math.sign(vb)) be.push(a); continue; }
    if ((va < -eps && vb > eps) || (va > eps && vb < -eps)) be.push(a + (b - a) * (-va) / (vb - va));
  }
  const last = vals[vals.length - 1];
  if (Math.abs(slopeHi) > eps && Math.sign(last) !== Math.sign(slopeHi) && Math.abs(last) > eps) be.push(top - last / slopeHi);
  const net = legs.reduce((s, l) => s + l.q * 100 * (l.t === 'S' ? l.cost : l.prem), 0);   // >0 paid, <0 received
  return { maxP, maxL, be: be.sort((a, b) => a - b), net, ks };
}

// ----------------------------------------------------------------------------------- UI
const $ = (id) => document.getElementById(id);
const usd = (v, d = 2) => (v < 0 ? '−$' : '$') + Math.abs(v).toLocaleString('en-US', { minimumFractionDigits: d, maximumFractionDigits: d });
const store = { get(k) { try { return localStorage.getItem(k); } catch (_) { return null; } },
  set(k, v) { try { localStorage.setItem(k, v); } catch (_) { /* storage unavailable */ } } };

export function initStrategies(loadScript) {
  const box = $('strat');
  if (!box) return { mount() {}, shown() {} };
  const st = { pick: STRATEGIES.find((s) => s.id === store.get(PICK_KEY)) || STRATEGIES.find((s) => s.id === 'iron-condor'),
    legs: [] };
  let plotly = null, drawn = false;

  // chooser chips, grouped by outlook
  const groups = [...new Set(STRATEGIES.map((s) => s.group))];
  $('stratPick').replaceChildren(...groups.map((g) => {
    const f = document.createElement('div'); f.className = 'sgroup';
    const h = document.createElement('span'); h.className = 'sgname'; h.textContent = g; f.append(h);
    for (const s of STRATEGIES.filter((x) => x.group === g)) {
      const b = document.createElement('button');
      b.type = 'button'; b.className = 'chip'; b.dataset.id = s.id; b.textContent = s.name;
      b.setAttribute('aria-pressed', 'false');
      b.addEventListener('click', () => { st.pick = s; store.set(PICK_KEY, s.id); build(); });
      f.append(b);
    }
    return f;
  }));

  const num = (id, dflt) => { const v = parseFloat($(id).value); return Number.isFinite(v) ? v : dflt; };
  const inputs = () => {
    const spot = Math.max(0.01, num('sSpot', 100));
    const sp = $('sWidth').value.trim() === '' ? autoSpacing(spot) : Math.max(0.01, num('sWidth', autoSpacing(spot)));
    return { spot, sp, iv: Math.max(0.0001, num('sIv', 30) / 100), days: Math.max(0, num('sDays', 30)),
      qty: Math.max(1, Math.round(num('sQty', 1))), r: 0.04 };
  };
  const tYears = (days) => days / 365;

  // new strikes and premiums from the inputs (typed-over values are kept unless `reset`)
  function build(reset = true) {
    const p = inputs();
    $('sWidth').placeholder = `auto (${autoSpacing(p.spot)})`;
    const atm = roundTo(p.spot, strikeStep(p.spot));
    st.legs = st.pick.legs.map((l, i) => {
      const old = !reset && st.legs[i];
      const strike = old && old.kEdited ? old.strike : Math.max(strikeStep(p.spot), +(atm + l.k * p.sp).toFixed(2));
      const leg = { t: l.t, q: l.q * p.qty, strike, kEdited: !!(old && old.kEdited), pEdited: !!(old && old.pEdited) };
      if (l.t === 'S') leg.cost = old && old.pEdited ? old.cost : p.spot;
      else leg.prem = old && old.pEdited ? old.prem : +bs(p.spot, strike, tYears(p.days), p.iv, l.t, p.r).toFixed(2);
      return leg;
    });
    renderLegs(); update();
  }

  function renderLegs() {
    for (const b of $('stratPick').querySelectorAll('.chip')) b.setAttribute('aria-pressed', String(b.dataset.id === st.pick.id));
    $('sName').textContent = st.pick.name;
    $('sAbout').textContent = st.pick.about;
    const rows = st.legs.map((l, i) => {
      const tr = document.createElement('tr');
      const side = l.q > 0 ? 'Buy' : 'Sell';
      const what = l.t === 'S' ? `${Math.abs(l.q) * 100} shares` : `${Math.abs(l.q)} ${l.t === 'C' ? 'call' : 'put'}${Math.abs(l.q) > 1 ? 's' : ''}`;
      tr.innerHTML = `<td class="${l.q > 0 ? 'buy' : 'sell'}">${side}</td><td>${what}</td><td></td><td></td>`;
      if (l.t !== 'S') tr.children[2].append(field(i, 'strike', l.strike, 'Strike'));
      else tr.children[2].textContent = '–';
      tr.children[3].append(field(i, l.t === 'S' ? 'cost' : 'prem', l.t === 'S' ? l.cost : l.prem, l.t === 'S' ? 'Share price paid' : 'Premium per share'));
      return tr;
    });
    $('sLegs').replaceChildren(...rows);
  }
  function field(i, key, value, label) {
    const inp = document.createElement('input');
    inp.type = 'number'; inp.step = '0.01'; inp.min = '0'; inp.value = value; inp.setAttribute('aria-label', label);
    inp.addEventListener('input', () => {
      const v = parseFloat(inp.value);
      if (!Number.isFinite(v) || v < 0) return;
      const l = st.legs[i];
      l[key] = v;
      if (key === 'strike') {
        l.kEdited = true;
        if (!l.pEdited) {     // a new strike gets a fresh model premium unless that was typed too
          const p = inputs();
          l.prem = +bs(p.spot, v, tYears(p.days), p.iv, l.t, p.r).toFixed(2);
          const pi = inp.closest('tr').children[3].querySelector('input'); if (pi) pi.value = l.prem;
        }
      } else l.pEdited = true;
      update();
    });
    return inp;
  }

  function update() {
    const p = inputs(), a = analyze(st.legs);
    const fmt = (v) => (v === null ? 'Unlimited' : usd(v, 0));
    const ror = a.maxP !== null && a.maxL !== null && a.maxL < 0 ? (a.maxP / -a.maxL) : null;
    const tiles = [
      [a.net >= 0 ? 'Net debit' : 'Net credit', usd(Math.abs(a.net), 0), a.net >= 0 ? 'paid to open' : 'received to open'],
      ['Max profit', fmt(a.maxP), a.maxP === null ? 'above the top strike' : 'at expiration', a.maxP === null || a.maxP > 0 ? 'gain' : ''],
      ['Max loss', fmt(a.maxL), a.maxL === null ? 'as the stock rises' : 'at expiration', 'loss'],
      ['Breakeven' + (a.be.length > 1 ? 's' : ''), a.be.length ? a.be.map((x) => usd(x)).join(' · ') : '–', 'underlying at expiration'],
      ['Reward / risk', ror === null ? '–' : ror.toFixed(2), 'max profit ÷ max loss'],
    ];
    $('sStats').replaceChildren(...tiles.map(([k, v, sub, cls]) => {
      const d = document.createElement('div'); d.className = 'stile';
      d.innerHTML = '<span class="k"></span><b></b><span class="sub"></span>';
      d.children[0].textContent = k; d.children[1].textContent = v; d.children[2].textContent = sub;
      if (cls) d.children[1].className = cls;
      return d;
    }));
    draw(p, a);
  }

  function colors() {
    const cs = getComputedStyle(document.documentElement), v = (n) => cs.getPropertyValue(n).trim();
    return { ink: v('--ink'), ink2: v('--ink-2'), muted: v('--muted'), grid: v('--grid'), axis: v('--axis'),
      accent: v('--accent'), gain: v('--ok'), loss: v('--err'), surface: v('--surface') };
  }

  async function draw(p, a) {
    if (box.offsetParent === null) return;     // its tab isn't showing; drawn when it is
    if (!plotly) {
      try { await loadScript(PLOTLY_CDN, PLOTLY_SRI); plotly = window.Plotly; } catch (e) {
        $('sChart').textContent = 'The chart library could not be loaded.'; return;
      }
    }
    // price range: the strikes and breakevens with room on both sides
    const pts = [p.spot, ...a.ks, ...a.be];
    let lo = Math.min(...pts), hi = Math.max(...pts);
    const pad = Math.max((hi - lo) * 0.6, p.spot * 0.15);
    lo = Math.max(0, lo - pad); hi += pad;
    const n = 400, xs = [];
    for (let i = 0; i <= n; i++) xs.push(lo + (hi - lo) * i / n);
    for (const k of a.ks) if (k > lo && k < hi) xs.push(k);
    for (const b of a.be) if (b > lo && b < hi) xs.push(b);
    xs.sort((x, y) => x - y);
    const ys = xs.map((x) => pnlAt(st.legs, x));
    const now = p.days > 0 ? xs.map((x) => pnlNow(st.legs, x, tYears(p.days), p.iv, p.r)) : null;
    const c = colors();
    const tint = (col) => {        // Plotly can't parse color-mix(); the tokens are #rrggbb
      const m = /^#?([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(col);
      return m ? `rgba(${parseInt(m[1], 16)},${parseInt(m[2], 16)},${parseInt(m[3], 16)},0.18)` : col;
    };
    const pos = ys.map((y) => Math.max(y, 0)), neg = ys.map((y) => Math.min(y, 0));
    const data = [
      { x: xs, y: pos, mode: 'lines', line: { width: 0 }, fill: 'tozeroy', fillcolor: tint(c.gain), hoverinfo: 'skip', showlegend: false },
      { x: xs, y: neg, mode: 'lines', line: { width: 0 }, fill: 'tozeroy', fillcolor: tint(c.loss), hoverinfo: 'skip', showlegend: false },
      { x: xs, y: ys, mode: 'lines', name: 'P/L at expiration', line: { color: c.accent, width: 2.5 },
        hovertemplate: '$%{x:.2f} → %{y:$,.0f}<extra></extra>' },
    ];
    if (now) data.push({ x: xs, y: now, mode: 'lines', name: `Estimated today (${p.days} d left)`, line: { color: c.muted, width: 1.5, dash: 'dot' },
      hovertemplate: '$%{x:.2f} → %{y:$,.0f}<extra>today (est.)</extra>' });
    if (a.be.length) data.push({ x: a.be, y: a.be.map(() => 0), mode: 'markers', name: 'Breakeven',
      marker: { color: c.ink, size: 10, line: { width: 2 }, symbol: 'circle-open' },
      hovertemplate: 'breakeven $%{x:.2f}<extra></extra>' });
    const shapes = [{ type: 'line', xref: 'x', yref: 'paper', x0: p.spot, x1: p.spot, y0: 0, y1: 1, line: { color: c.ink2, width: 1, dash: 'dash' } }];
    for (const k of a.ks) shapes.push({ type: 'line', xref: 'x', yref: 'paper', x0: k, x1: k, y0: 0, y1: 1, line: { color: c.axis, width: 1, dash: 'dot' } });
    const layout = {
      paper_bgcolor: 'rgba(0,0,0,0)', plot_bgcolor: 'rgba(0,0,0,0)', font: { family: 'system-ui, sans-serif', size: 12, color: c.ink2 },
      margin: { l: 70, r: 20, t: 24, b: 90 }, hovermode: 'x unified', height: 470,
      xaxis: { title: { text: 'Underlying price at expiration', standoff: 8 }, gridcolor: c.grid, linecolor: c.axis, tickprefix: '$', zeroline: false, range: [lo, hi] },
      yaxis: { title: { text: 'Profit / loss ($)' }, gridcolor: c.grid, linecolor: c.axis, tickformat: '$,.0f', zeroline: true, zerolinecolor: c.ink2, zerolinewidth: 1 },
      legend: { orientation: 'h', x: 0, y: -0.16, yanchor: 'top' }, shapes,
      annotations: [{ x: p.spot, y: 1, xref: 'x', yref: 'paper', text: `now $${p.spot}`, showarrow: false, yanchor: 'bottom', font: { size: 11, color: c.ink2 } }],
    };
    plotly.react($('sChart'), data, layout, { displaylogo: false, responsive: true, modeBarButtonsToRemove: ['select2d', 'lasso2d'] });
    drawn = true;
  }

  for (const id of ['sSpot', 'sWidth', 'sQty']) $(id).addEventListener('input', () => build(false));
  for (const id of ['sIv', 'sDays']) $(id).addEventListener('input', () => build(false));
  $('sReset').addEventListener('click', () => build(true));
  // follow the page theme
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
      const a = document.createElement('a');
      a.href = '#' + TAB; a.dataset.tab = TAB; a.textContent = 'Strategy explorer';
      const notesA = nav.querySelector('a[data-tab="notes"]');
      const links = nav.querySelectorAll('a[data-tab]');
      if (notesA) notesA.before(a); else if (links.length) links[links.length - 1].after(a); else return;
      const sec = document.createElement('section');
      sec.id = TAB; sec.className = 'tab';
      const h = document.createElement('h2'); h.textContent = 'Strategy explorer';
      sec.append(h, box);
      box.hidden = false;
      const notes = root.querySelector('section.tab#notes');
      if (notes) notes.before(sec); else [...root.querySelectorAll('section.tab')].pop().after(sec);
    },
    /** The report switched to tab `id`. */
    shown(id) {
      if (id !== TAB) return;
      if (!st.legs.length) build(); else requestAnimationFrame(update);
    },
  };
}
