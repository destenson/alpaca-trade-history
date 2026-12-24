// The bug report popup: Ctrl+click on anything on the page, or Ctrl+B for whatever is under the pointer, names
// that spot in words and opens a popup with a note and the text of a report, to copy or to open as a prefilled
// GitHub issue. Nothing is sent from here: the reader copies the text, or presses Submit on GitHub.
// The report names things and leaves their numbers out (a GitHub issue is public): no table or tile values, and
// dollar amounts are dropped from quoted words. Symbols do appear, in row names; the reader can edit the text.

const $ = (id) => document.getElementById(id);
const REPO = 'https://github.com/destenson/alpaca-trade-history';
// this build's id (build_site.py stamps it on the import), and which of the two sites it is
const VERSION = (location.pathname.includes('/dev/') ? 'dev ' : '') + (new URL(import.meta.url).searchParams.get('v') || 'local');
const dlg = $('repDlg'), ring = $('repRing');
const clean = (s) => (s || '').replace(/[📈▲▼▾▸✎]/gu, '').replace(/\s+/g, ' ').trim();
const own = (el) => { const c = el.cloneNode(true); c.querySelectorAll('button, select, input, svg, .xbadge').forEach((x) => x.remove()); return clean(c.textContent); };
// words quoted from the page: shortened, and with dollar amounts left out
const quote = (s) => { s = clean(s).replace(/[−-]?\$\s?[\d,.]+/g, '$…'); return s ? '“' + (s.length > 50 ? s.slice(0, 48).trimEnd() + '…' : s) + '”' : ''; };
// a row goes by its first cell with words in it (the first column may be just a number)
// (the explorer's legs can start with the same words, so those are numbered)
const rowName = (tr) => { if (tr.closest('.slegs')) return `Leg ${tr.sectionRowIndex + 1}`; const c = [...tr.cells].map((x) => own(x)).filter(Boolean); return c.find((x) => /[A-Za-z]/.test(x)) || c[0] || ''; };
const KINDS = [['nav a', 'tab'], ['.xbadge', 'badge'], ['button', 'button'], ['a', 'link'], ['select', 'dropdown'], ['input[type=checkbox], input[type=radio]', 'checkbox'], ['input, textarea', 'field'], ['label', 'label'], ['h1, h2, h3', 'heading'], ['li', 'list item'], ['p, span, b, div, figcaption, footer', 'text']];
const kindOf = (el) => (KINDS.find(([q]) => el.matches(q)) || [0, el.tagName.toLowerCase()])[1];
const nameOf = (el) => {
  if (el.matches('select, input, textarea')) return clean(el.getAttribute('aria-label') || (el.labels?.[0] && own(el.labels[0])) || el.placeholder || el.title);
  return el.matches('label') ? own(el) : el.textContent;
};

// which one it is, when the same card shows several controls with the same name
function nth(t, card) {
  if (!t.matches('button, a, select, input, textarea')) return '';
  const name = clean(nameOf(t)), same = [...card.querySelectorAll(t.tagName)].filter((x) => x.offsetParent && clean(nameOf(x)) === name);
  return same.length > 1 ? ` (${same.indexOf(t) + 1} of ${same.length})` : '';
}

// the part of a chart at a point: Plotly covers its drawing with one drag layer, so look underneath it
function chartPart(plot, x, y) {
  const near = [[0, 0], [4, 0], [-4, 0], [0, 4], [0, -4]];
  let best = null;
  const take = (el, name, area) => { if (!best || area < best.area) best = { el, name, area }; };
  // a series without a name of its own gets Plotly's "trace 1"
  const trace = (el) => { const d = el.closest('.trace, .traces')?.__data__; return clean((Array.isArray(d) ? (d[0]?.trace || d[0]?.[0]?.trace) : d?.trace)?.name).replace(/^trace \d+$/, ''); };
  for (const el of plot.querySelectorAll('.legend .traces, .main-svg text, .point path, path.point, path.js-line')) {
    const r = el.getBoundingClientRect();
    if (!r.width && !r.height || x < r.left - 4 || x > r.right + 4 || y < r.top - 4 || y > r.bottom + 4) continue;
    const leg = el.closest('.legend .traces');
    if (leg) { take(leg, (quote(leg.textContent) + ' in the legend').trim(), 1); continue; }
    if (el.matches('text')) { if (clean(el.textContent)) take(el, quote(el.textContent) + ' label', r.width * r.height); continue; }
    const m = el.getScreenCTM()?.inverse();
    if (!m) continue;
    const line = el.matches('.js-line');
    if (!near.some(([a, b]) => { const p = new DOMPoint(x + a, y + b).matrixTransform(m); return line ? el.isPointInStroke(p) : el.isPointInFill(p); })) continue;
    const n = trace(el);
    take(el, (n ? quote(n) + ' ' : '') + (line ? 'line' : el.closest('.bars') ? 'bar' : 'point'), line ? 1e6 : r.width * r.height);
  }
  return best;
}

// what is at a point on the page: always the smallest thing there, and its name in words
function describe(x, y) {
  let t = document.elementFromPoint(x, y);
  if (!t || t.closest('#repDlg')) return null;
  const rep = $('result').hidden ? null : $('report');
  const on = rep?.querySelector('nav a.on');
  const tab = on ? own(on) : 'Start page';
  const done = (el, path, more) => ({ el, tab, path: path.filter(Boolean), ...more });
  const plot = t.closest('.plot, .js-plotly-plot');
  if (t.closest('svg') && !plot) t = t.closest('svg').parentElement;
  const piece = (stop) => t === stop ? '' : t.matches('h3, summary') ? 'heading' : (quote(nameOf(t)) + ' ' + kindOf(t)).trim();
  const pop = t.closest('dialog');
  if (pop) return done(t, [clean(pop.querySelector('h3')?.textContent) + ' popup', piece(pop)]);
  for (const [q, name] of [['nav', 'Tab bar'], ['.top', 'Page header'], ['.bar', 'Report header'], ['#report > footer', 'Footer']]) {
    const w = t.closest(q);
    if (w) return done(t, [name, piece(w)]);
  }
  const sec = t.closest('section.tab');
  if (!sec) {
    const start = t.closest('main > section.card');
    if (start) return done(t, [piece(start)]);
    return done(rep?.querySelector('section.tab.on') || document.querySelector('main'), [], { whole: true });
  }
  if (t === sec) return done(sec, [], { whole: true });
  // the explorer and Backtesting have their own panels: a list that opens, the live price, the builder
  const card = t.closest('.card, .tile, .alert, details.sscan, .slive, .sbody, .sorders, #strat, #bt');
  if (!card) return done(t, [piece(sec)]);
  if (card.matches('.tile')) {
    const part = t.closest('.tl') ? 'title' : t.closest('.tv') ? 'number' : t.closest('.td') ? 'small print' : '';
    return done(t, [clean(card.querySelector('.tl')?.textContent) + ' tile', part]);
  }
  const named = card.matches('#strat, #bt') ? '' : own(card.querySelector(':scope > summary, h3, .sliveh b, .sgname') || document.createElement('i')) || quote(own(card)) || 'Card';
  // the builder is headed by its strategy's name alone, which a position or an order can share
  const title = card.matches('.sbody') ? `Strategy builder › ${named}` : named;
  if (plot) {
    const c = chartPart(plot, x, y);
    return done(c ? c.el : plot, [title, 'chart', c && c.name]);
  }
  const cell = t.closest('td, th'), table = cell?.closest('table');
  if (table) {
    const inner = t !== cell && !t.matches('b, .cur, .legs') ? kindOf(t) : '';
    return done(inner ? t : cell, [title, inner && inner !== 'text' ? inner : ''], { col: clean(table.tHead?.rows[0]?.cells[cell.cellIndex]?.textContent), row: cell.matches('td') ? rowName(cell.parentElement) : '' });
  }
  // the explorer's lists of open positions and open orders: which one, without its quantity
  const li = card.matches('.sorders') && t.closest('li');
  if (li) return done(t, [title, piece(li)], { row: own(li.querySelector('b') || li).replace(/ · ×[\d,.]+/, '') });
  return done(t, [title, piece(card) + nth(t, card)]);
}
const short = (d) => [d.tab, ...d.path, d.whole && 'whole tab', d.col && d.col + ' column', d.row && d.row + ' row'].filter(Boolean).join(' › ');

// ---- picking: Ctrl+click on anything, or Ctrl+B for whatever is under the pointer
let picked = null, at = null, held = false, down = null;
// the outline is a popover, so it also shows above an open popup
function mark(d) {
  if (ring.matches(':popover-open')) ring.hidePopover();
  if (!d) return;
  const r = d.el.getBoundingClientRect();
  const top = Math.max(r.top - 2, 0), left = Math.max(r.left - 2, 0);
  Object.assign(ring.style, { top: top + 'px', left: left + 'px', width: Math.max(4, Math.min(r.right + 2, innerWidth) - left) + 'px', height: Math.max(4, Math.min(r.bottom + 2, innerHeight) - top) + 'px' });
  ring.showPopover();
}
function report(x, y) {
  const d = describe(x, y);
  if (!d) return;
  picked = d;
  mark(d);
  open();
}
const inPopup = (e) => dlg.open || (e.target instanceof Element && e.target.closest('#repDlg'));
addEventListener('pointermove', (e) => {
  at = [e.clientX, e.clientY];
  if (dlg.open) return;
  if (e.ctrlKey) { held = true; mark(describe(...at)); }
  else if (held) { held = false; mark(null); }
}, true);
addEventListener('keyup', (e) => { if (e.key === 'Control' && held && !dlg.open) { held = false; mark(null); } }, true);
addEventListener('blur', () => { if (held && !dlg.open) { held = false; mark(null); } });
addEventListener('scroll', () => { if (held && at && !dlg.open) mark(describe(...at)); }, true);
// a Ctrl+click only reports: the page itself never reacts to it
for (const ev of ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click', 'contextmenu'])
  addEventListener(ev, (e) => {
    if (ev === 'pointerdown') down = e.ctrlKey && e.button === 0 && !inPopup(e) ? [e.clientX, e.clientY] : null;
    if (!down) return;
    e.preventDefault(); e.stopImmediatePropagation();
    if (ev === 'pointerup') { const p = down; setTimeout(() => { down = null; report(...p); }); }
  }, true);
addEventListener('keydown', (e) => {
  if (!e.ctrlKey || e.altKey || e.shiftKey || e.metaKey || e.key.toLowerCase() !== 'b') return;
  e.preventDefault();
  if (!dlg.open) report(...(at || [innerWidth / 2, innerHeight / 2]));
}, true);
dlg.addEventListener('close', () => { held = false; mark(null); });

// ---- the popup
const kind = () => dlg.querySelector('input[name=repKind]:checked').value;
const kindWord = () => kind() === 'bug' ? 'Bug' : 'Feature request';
let last = { head: '', note: '' };
function parts() {
  const d = picked;
  return {
    head: [kindWord(), 'Tab: ' + d.tab, 'Element: ' + (d.path.join(' › ') || 'whole tab'), d.col && 'Column: ' + d.col, d.row && 'Row: ' + d.row, 'Version: ' + VERSION].filter(Boolean).join('\n'),
    note: $('repNote').value.trim(),
  };
}
// the text follows the choices above it, and keeps what was edited by hand around them
function sync(fresh) {
  const p = parts(), t = $('repText');
  if (fresh) t.value = p.head + '\n\n' + p.note;
  else {
    let v = t.value;
    if (p.head !== last.head) {
      const was = last.head.split('\n'), now = p.head.split('\n');
      if (v.includes(last.head)) v = v.replace(last.head, () => p.head);
      else if (was[0] !== now[0] && v.startsWith(was[0])) v = now[0] + v.slice(was[0].length);
    }
    if (p.note !== last.note) {
      if (last.note && v.includes(last.note)) { const i = v.lastIndexOf(last.note); v = v.slice(0, i) + p.note + v.slice(i + last.note.length); }
      else v = v.trimEnd() + '\n\n' + p.note;
    }
    t.value = v;
  }
  last = p;
  links();
}
function links() {
  const text = $('repText').value.trim();
  const q = new URLSearchParams({ title: kindWord() + ': ' + [picked.tab, ...picked.path, picked.col].filter(Boolean).join(' › '), body: text });
  $('repGh').href = REPO + '/issues/new?' + q;
  $('repCopy').textContent = 'Copy report';
}
function open() {
  $('repWhat').textContent = short(picked);
  $('repNote').value = '';
  dlg.querySelector('input[value=bug]').checked = true;
  sync(true);
  dlg.showModal();
  $('repNote').focus();
}
$('repClose').addEventListener('click', () => dlg.close());
$('repNote').addEventListener('input', () => sync());
dlg.querySelectorAll('input[name=repKind]').forEach((r) => r.addEventListener('change', () => sync()));
$('repText').addEventListener('input', links);
$('repCopy').addEventListener('click', async () => {
  const t = $('repText');
  let ok = false;
  try { await navigator.clipboard.writeText(t.value.trim()); ok = true; }
  catch (e) { t.select(); try { ok = document.execCommand('copy'); } catch (_) {} }
  $('repCopy').textContent = ok ? 'Copied' : 'Select the text to copy';
});
