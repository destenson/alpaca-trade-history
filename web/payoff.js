// The payoff chart: P&L across the underlying's price, as every payoff chart in the app draws it (the Strategy
// explorer's, the Orders tab's "Payoff if filled" and the Options tab's position charts), so a change here shows on
// all of them. Plain script, no imports or exports: the explorer imports it (strategies.js) and the engine copies it
// into the report's own script (engine/src/report/mod.rs), so a report opened on its own draws its charts the same
// way. Either way it sets globalThis.aaPayoff.
globalThis.aaPayoff = (() => {
  // the bands of a cloud: a bell curve's standard deviations, outermost first (CLOUD_Z in engine/src/report/mod.rs)
  const Z = [2, 1.75, 1.5, 1.25, 1, 0.75, 0.5, 0.25];
  // Prices come from the engine's one pricing core (engine/src/pricing.rs) through globalThis.aaPricing, which the web
  // app sets once the engine is loaded (strategies.js), so every chart values options with the engine's own math and
  // rate. A report opened on its own has no engine: it falls back to the same formula here (at the report's rate).
  const P = () => globalThis.aaPricing;
  function erf(x) {      // Abramowitz-Stegun 7.1.26, |error| < 1.5e-7 (the fallback only)
    const s = Math.sign(x); x = Math.abs(x);
    const t = 1 / (1 + 0.3275911 * x);
    return s * (1 - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t * Math.exp(-x * x));
  }
  const N = (x) => (P() ? P().ncdf(x) : 0.5 * (1 + erf(x / Math.SQRT2)));
  function bs(S, K, T, iv, call, r = 0) {
    if (P()) return P().bs(S, K, T, iv, call ? 'C' : 'P');
    if (T <= 0 || iv <= 0) return call ? Math.max(S - K, 0) : Math.max(K - S, 0);
    const v = iv * Math.sqrt(T), d1 = (Math.log(S / K) + (r + 0.5 * iv * iv) * T) / v, d2 = d1 - v, df = Math.exp(-r * T);
    return call ? S * N(d1) - K * df * N(d2) : K * df * N(-d2) - S * N(-d1);
  }
  // vega (per 1.00 of volatility)
  function vega(S, K, T, iv, call, r = 0) {
    if (P()) return P().vega(S, K, T, iv);
    const h = 1e-3;
    return (bs(S, K, T, iv + h, call, r) - bs(S, K, T, Math.max(iv - h, 1e-4), call, r)) / (iv + h - Math.max(iv - h, 1e-4));
  }
  // P&L of a leg set `m` ({legs: [strike, is_call (1/0), signed quantity x100, years to expiration, iv, iv's standard
  // error], shares, cost}) at the underlying's price S, `dt` years from now, its volatility shifted by `shift`
  // (0.1 = +10%); at the engine's rate, or r without the engine
  function pnl(m, S, shift = 0, dt = 0, r = 0) {
    let y = -m.cost + m.shares * S;
    for (const [K, c, q, T, iv] of m.legs) y += q * bs(S, K, Math.max(T - dt, 0), Math.max(iv * (1 + shift), 1e-3), c === 1, r);
    return y;
  }
  // the error band of the legs' value at S (legs' 6th entry: the volatility's standard error, at Model: Kalman filter):
  // each contract's vega times it and its signed quantity, the contracts of one expiration added up with their signs
  // (they move together, a spread's legs largely offsetting), different expirations as independent errors, as
  // rp::add_bands does
  function band(m, S, shift = 0, dt = 0, r = 0) {
    const byT = new Map();
    for (const [K, c, q, T, iv, sd] of m.legs) {
      if (!(sd > 0)) continue;
      const t = Math.max(T - dt, 0), s = Math.max(iv * (1 + shift), 1e-3);
      byT.set(T, (byT.get(T) || 0) + q * vega(S, K, t, s, c === 1, r) * sd);
    }
    let v2 = 0;
    for (const b of byT.values()) v2 += b * b;
    return Math.sqrt(v2);
  }
  /** A quantile p of `qs` (evenly spaced quantiles of the stock's log move), as a price from `spot`. */
  const moveAt = (qs, spot, p) => {
    const u = Math.min(Math.max(p * qs.length - 0.5, 0), qs.length - 1), i = Math.floor(u), j = Math.min(i + 1, qs.length - 1);
    return spot * Math.exp(qs[i] + (qs[j] - qs[i]) * (u - i));
  };
  // the most `n` of `list`, thinned out evenly, keeping the last
  const thin = (list, n) => {
    const step = Math.max(1, Math.ceil(list.length / n));
    return list.filter((_, k) => (list.length - 1 - k) % step === 0);
  };

  // the page's colors (its CSS variables); the report has no --ok / --err of its own: its gain and loss
  function colors() {
    const cs = getComputedStyle(document.documentElement), v = (n) => cs.getPropertyValue(n).trim();
    return { ink: v('--ink'), ink2: v('--ink-2'), muted: v('--muted'), grid: v('--grid'), axis: v('--axis'),
      accent: v('--accent') || v('--series-1'), gain: v('--ok') || v('--series-6'), loss: v('--err') || v('--loss-text') || v('--loss'), surface: v('--surface'),
      series: [1, 2, 3, 4, 5, 6, 7, 8].map((i) => v(`--series-${i}`)),
      s2: v('--series-2') || '#d95926', s3: v('--series-3') || '#7a5af8', s6: v('--series-6') || '#0ca30c' };
  }
  const rgba = (col, a) => {
    const m = /^#?([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(col);
    return m ? `rgba(${parseInt(m[1], 16)},${parseInt(m[2], 16)},${parseInt(m[3], 16)},${a})` : col;
  };
  const usd = (v, d = 2) => (v < 0 ? '−$' : '$') + Math.abs(v).toLocaleString('en-US', { minimumFractionDigits: d, maximumFractionDigits: d });

  // A Gaussian cloud around line y (sd: its standard error at each point, or one for all): stacked bands out to
  // 2 standard errors, each faint, so the shading is densest at the line and fades out like the bell curve; `group`:
  // the legend group it shows and hides with (its line's)
  function cloud(xs, ys, sd, col, group) {
    const sds = Array.isArray(sd) ? sd : ys.map(() => sd);
    return qcloud(xs, (z) => [ys.map((y, i) => y - z * sds[i]), ys.map((y, i) => y + z * sds[i])], col, group);
  }
  // the same cloud between any two curves at each of its standard deviations: `band(z)` -> [lower ys, upper ys] (a
  // forecast's quantiles, which needn't be symmetric)
  function qcloud(xs, band, col, group) {
    return Z.map((z) => {
      const [dn, up] = band(z);
      return { x: [...xs, ...[...xs].reverse()], y: [...up, ...[...dn].reverse()], mode: 'lines', line: { width: 0, shape: 'linear' }, fill: 'toself',
        fillcolor: rgba(col, 0.06), hoverinfo: 'skip', showlegend: false, legendgroup: group };
    });
  }
  // the stock's price at a time as a cloud across prices: stacked bands between the quantiles of its moves `qs` that
  // a bell curve has at 2, 1.75, … 0.25 standard deviations, each faint like the cloud's, so the shading is densest
  // where it most likely is; behind the curves, in the legend once (syncShade shows and hides the rest with it). Its
  // ±2σ range shows on hover, from an unseen trace across it.
  function xcloud(qs, spot, col, group, name, ys, center, mc) {
    const shapes = Z.map((z, i) => {
      const lo = moveAt(qs, spot, N(-z)), hi = moveAt(qs, spot, N(z));
      return { type: 'rect', xref: 'x', yref: 'paper', x0: lo, x1: hi, y0: 0, y1: 1, layer: 'below', editable: false, fillcolor: col, opacity: 0.06, line: { width: 0 },
        showlegend: i === 0, legendgroup: group, name };
    });
    // its center (the median), a labelled dashed line like the current price's, in `mc` (the main text color: white in the dark theme, which stands out
    // on the green and blue shadings; at expiration only: at the next open it sits about at the current price)
    const mid = moveAt(qs, spot, 0.5);
    if (center) shapes.push({ type: 'line', xref: 'x', yref: 'paper', x0: mid, x1: mid, y0: 0, y1: 1, editable: false, showlegend: false, legendgroup: group,
      line: { color: mc, width: 1, dash: 'dash' }, label: { text: `${name} ${usd(mid)}`, textangle: 0, textposition: 'start', xanchor: 'right', yanchor: 'bottom', font: { size: 11, color: mc } } });
    const lo = shapes[0].x0, hi = shapes[0].x1, n = 40;
    const xs = Array.from({ length: n + 1 }, (_, i) => lo + (hi - lo) * i / n);
    const tip = { x: xs, y: xs.map(() => ys), mode: 'markers', marker: { opacity: 0, size: 1 }, showlegend: false, legendgroup: group, meta: group,
      hovertemplate: `${usd(mid)}, ±2σ ${usd(lo)}–${usd(hi)}<extra>${name}</extra>` };
    return { shapes, tip, lo, hi };
  }

  // a curve's look by its kind; `k`: its place among the curves of its kind
  function look(kind, c, k) {
    switch (kind) {
      case 'main': return { color: c.accent, width: 2.5 };
      case 'mid': return { color: c.accent, width: 1.5, dash: 'dot' };
      case 'nat': return { color: c.s2, width: 1.8, dash: 'dash' };
      case 'model': return { color: c.s3, width: 1.5, dash: 'dashdot' };
      case 'open': return { color: c.muted, width: 2, dash: 'dot' };
      case 'day': return { color: c.muted, width: 1.5, dash: 'dot' };
      case 'pos': return { color: c.muted, width: 1.5, dash: 'dot' };
      case 'comb': return { color: c.ink2, width: 1.5 };
      case 'combOpen': return { color: c.ink2, width: 1.2, dash: 'dot' };
      case 'whole': return { color: c.ink, width: 2, dash: 'dash' };
      case 'group': return { color: c.series[k % 8] || c.accent, width: 2 };
      case 'close': return { color: c.s6, width: 2, dash: 'dashdot' };
      default: return { color: c.ink2, width: 1.5 };
    }
  }
  // where `ys` crosses zero (the breakevens), straight between the points
  function zeros(xs, ys) {
    const out = [];
    for (let i = 1; i < xs.length; i++) {
      const a = ys[i - 1], b = ys[i];
      if (!Number.isFinite(a) || !Number.isFinite(b)) continue;
      if (a === 0 && i > 1 && Math.sign(ys[i - 2]) !== Math.sign(b) && b !== 0) out.push(xs[i - 1]);
      else if ((a < 0 && b > 0) || (a > 0 && b < 0)) out.push(xs[i - 1] + (xs[i] - xs[i - 1]) * (-a / (b - a)));
    }
    return out;
  }

  /**
   * One payoff chart's Plotly data and layout from what it shows (`spec`), in the page's colors `c` (see colors).
   *  x: the prices; range: the shown prices [lo, hi] (default: x's); xTitle, yTitle: the axes' titles; height
   *  lines: [{kind, name, y, tag (its hover's label), sd (Model: Kalman filter: its standard error, one or at each x,
   *    shaded as a cloud), visible, k (its place among the 'group' curves), dt (a 'day' curve's time from now)}];
   *    fill: its profit is shaded green and its loss red, with breakevens (default: the 'main' curve's);
   *    kinds: main (the trade or position at expiration), mid, nat, model (filled at
   *    the mid, natural, model price), open (its value now or at the next open), day (at a later trading day's close,
   *    fading out), pos / comb / combOpen (your position, and with the trade, at expiration / at the next open),
   *    whole and group (the Options tab's whole position and each strategy in it), close (a closing order's P&L)
   *  points: [{name, x, y, hover}] marked spots on a 'close' line (where it fills); mark: {x, y} the estimated P&L
   *  at the current price; be: the breakevens (default: where the main curve crosses zero)
   *  spot, spotText: the current price and its label; close: {x, text, name}, an index's latest daily close; dayRange: [lo, hi], the last day's range; bands: {ma, lo, hi, name, tf, k} or a list of them,
 *    moving averages and their Bollinger bands
   *  xc: [{qs, when: 'exp' | 'open'}]: where the stock may be at expiration / at the next open (quantiles of its log
   *    move from spot), shaded across prices
   *  strikes: [{k, r, t, i}]: the legs (strike, signed ratio, C/P, the caller's leg index), each a labelled line;
   *  editable: the strikes can be dragged (the explorer); shift: {x, y}, a handle on the main curve that drags every strike
   *  together. Returns {data, layout, legShapes: shape index -> i}.
   */
  function figure(spec, c = colors()) {
    const xs = spec.x;
    const data = [], shapes = [];
    let lo = spec.range ? spec.range[0] : xs[0], hi = spec.range ? spec.range[1] : xs[xs.length - 1];
    const main = spec.lines.find((l) => (l.fill ?? l.kind === 'main') && l.visible !== false);
    // the profit and loss shading shows and hides with the curve it shades
    if (main) {
      data.push({ x: xs, y: main.y.map((y) => Math.max(y, 0)), mode: 'lines', line: { width: 0 }, fill: 'tozeroy', fillcolor: rgba(c.gain, 0.16), hoverinfo: 'skip', showlegend: false, legendgroup: 'pl' });
      data.push({ x: xs, y: main.y.map((y) => Math.min(y, 0)), mode: 'lines', line: { width: 0 }, fill: 'tozeroy', fillcolor: rgba(c.loss, 0.16), hoverinfo: 'skip', showlegend: false, legendgroup: 'pl' });
    }
    let days = 0;
    const nDays = spec.lines.filter((l) => l.kind === 'day').length;
    for (const l of spec.lines) {
      const ln = look(l.kind, c, l.k || 0);
      const tag = l.tag || l.name;
      const sd = l.sd;
      const t = { x: l.x || xs, y: l.y, mode: 'lines', name: l.name, line: ln, legendgroup: l.group || (l === main ? 'pl' : undefined),
        hovertemplate: `$%{x:.2f} → %{y:$,.0f}<extra>${tag}</extra>` };
      if (l.visible !== undefined && l.visible !== true) t.visible = l.visible;
      if (sd != null) {
        const g = l.group || l.name;
        t.legendgroup = g;
        const sds = Array.isArray(sd) ? sd : l.y.map(() => sd);
        if (sds.some((v) => v > 0)) {
          data.push(...cloud(t.x, l.y, sds, ln.color, g).map((b) => (t.visible ? { ...b, visible: t.visible } : b)));
          t.customdata = sds;
          t.hovertemplate = `$%{x:.2f} → %{y:$,.0f} ±%{customdata:$,.0f}<extra>${tag}</extra>`;
        }
      }
      if (l.kind === 'day') {
        // the next day 0.75 … the last 0.2, as the line color's alpha: a trace-level opacity makes Chrome draw each
        // curve as its own translucent layer, and with several of them some GPUs leave a stray shaded box behind
        const a = Math.round((0.75 - 0.55 * days / (Math.max(nDays, 2) - 1)) * 1000) / 1000;
        const col = rgba(t.line.color, a);
        if (col !== t.line.color) t.line = { ...t.line, color: col }; else t.opacity = a;
        t.legendgroup = 'days'; t.showlegend = days === 0;
        days++;
      }
      data.push(t);
    }
    for (const p of spec.points || []) {
      data.push({ x: p.x, y: p.y, mode: 'markers', name: p.name, marker: { color: c.s6, size: 10, symbol: 'diamond' }, hovertemplate: `${p.hover}<extra></extra>` });
    }
    // the shift handle: a dot on the main curve (the explorer drags it sideways to move the whole strategy)
    if (spec.shift && Number.isFinite(spec.shift.x) && Number.isFinite(spec.shift.y)) {
      data.push({ x: [spec.shift.x], y: [spec.shift.y], mode: 'markers', showlegend: false, marker: { color: c.accent, size: 16, line: { color: c.ink, width: 2 } },
        hovertemplate: 'drag sideways to move every strike<extra></extra>' });
    }
    if (spec.mark) {
      data.push({ x: [spec.mark.x], y: [spec.mark.y], mode: 'markers', name: 'Estimated P&L at that price', marker: { color: c.accent, size: 9, symbol: 'circle-open', line: { width: 2 } },
        hovertemplate: 'est. P&L %{y:$,.2f}<extra></extra>' });
    }
    const be = spec.be || (main ? zeros(xs, main.y) : []);
    if (be.length) data.push({ x: be, y: be.map(() => 0), mode: 'markers', name: 'Breakeven', marker: { color: c.ink, size: 10, line: { width: 2 }, symbol: 'circle-open' }, hovertemplate: 'breakeven $%{x:.2f}<extra></extra>' });
    // where the stock may be (Model: Kalman filter), shaded across prices as the model's cloud is (see cloud)
    for (const x of spec.xc || []) {
      if (!(x.qs?.length > 1) || !(spec.spot > 0)) continue;
      const open = x.when === 'open';
      const s = xcloud(x.qs, spec.spot, open ? c.accent : c.s3, open ? 'xcloud-open' : 'xcloud', open ? 'Spot (at next open)' : 'Spot (at exp)', 0, !open, c.ink);
      shapes.push(...s.shapes);
      data.push(s.tip);
    }
    // the current price is part of the day: an overnight print outside the range widens it; a bar lying on the x-axis,
    // so it doesn't cover the price shading
    if (spec.dayRange) {
      const r = spec.spot > 0 ? [Math.min(spec.dayRange[0], spec.spot), Math.max(spec.dayRange[1], spec.spot)] : spec.dayRange;
      shapes.push({ type: 'line', xref: 'x', yref: 'paper', x0: r[0], x1: r[1], y0: 0, y1: 0, editable: false,
        line: { color: c.ink2, width: 7 }, showlegend: true, name: `Last day's range $${r[0].toFixed(2)}–$${r[1].toFixed(2)}` });
    }
    // moving averages and their Bollinger bands (one, or one per timeframe): dashed lines, each set one legend item
    // (syncShade shows and hides its bands with its MA's), in its own series color
    const labelledAt = [];
    const bbs = (Array.isArray(spec.bands) ? spec.bands : [spec.bands]).filter((x) => x?.ma > 0);
    bbs.forEach((bb, i) => {
      const col = c.series[[6, 4, 3, 7, 2][(bb.k ?? i) % 5]] || '#6250d6', g = `bb${i}`;
      const tag = bb.tf ? `${bb.tf} ` : '';
      const ln = (x, text, lead, dash) => ({ type: 'line', xref: 'x', yref: 'paper', x0: x, x1: x, y0: 0, y1: 1, editable: false, legendgroup: g, showlegend: lead,
        ...(lead ? { name: `${bb.name || '72-day MA'} ${usd(bb.ma)}, bands ${usd(bb.lo)}–${usd(bb.hi)}` } : {}),
        line: { color: col, width: 1.5, dash }, label: { text, textangle: 0, textposition: 'end', xanchor: 'left', yanchor: 'top', font: { size: 11, color: col } } });
      // a line's label only when it's far enough from every label already placed not to run into it (an eighth of
      // the chart); the legend names them all
      const say = (x, text) => { if (labelledAt.some((y) => Math.abs(x - y) < (hi - lo) / 8)) return ''; labelledAt.push(x); return text; };
      shapes.push(ln(bb.ma, say(bb.ma, `${tag}MA ${usd(bb.ma)}`), true, 'dash'), ln(bb.lo, say(bb.lo, `${tag}lower ${usd(bb.lo)}`), false, 'dot'),
        ln(bb.hi, say(bb.hi, `${tag}upper ${usd(bb.hi)}`), false, 'dot'));
    });
    // an index's latest daily close (the explorer: its price is implied by its options), a dotted line in the legend
    if (spec.close?.x > 0) shapes.push({ type: 'line', xref: 'x', yref: 'paper', x0: spec.close.x, x1: spec.close.x, y0: 0, y1: 1, editable: false,
      showlegend: true, name: spec.close.name, line: { color: c.ink2, width: 1.5, dash: 'dot' },
      label: { text: spec.close.text, textangle: 0, textposition: 'end', xanchor: 'left', yanchor: 'top', font: { size: 11, color: c.ink2 } } });
    if (spec.spot > 0) shapes.push({ type: 'line', xref: 'x', yref: 'paper', x0: spec.spot, x1: spec.spot, y0: 0, y1: 1, editable: false, line: { color: c.ink2, width: 1, dash: 'dash' } });
    const legShapes = [];
    const tag = (l) => `${l.r > 0 ? '+' : '−'}${Math.abs(l.r) > 1 ? Math.abs(l.r) + '×' : ''}${l.k}${l.t}`;
    const labelled = new Set();
    for (const l of spec.strikes || []) {
      // legs sharing a strike (an iron butterfly's body): one label naming them all
      const text = labelled.has(l.k) ? '' : spec.strikes.filter((x) => x.k === l.k).map(tag).join(' ');
      labelled.add(l.k);
      legShapes[shapes.length] = l.i;
      const col = l.r > 0 ? c.accent : c.loss;
      shapes.push({ type: 'line', xref: 'x', yref: 'paper', x0: l.k, x1: l.k, y0: 0, y1: 1, editable: !!spec.editable,
        line: { color: rgba(col, 0.7), width: 4 }, label: { text, textposition: 'end', yanchor: 'bottom', font: { size: 11, color: col } } });
    }
    const layout = {
      paper_bgcolor: 'rgba(0,0,0,0)', plot_bgcolor: 'rgba(0,0,0,0)', font: { family: 'system-ui, sans-serif', size: 12, color: c.ink2 },
      margin: { l: 70, r: 20, t: 34, b: 90 }, hovermode: 'x unified', height: spec.height || 480, dragmode: false, showlegend: true,
      hoverlabel: { bgcolor: c.surface, bordercolor: c.axis, font: { color: c.ink } },
      xaxis: { title: { text: spec.xTitle, standoff: 8 }, gridcolor: c.grid, linecolor: c.axis, tickprefix: '$', zeroline: false, range: [lo, hi], fixedrange: true },
      yaxis: { title: { text: spec.yTitle }, gridcolor: c.grid, linecolor: c.axis, tickformat: '$,.0f', zeroline: true, zerolinecolor: c.ink2, zerolinewidth: 1, fixedrange: true },
      legend: { orientation: 'h', x: 0, y: -0.16, yanchor: 'top' }, shapes,
      annotations: spec.spot > 0 ? [{ x: spec.spot, y: 0, xref: 'x', yref: 'paper', text: spec.spotText || `spot ${usd(spec.spot)}`, showarrow: false, yanchor: 'bottom', xanchor: 'left', xshift: 3, yshift: 2, font: { size: 11, color: c.ink2 } }] : [],
    };
    return { data, layout, legShapes };
  }
  // after each redraw (a legend click among them): Plotly shows or hides only the price shading's band that is in the
  // legend, so the rest of its bands, and its hover, follow it
  function syncShade(el, plotly) {
    const sh = el.layout?.shapes || [], upd = {};
    const groups = new Map();
    for (const lead of sh.filter((s) => /^(xcloud|bb\d)/.test(s.legendgroup || '') && s.showlegend)) {
      const v = lead.visible ?? true;
      groups.set(lead.legendgroup, v);
      sh.forEach((s, j) => { if (s.legendgroup === lead.legendgroup && s !== lead && (s.visible ?? true) !== v) upd[`shapes[${j}].visible`] = v; });
    }
    if (Object.keys(upd).length) plotly.relayout(el, upd);
    const tips = [], vis = [];
    (el.data || []).forEach((t, i) => {
      if (!groups.has(t.meta)) return;
      const v = groups.get(t.meta) === true ? true : false;
      if ((t.visible ?? true) !== v) { tips.push(i); vis.push(v); }
    });
    if (tips.length) plotly.restyle(el, { visible: vis }, tips);
  }
  return { Z, bs, N, pnl, band, moveAt, thin, colors, rgba, cloud, qcloud, figure, syncShade };
})();
