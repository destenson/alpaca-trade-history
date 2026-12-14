// The shared market-data layer: every stock bar, stock snapshot, option snapshot, option chain and market clock the
// page downloads goes through here (Alpaca's methods in app.js call these), so the report, its live updates and the
// Strategy explorer read one cache and nothing is downloaded twice. Kept in memory for the page's lifetime, and on the
// device in its own IndexedDB database (see "saved bars" below): the report's saved history is unchanged, so the
// live app and /dev/ (same origin) keep reading it as before.
//
// When something is downloaded again ("settled until" rules, from hours.js):
//  - stock bars: kept per (symbol, timeframe, feed, adjustment). A request covered by what's kept is answered from
//    it while it's fresh (FRESH_MS), or while no stock session has traded since it was downloaded (Friday 20:00 to
//    Sunday 20:00, holidays). Otherwise only the bars that could still change are asked for: from the one that was
//    still open 20 minutes before the last download (the full feed's last 15 minutes can't be queried on free plans).
//    A split or dividend that rewrites adjusted history is caught by the report's own checks (split activities, and
//    its weekly full download); when a downloaded bar disagrees with a final one kept, the symbol's whole history is
//    downloaded again.
//    Earlier bars than kept are downloaded on their own and joined on (daily adjusted bars: all again).
//  - stock snapshots: kept for SNAP_MS, or while no stock session has traded since (the overnight feed's: while the
//    overnight session hasn't traded since).
//  - option snapshots and chains: kept for SNAP_MS, or while the options market has stayed closed since (from 15
//    minutes after a close to the next open: options don't trade overnight).
//  - the clock: kept until the market next opens or closes, at most CLOCK_MS.
//  - streamed symbols (stream.js): their prints and quotes are written into the kept snapshots as they arrive
//    (streamPatch), and the snapshots are kept for STREAM_SNAP_MS while they stream (for the Greeks, IV and daily bar
//    the stream doesn't carry). A download never puts back an older print or quote than a streamed one.
import { stockLive, nextStockOpen, nextOvernightOpen, nextOptionsOpen, stockSession, optionsOpen, justClosed, nyDay, nyAt, regularOpen, isTradingDay, SIP_DELAY_MS } from './hours.js';

export const FRESH_MS = 30e3, SNAP_MS = 4e3, CLOCK_MS = 10 * 60e3, STREAM_SNAP_MS = 5 * 60e3;
// how far back the 5-minute bars go (the report's and the explorer's pace bars, and the day ranges), so they share one download
export const INTRADAY_DAYS = 14;
const TF_MS = { '1Min': 6e4, '5Min': 3e5, '15Min': 9e5, '30Min': 18e5, '1Hour': 36e5, '1Day': 864e5 };
const tfMs = (tf) => TF_MS[tf] ?? 6e4;
const iso = (ms) => new Date(ms).toISOString().replace(/\.\d{3}Z$/, 'Z');

// requests made through the layer, by kind, and how many were answered from the cache (for measuring)
export const stats = { net: {}, hit: {} };
const count = (kind, hit) => { const m = hit ? stats.hit : stats.net; m[kind] = (m[kind] || 0) + 1; };

/** Whether nothing a stock session trades could have changed data downloaded at `at` (complete to `at` less the
 *  full feed's delay) by `now`. */
export const stocksSettled = (at, now = Date.now()) => !stockLive(at - SIP_DELAY_MS) && !stockLive(at) && nextStockOpen(at) > now;
/** The same for the overnight feed's snapshots, which only change while the overnight session (20:00 to 4:00) trades:
 *  downloaded outside it (a minute past its end, for the last prints to arrive), and it hasn't started again since. */
export const overnightSettled = (at, now = Date.now()) => stockSession(at) !== 'overnight' && stockSession(at - 60e3) !== 'overnight' && nextOvernightOpen(at) > now;
/** The same for option quotes: downloaded while the options market was closed (and not in the 15 minutes after a
 *  close), and it hasn't opened since. With `sym` (a contract or an underlying), by the sessions that underlying's
 *  options trade in, the Early Morning and After Hours sessions included. */
export function optionsSettled(at, now = Date.now(), sym = null) {
  const und = sym ? (/^([A-Z.]+)\d{6}[CP]\d{8}$/.exec(sym)?.[1] || sym) : null;
  if (und) return !optionsOpen(at, und) && !justClosed(at, undefined, und) && now < nextOptionsOpen(at, und);
  if (optionsOpen(at) || justClosed(at)) return false;
  // the next regular open after `at`
  let day = nyDay(at);
  if (at >= regularOpen(day)) day = nextDay(day);
  while (!isTradingDay(day)) day = nextDay(day);
  return now < regularOpen(day);
}
const nextDay = (day) => { const d = new Date(day + 'T12:00:00Z'); d.setUTCDate(d.getUTCDate() + 1); return d.toISOString().slice(0, 10); };

// one cache per set of keys (paper and live accounts can have different data subscriptions)
const stores = new Map();
function store(api) { return storeOf(api.dataKey || ''); }
function storeOf(id) {
  if (!stores.has(id)) stores.set(id, { tried: new Set(), bars: new Map(), snaps: new Map(), opts: new Map(), chains: new Map(), clock: null, busy: new Map(), streamed: null });
  return stores.get(id);
}
// one download at a time per cache entry: a request for an entry being downloaded waits for it, then reads it
async function serial(s, keys, fn) {
  const wait = [...new Set(keys)].map((k) => s.busy.get(k)).filter(Boolean);
  if (wait.length) { await Promise.allSettled(wait); return serial(s, keys, fn); }
  const p = fn();
  for (const k of keys) s.busy.set(k, p);
  try { return await p; } finally { for (const k of keys) if (s.busy.get(k) === p) s.busy.delete(k); }
}

// ----------------------------------------------------------------------------------- saved bars
// Stock bars are also saved on this device (app.js supplies `saved`: get(id) and put(id, entry), encrypted in their
// own IndexedDB database, which the live app's older code never opens), so a new page loads them instead of
// downloading them again. 1-minute bars aren't saved (they're only needed for the latest session); an entry is
// written when its history grows, and for new latest bars at most every SAVE_MS, and intraday bars older than KEEP_INTRADAY_DAYS are dropped from it. Adjusted daily
// history is downloaded again in full every FULL_DAYS (dividends rewrite it).
export const SAVE_MS = 5 * 60e3, KEEP_INTRADAY_DAYS = 120, FULL_DAYS = 7;
let saved = null;
export function useSaved(store) { saved = store; }
const savable = (timeframe) => timeframe !== '1Min';
const slim = (b) => ({ t: b.t, o: b.o, h: b.h, l: b.l, c: b.c, v: b.v });
async function loadSaved(s, api, keys) {
  if (!saved) return;
  await Promise.all(keys.filter((k) => !s.bars.has(k) && !s.tried.has(k)).map(async (k) => {
    s.tried.add(k);
    try {
      const e = await saved.get(`${api.dataKey || ''}|${k}`);
      if (e && Array.isArray(e.list) && !s.bars.has(k)) s.bars.set(k, { ...e, savedAt: Date.now() });
    } catch (_) { /* unreadable: downloaded again */ }
  }));
}
function saveLater(s, api, k, timeframe, now, grew = false) {
  const e = s.bars.get(k);
  // new history (a first, earlier or full download) is saved at once; new latest bars at most every SAVE_MS
  // (and at once when no stock session can change them before the next one opens, so a new page needn't download them)
  const quiet = stocksSettled(now, now) && !e.savedQuiet;
  if (!saved || !e || !savable(timeframe) || (!grew && !quiet && now - (e.savedAt || 0) < SAVE_MS)) return;
  e.savedQuiet = stocksSettled(now, now);
  e.savedAt = now;
  let { from, list } = e;
  if (timeframe !== '1Day') {
    const cut = now - KEEP_INTRADAY_DAYS * 864e5;
    if (from < cut) { from = cut; list = list.filter((b) => Date.parse(b.t) >= cut); }
  }
  saved.put(`${api.dataKey || ''}|${k}`, { from, list: list.map(slim), at: e.at, end: e.end, fullAt: e.fullAt }).catch(() => {});
}

// Snapshots, option chains, the clock and the explorer's contract lists are saved too, while the market that moves
// them is closed (downloaded when their `settled` rule already held), so a reload or a new page reads them instead of
// downloading them again until it opens. Records of these kinds carry when they can be dropped (`drop`), and app.js
// drops the stale ones when the page loads.
export const KEEP_CLOSED_DAYS = 5;
/** A record saved under `k` (without the keys' prefix), or null. */
export async function savedGet(api, k) {
  if (!saved) return null;
  try { return await saved.get(`${api.dataKey || ''}|${k}`); } catch (_) { return null; }
}
/** Saves `entry` under `k` (without the keys' prefix), to be dropped after KEEP_CLOSED_DAYS. */
export function savedPut(api, k, entry, now = Date.now()) {
  if (saved) saved.put(`${api.dataKey || ''}|${k}`, entry, now + KEEP_CLOSED_DAYS * 864e5).catch(() => {});
}
// the kept entries of `map` under `keys` (each once a page) that aren't in memory yet, from the device
async function loadKept(s, api, map, keys, prefix) {
  if (!saved) return;
  await Promise.all(keys.filter((k) => !map.has(k) && !s.tried.has(`${prefix}|${k}`)).map(async (k) => {
    s.tried.add(`${prefix}|${k}`);
    const e = await savedGet(api, `${prefix}|${k}`);
    if (e && typeof e.at === 'number' && !map.has(k)) map.set(k, e);
  }));
}

// ------------------------------------------------------------------------------------------- stock bars
/** Stock bars through the cache. `net(symbols, timeframe, start, {adjustment, end})` downloads (Alpaca.fetchBars:
 *  {bars, end}); `feedMode` is the header's Feed. Returns what `net` would: {bars: {symbol: [raw bar]} from `start`,
 *  in time order, end: the time (ms) they reach}. A request with an `end` goes straight to the network. */
export async function stockBars(api, net, feedMode, symbols, timeframe, start, { adjustment, end: until } = {}) {
  if (until != null) { count(`bars ${timeframe}`, false); return net(symbols, timeframe, start, { adjustment, end: until }); }
  const s = store(api), adj = adjustment || 'raw', startMs = Date.parse(start);
  const key = (sym) => `${sym}|${timeframe}|${feedMode}|${adj}`;
  const syms = [...new Set(symbols)];
  // only the symbols asked for: another kept symbol's latest bars are downloaded when it's asked for itself (riding
  // along here, they were downloaded for nothing whenever nobody asked for them within FRESH_MS)
  return serial(s, syms.map(key), async () => {
    await loadSaved(s, api, syms.map(key));
    const now = Date.now();
    const fresh = (e) => e && now - e.at < FRESH_MS || (e && stocksSettled(e.at, now));
    // per symbol: nothing to do, a tail (bars that can still change), or a head (earlier bars than kept) and a tail
    const tails = new Map(), heads = new Map(), full = [];
    for (const sym of syms) {
      const e = s.bars.get(key(sym));
      if (!e) { full.push(sym); continue; }
      // adjusted daily history: all of it again every FULL_DAYS
      if (timeframe === '1Day' && adj === 'all' && !(now - (e.fullAt ?? e.at) < FULL_DAYS * 864e5)) { full.push(sym); continue; }
      // (only when a bar can start before the kept ones: requests made moments apart ask from moments apart)
      if (e.from > startMs && lastBarStart(e.from, timeframe) >= startMs) {
        if (timeframe === '1Day' && adj === 'all') { full.push(sym); continue; }   // adjusted history: one scale
        heads.set(sym, e.from);
      }
      if (!fresh(e)) tails.set(sym, tailStart(e, timeframe));
    }
    // symbols whose downloads start within 3 days of each other share one, from the earliest start
    const group = (m) => {
      const g = new Map();
      let from = null;
      for (const [sym, t] of [...m].sort((x, y) => y[1] - x[1])) {
        if (from === null || from - t > 3 * 864e5) { from = t; g.set(from, []); }
        g.get(from).push(sym);
      }
      return new Map([...g].map(([, list]) => [Math.min(...list.map((sym) => m.get(sym))), list]));
    };
    const got = async (list, from, opts = {}) => { count(`bars ${timeframe}`, false); return net(list, timeframe, iso(from), { adjustment, ...opts }); };
    if (full.length) {
      // from the request's start, or from earlier when a kept symbol (downloaded again in full) reached further back
      const from = Math.min(startMs, ...full.map((sym) => s.bars.get(key(sym))?.from ?? Infinity));
      const r = await got(full, from);
      for (const sym of full) s.bars.set(key(sym), { from, list: r.bars[sym] || [], at: now, end: r.end, fullAt: now });
    }
    for (const [, list] of group(heads)) {
      // to the latest of their first kept bars: each keeps only what comes before its own
      const r = await got(list, startMs, { end: Math.max(...list.map((sym) => heads.get(sym))) - 1000 });
      for (const sym of list) {
        const e = s.bars.get(key(sym)), cut = e.list.length ? Date.parse(e.list[0].t) : Infinity;
        e.list = [...(r.bars[sym] || []).filter((b) => Date.parse(b.t) < cut), ...e.list];
        e.from = startMs;
      }
    }
    // today's daily bar is the same adjusted or not (adjustments rewrite only earlier bars): a symbol whose other
    // adjustment was downloaded moments ago from no later than this one's tail takes today's bars from it
    if (timeframe === '1Day') {
      const today = nyAt(nyDay(now), 0), other = adj === 'all' ? 'raw' : adj === 'raw' ? 'all' : null;
      for (const [sym, from] of [...tails]) {
        const o = other && s.bars.get(`${sym}|${timeframe}|${feedMode}|${other}`), e = s.bars.get(key(sym));
        if (!o || from < today || now - o.at >= FRESH_MS || o.from > from || s.busy.has(`${sym}|${timeframe}|${feedMode}|${other}`)) continue;
        e.list = [...e.list.filter((b) => Date.parse(b.t) < from), ...o.list.filter((b) => Date.parse(b.t) >= from)];
        e.at = o.at; e.end = o.end;
        tails.delete(sym);
        count(`bars ${timeframe}`, true);
      }
    }
    const redo = [];
    for (const [from, list] of group(tails)) {
      const r = await got(list, from);
      for (const sym of list) {
        const e = s.bars.get(key(sym)), more = r.bars[sym] || [];
        // only bars that were final when kept are compared (the download overlaps them only when grouped)
        const own = tails.get(sym);
        if (adj === 'all' && rescaled(e.list.filter((b) => Date.parse(b.t) < own), more)) { redo.push(sym); continue; }
        e.list = [...e.list.filter((b) => Date.parse(b.t) < from), ...more];
        e.at = now; e.end = r.end;
      }
    }
    if (redo.length) {
      const from = Math.min(startMs, ...redo.map((sym) => s.bars.get(key(sym)).from));
      const r = await got(redo, from);
      for (const sym of redo) s.bars.set(key(sym), { from, list: r.bars[sym] || [], at: now, end: r.end, fullAt: now });
    }
    const grew = new Set([...full, ...heads.keys(), ...redo]);
    for (const sym of new Set([...grew, ...tails.keys()])) saveLater(s, api, key(sym), timeframe, now, grew.has(sym));
    if (!full.length && !heads.size && !tails.size) count(`bars ${timeframe}`, true);
    const out = {};
    let end = Infinity;
    for (const sym of syms) {
      const e = s.bars.get(key(sym));
      end = Math.min(end, e.end);
      const list = e.list.filter((b) => Date.parse(b.t) >= startMs);
      if (list.length) out[sym] = list;
    }
    return { bars: out, end: Number.isFinite(end) ? end : now };
  });
}
// where a kept symbol's next download starts: the bars that could still change when it was last downloaded, and
// none before. Bars ending before then (its time less the full feed's 16-minute delay, 5 for its rounding and a few minutes' margin) are
// final; the download starts at the bar that was still open then (intraday bars are aligned to their length; a daily
// bar starts at midnight New York), so every symbol downloaded at the same time shares one download.
function tailStart(e, timeframe) {
  const settled = e.at - SIP_DELAY_MS - 9 * 6e4;     // (the full feed's end is rounded down to 5 minutes)
  if (timeframe === '1Day') return Math.max(e.from, nyAt(nyDay(settled), 0));
  const len = tfMs(timeframe);
  return Math.max(e.from, Math.floor(settled / len) * len);
}
// the start of the last bar that begins before `t` (intraday bars are aligned to their length; a daily bar starts at
// midnight New York)
function lastBarStart(t, timeframe) {
  if (timeframe === '1Day') return nyAt(nyDay(t - 1), 0);
  const len = tfMs(timeframe);
  return (Math.ceil(t / len) - 1) * len;
}
// whether freshly downloaded adjusted bars disagree with the kept ones where they overlap (a split or a dividend)
function rescaled(old, fresh) {
  const prev = new Map(old.map((b) => [b.t, +b.c]));
  return fresh.some((b) => prev.has(b.t) && Math.abs(+b.c / prev.get(b.t) - 1) > 0.005);
}

// --------------------------------------------------------------------------------------- snapshots
/** Per-symbol snapshots through the cache: `kind` names the book (e.g. 'stock default', 'stock overnight',
 *  'option'), `net(symbols)` downloads {symbol: snapshot}, `settled(at, now)` says whether a snapshot downloaded at
 *  `at` still holds. Symbols the download had nothing for are asked for again after SNAP_MS (in the overnight feed: once it
 *  could have them). */
export async function snapshots(api, kind, symbols, net, settled) {
  const s = store(api), now = Date.now(), map = kind.startsWith('option') ? s.opts : s.snaps;
  const key = (sym) => `${kind}|${sym}`;
  const syms = [...new Set(symbols)];
  return serial(s, syms.map(key), async () => {
    await loadKept(s, api, map, syms.map(key), 'snap');
    // a miss isn't kept long; a streamed symbol's snapshot is kept while it streams
    // (the overnight feed has nothing for a symbol that hasn't traded in it: that holds as long as a snapshot would)
    // (nor has an option contract that a download answering for others had nothing for: `m`)
    const ok = (sym, e) => e && (now - e.at < (e.v && streams(s, kind, sym) ? STREAM_SNAP_MS : SNAP_MS) || ((e.v || e.m || kind === 'stock overnight') && settled(e.at, now, sym)));
    const need = syms.filter((sym) => !ok(sym, map.get(key(sym))));
    if (need.length) {
      count(`snapshots ${kind}`, false);
      const got = await net(need), answered = kind === 'option' && Object.keys(got).length > 0;
      for (const sym of need) {
        const old = map.get(key(sym)), v = got[sym] ?? null, m = !v && answered;
        map.set(key(sym), { at: now, v: old?.p && v ? newer(old.v, v) : v, p: old?.p && !!v, m });
        // downloaded while its market is closed: kept on the device until it opens
        if ((v || m || kind === 'stock overnight') && settled(now, now, sym)) savedPut(api, `snap|${key(sym)}`, { at: now, v, m }, now);
      }
    } else count(`snapshots ${kind}`, true);
    const out = {};
    for (const sym of syms) { const v = map.get(key(sym))?.v; if (v) out[sym] = v; }
    return out;
  });
}

/** One expiration's option chain snapshots (optionally a strike range) through the cache: `net()` downloads
 *  {rows: {contract: snapshot}, feed}. */
export async function optionChain(api, und, exp, range, net) {
  const s = store(api), k = `${und}|${exp}|${range?.gte ?? ''}|${range?.lte ?? ''}`;
  return serial(s, [`chain|${k}`], async () => {
    await loadKept(s, api, s.chains, [k, ...(range ? [`${und}|${exp}||`] : [])], 'chain');
    const now = Date.now(), e = s.chains.get(k);
    if (e && (now - e.at < SNAP_MS || optionsSettled(e.at, now, und))) { count('option chain', true); return e.v; }
    // the whole expiration kept covers a strike range of it
    const whole = range && s.chains.get(`${und}|${exp}||`);
    if (whole && (now - whole.at < SNAP_MS || optionsSettled(whole.at, now, und))) {
      count('option chain', true);
      const rows = Object.fromEntries(Object.entries(whole.v.rows).filter(([sym]) => {
        const k1 = +sym.slice(-8) / 1000;
        return !(range.gte != null && k1 < +range.gte) && !(range.lte != null && k1 > +range.lte);
      }));
      return { rows, feed: whole.v.feed };
    }
    count('option chain', false);
    const v = await net();
    s.chains.set(k, { at: now, v });
    if (optionsSettled(now, now, und)) savedPut(api, `chain|${k}`, { at: now, v }, now);
    return v;
  });
}

/** Several expirations' whole option chains in one download (and its pages) through the cache: `net(from, to)`
 *  downloads {rows: {contract: snapshot}, feed} for every expiration from `from` to `to`. Each expiration is kept
 *  as optionChain keeps it, so a later optionChain call for one of them is answered from here. {exp: {rows, feed}} */
export async function optionChains(api, und, exps, net) {
  const s = store(api), list = [...new Set(exps)].sort();
  const k = (exp) => `${und}|${exp}||`;
  return serial(s, list.map((exp) => `chain|${k(exp)}`), async () => {
    await loadKept(s, api, s.chains, list.map(k), 'chain');
    const now = Date.now(), out = {};
    const kept = (exp) => { const e = s.chains.get(k(exp)); return e && (now - e.at < SNAP_MS || optionsSettled(e.at, now, und)) ? e : null; };
    const need = list.filter((exp) => !kept(exp));
    count('option chain', !need.length);
    if (need.length) {
      const v = await net(need[0], need[need.length - 1]);
      const by = Object.fromEntries(need.map((exp) => [exp, {}]));
      for (const [sym, snap] of Object.entries(v.rows || {})) {
        const d = sym.slice(-15, -9), exp = `20${d.slice(0, 2)}-${d.slice(2, 4)}-${d.slice(4, 6)}`;
        if (by[exp]) by[exp][sym] = snap;
      }
      const keep = optionsSettled(now, now, und);
      for (const exp of need) {
        s.chains.set(k(exp), { at: now, v: { rows: by[exp], feed: v.feed } });
        if (keep) savedPut(api, `chain|${k(exp)}`, s.chains.get(k(exp)), now);
      }
    }
    for (const exp of list) out[exp] = s.chains.get(k(exp)).v;
    return out;
  });
}

/** The market clock through the cache: kept until the market next opens or closes, at most CLOCK_MS; the kept copy's
 *  timestamp is the current time. */
export async function clock(api, net) {
  const s = store(api);
  // while closed, the next open is known: a page loaded before it reads the clock it saved (as the open makes it stale)
  const kept = (c, now) => c && now < c.flip && (now - c.at < CLOCK_MS || (c.v && !c.v.is_open && c.saved));
  const answer = (c, now) => { count('clock', true); return { ...c.v, timestamp: new Date(now).toISOString() }; };
  if (kept(s.clock, Date.now())) return answer(s.clock, Date.now());
  return serial(s, ['clock'], async () => {
    if (!s.clock && !s.tried.has('clock') && saved) {
      s.tried.add('clock');
      const c = await savedGet(api, 'clock');
      if (c && typeof c.at === 'number' && c.v && !s.clock) s.clock = { ...c, saved: true };
    }
    const now = Date.now();
    if (kept(s.clock, now)) return answer(s.clock, now);
    count('clock', false);
    const v = await net();
    const flip = Date.parse(v?.is_open ? v?.next_close : v?.next_open) || now + CLOCK_MS;
    s.clock = { at: Date.now(), v, flip };
    if (v && !v.is_open && flip > now) savedPut(api, 'clock', s.clock, now);
    return v;
  });
}

// ----------------------------------------------------------------------------------------- streams
// the books a stream writes into: option quotes and trades into 'option', stock trades into the usual stock books
// (not 'stock overnight', a feed of its own)
const STREAM_BOOKS = { option: ['option'], stock: ['stock default', 'stock iex'] };
const streams = (s, kind, sym) => !!s.streamed && (kind === 'option' ? s.streamed.option.has(sym) : STREAM_BOOKS.stock.includes(kind) && s.streamed.stock.has(sym));
const tOf = (x) => Date.parse(x?.t || '') || 0;
// a downloaded snapshot, keeping the kept one's print and quote where they're newer
function newer(old, v) {
  const out = { ...v };
  for (const f of ['latestTrade', 'latestQuote']) if (old?.[f] && tOf(old[f]) > tOf(v[f])) out[f] = old[f];
  return out;
}
/** Which symbols stream now for these keys (`dataKey`: the Alpaca client's): {stocks, options}, or null for none. */
export function setStreamed(dataKey, subs) {
  storeOf(dataKey).streamed = subs ? { stock: new Set(subs.stocks || []), option: new Set(subs.options || []) } : null;
}
/** A streamed print or quote (`field`: 'latestTrade' or 'latestQuote') for `sym` (`kind`: 'stock' or 'option'): written
 *  into the kept snapshots that are older. A symbol with no snapshot kept yet waits for its first download. */
export function streamPatch(dataKey, kind, sym, field, value) {
  const s = stores.get(dataKey);
  if (!s || !value) return;
  const map = kind === 'option' ? s.opts : s.snaps;
  for (const book of STREAM_BOOKS[kind] || []) {
    const k = `${book}|${sym}`, e = map.get(k);
    if (!e?.v || tOf(e.v[field]) >= tOf(value)) continue;
    map.set(k, { ...e, v: { ...e.v, [field]: value }, p: true });
  }
}
