// Live data over Alpaca's websockets, so live updates don't download every quote and order again.
//
// Three streams, one connection each:
//  - orders: the trading stream's trade_updates. An event, or a (re)connection (which may have missed some), tells the
//    page to download positions and open orders again (start's onOrder); while it's connected they aren't polled.
//  - stocks: trades from the stock stream, at most STOCK_MAX symbols (the free plan's cap). The header's Feed at
//    sip asks for the full feed's stream and takes IEX's when the plan refuses it; otherwise IEX.
//  - options: quotes and trades from the options stream (OPRA, the indicative feed when the plan refuses it), at most
//    OPTION_MAX contracts. It sends MessagePack only, even to a browser, so this file encodes and decodes it.
// Streamed prints and quotes go into the shared cache (data.js): the snapshots of streamed symbols are then kept fresh
// for data.STREAM_SNAP_MS (Greeks, IV and daily bars come from those downloads) instead of a few seconds. When a
// stream isn't connected, the page downloads as it did before.
//
// Alpaca allows one connection per account and endpoint, and every tab of this site shares it (the live app and /dev/
// too: one origin). So one tab holds the connections (a Web Lock per account) and passes everything it receives to
// the others on a BroadcastChannel; every tab tells it which symbols it wants (want()). When it closes, another
// tab takes the lock and connects.
import * as data from './data.js';

const STOCK_MAX = 30, OPTION_MAX = 200;
const DATA_WS = 'wss://stream.data.alpaca.markets';
const TRADING_WS = { live: 'wss://api.alpaca.markets/stream', paper: 'wss://paper-api.alpaca.markets/stream' };
const WANT_EVERY = 30e3, WANT_TTL = 3 * 60e3;   // tabs repeat what they want; a tab silent for WANT_TTL is gone
const NAME = 'alpaca-analyzer.stream.v1';
// what the streams accept: one symbol of another form (a position held under its CUSIP) fails the whole subscription
// ("400 invalid syntax")
const TICKER = /^[A-Z][A-Z.]{0,9}$/, OCC = /^[A-Z][A-Z0-9.]{0,5}\d{6}[CP]\d{8}$/;

const tab = Math.random().toString(36).slice(2);
const mine = {};        // what this tab wants, by tag ('report', 'explorer'): {stocks: [...], options: [...]}
let cur = null;         // the account streaming: {creds, dataKey, feed, onOrder, chan, abort, release, leader, socks, wants, subs}

/** Start streaming for these keys (nothing without both key and secret: a socket can't use the cloud proxy's
 *  headers). `feed()` is the header's Feed; `onOrder(event)` hears every order event, and 'resync' when events may
 *  have been missed. */
export function start(creds, { feed, onOrder }) {
  if (!creds?.key || !creds?.secret || !navigator.locks || typeof BroadcastChannel === 'undefined') return;
  const dataKey = `${creds.env}|${creds.key}`;
  if (cur?.dataKey === dataKey) return;
  stop();
  const c = cur = { creds, dataKey, feed, onOrder, chan: null, abort: new AbortController(), release: null, leader: false,
    socks: null, wants: new Map(), subs: { stocks: [], options: [], orders: false } };
  crypto.subtle.digest('SHA-256', new TextEncoder().encode(dataKey)).then((h) => {
    if (cur !== c) return;
    const id = [...new Uint8Array(h).slice(0, 12)].map((x) => x.toString(16).padStart(2, '0')).join('');
    c.chan = new BroadcastChannel(`${NAME}.${id}`);
    c.chan.onmessage = (e) => heard(c, e.data);
    tellWants(c);
    c.wantTimer = setInterval(() => tellWants(c), WANT_EVERY);
    navigator.locks.request(`${NAME}.${id}`, { signal: c.abort.signal }, () => new Promise((release) => {
      if (cur !== c) { release(); return; }
      c.release = release;
      lead(c);
    })).catch(() => { /* stopped while waiting */ });
  });
}

/** Stop streaming (and give up the connections to another tab). */
export function stop() {
  const c = cur;
  if (!c) return;
  cur = null;
  clearInterval(c.wantTimer);
  c.abort.abort();
  for (const s of Object.values(c.socks || {})) s.close();
  try { c.chan?.postMessage({ t: 'bye', tab }); c.chan?.close(); } catch (_) { /* closed */ }
  c.release?.();
  data.setStreamed(c.dataKey, null);
}

/** What this tab wants streamed under `tag` ({stocks, options}, most important first); a tag's last call wins. */
export function want(tag, w) {
  mine[tag] = { stocks: [...new Set(w.stocks || [])], options: [...new Set(w.options || [])] };
  if (cur) tellWants(cur);
}

/** Whether order events are streaming now (here or in the tab that holds the connections). */
export const ordersLive = () => !!cur?.subs.orders;

// ------------------------------------------------------------------------------------- between tabs
function tellWants(c) {
  if (c.leader) { c.wants.set(tab, { at: Date.now(), w: mine }); resubscribe(c); }
  else c.chan?.postMessage({ t: 'want', tab, w: mine });
}
function heard(c, m) {
  if (cur !== c || !m) return;
  if (c.leader) {
    if (m.t === 'want') { c.wants.set(m.tab, { at: Date.now(), w: m.w }); resubscribe(c); }
    else if (m.t === 'bye') { c.wants.delete(m.tab); resubscribe(c); }
    return;
  }
  if (m.t === 'hello') {                 // another tab took over the connections: it hears what we want
    tellWants(c);
    setSubs(c, { stocks: [], options: [], orders: false });
  } else if (m.t === 'subs') setSubs(c, m.subs);
  else if (m.t === 'items') for (const it of m.items) use(c, it);
}
// the symbols streaming now: the cache keeps their snapshots fresh; orders coming back on means some were missed
function setSubs(c, subs) {
  const back = subs.orders && !c.subs.orders;
  c.subs = subs;
  data.setStreamed(c.dataKey, subs);
  if (back) c.onOrder?.('resync');
}
function use(c, it) {
  if (it.k === 'order') c.onOrder?.(it.ev);
  else data.streamPatch(c.dataKey, it.k, it.S, it.f, it.v);
}

// ------------------------------------------------------------------------------- the connections
function lead(c) {
  c.leader = true;
  c.chan?.postMessage({ t: 'hello', tab });
  c.wants.set(tab, { at: Date.now(), w: mine });
  const items = (list) => {
    if (cur !== c || !list.length) return;
    for (const it of list) use(c, it);
    c.chan?.postMessage({ t: 'items', items: list });
  };
  const publish = () => {
    if (cur !== c) return;
    const { stocks, options, orders } = c.socks;
    const subs = { stocks: stocks.live ? stocks.confirmed.trades || [] : [], options: options.live ? options.confirmed.quotes || [] : [], orders: orders.live };
    setSubs(c, subs);
    c.chan?.postMessage({ t: 'subs', subs });
  };
  const stockUrls = c.feed?.() === 'sip' ? [`${DATA_WS}/v2/sip`, `${DATA_WS}/v2/iex`] : [`${DATA_WS}/v2/iex`];
  c.socks = {
    stocks: marketSocket(c, 'stock', stockUrls, false, STOCK_MAX, items, publish),
    options: marketSocket(c, 'option', [`${DATA_WS}/v1beta1/opra`, `${DATA_WS}/v1beta1/indicative`], true, OPTION_MAX, items, publish),
    orders: orderSocket(c, items, publish),
  };
  resubscribe(c);
}

// what every tab wants, the report's symbols (this tab's first) before the rest, within each stream's cap
function resubscribe(c) {
  if (!c.leader || !c.socks) return;
  const now = Date.now();
  for (const [t, x] of c.wants) if (t !== tab && now - x.at > WANT_TTL) c.wants.delete(t);
  const all = [c.wants.get(tab), ...[...c.wants].filter(([t]) => t !== tab).map(([, x]) => x)].filter(Boolean).map((x) => x.w || {});
  const pick = (field) => [...new Set([...all.flatMap((w) => w.report?.[field] || []),
    ...all.flatMap((w) => Object.entries(w).filter(([tag]) => tag !== 'report').flatMap(([, x]) => x[field] || []))])];
  const stocks = pick('stocks').filter((x) => TICKER.test(x)).slice(0, c.socks.stocks.cap);
  const options = pick('options').filter((x) => OCC.test(x)).slice(0, c.socks.options.cap);
  c.socks.stocks.set({ trades: stocks });
  c.socks.options.set({ quotes: options, trades: options });
}

// One market-data stream: connect (the next of `urls` after the plan refuses one), authenticate, keep the
// subscriptions to what set() last asked for, and reconnect after a drop (waiting longer each time).
function marketSocket(c, kind, urls, binary, cap, items, publish) {
  const s = { cap, live: false, confirmed: {}, want: {}, sent: {}, ws: null, at: 0, delay: 0, dead: false, closed: false, timer: null };
  const send = (o) => { try { s.ws.send(binary ? mpEncode(o) : JSON.stringify(o)); } catch (_) { /* closing */ } };
  s.set = (want) => {
    s.want = want;
    if (!s.live) return;
    const sub = {}, unsub = {};
    for (const ch of new Set([...Object.keys(want), ...Object.keys(s.sent)])) {
      const next = new Set(want[ch] || []), prev = s.sent[ch] || new Set();
      const add = [...next].filter((x) => !prev.has(x)), drop = [...prev].filter((x) => !next.has(x));
      if (add.length) sub[ch] = add;
      if (drop.length) unsub[ch] = drop;
      s.sent[ch] = next;
    }
    if (Object.keys(unsub).length) send({ action: 'unsubscribe', ...unsub });
    if (Object.keys(sub).length) send({ action: 'subscribe', ...sub });
  };
  const open = () => {
    if (s.closed || s.dead) return;
    s.ws = new WebSocket(urls[s.at]);
    s.ws.binaryType = 'arraybuffer';
    s.ws.onmessage = (e) => {
      let msgs;
      try { msgs = binary || typeof e.data !== 'string' ? mpDecode(new Uint8Array(e.data)) : JSON.parse(e.data); }
      catch (_) { return; }
      const out = [];
      for (const m of Array.isArray(msgs) ? msgs : [msgs]) {
        if (m.T === 'success' && m.msg === 'connected') send({ action: 'auth', key: c.creds.key, secret: c.creds.secret });
        else if (m.T === 'success' && m.msg === 'authenticated') { s.live = true; s.delay = 0; s.sent = {}; s.set(s.want); }
        else if (m.T === 'subscription') { s.confirmed = m; publish(); }
        else if (m.T === 't' || m.T === 'q') {
          const { T, S, ...v } = m;
          if (typeof v.t !== 'string') v.t = new Date(+v.t || Date.now()).toISOString();
          out.push({ k: kind, S, f: T === 't' ? 'latestTrade' : 'latestQuote', v });
        } else if (m.T === 'error') {
          // the plan doesn't include this feed (OPRA, the full feed): on to the next one, quietly
          if (!s.live && (m.code === 409 || m.code === 410) && s.at < urls.length - 1) { s.at++; s.delay = 0; s.ws.close(); continue; }
          console.warn(`Alpaca ${kind} stream (${urls[s.at]}): ${m.code} ${m.msg}`);
          if (m.code === 402) s.dead = true;                                   // the keys were refused
          else if (m.code === 406) s.delay = Math.max(s.delay, 60e3);          // another connection holds it
          else if (m.code === 405) { s.cap = Math.max(1, Math.floor(s.cap * 0.8)); resubscribe(c); }   // a lower cap
        }
      }
      items(out);
    };
    s.ws.onclose = () => {
      const was = s.live;
      s.live = false; s.confirmed = {}; s.sent = {};
      if (was) publish();
      if (s.closed || s.dead) return;
      s.delay = Math.min(Math.max(s.delay * 2, 2e3), 5 * 60e3);
      s.timer = setTimeout(open, s.delay);
    };
  };
  s.close = () => { s.closed = true; clearTimeout(s.timer); try { s.ws?.close(); } catch (_) { /* closed */ } };
  open();
  return s;
}

// The trading stream's order events (JSON, in binary frames from some endpoints).
function orderSocket(c, items, publish) {
  const s = { live: false, ws: null, delay: 0, dead: false, closed: false, timer: null };
  const open = () => {
    if (s.closed || s.dead) return;
    s.ws = new WebSocket(TRADING_WS[c.creds.env] || TRADING_WS.live);
    s.ws.binaryType = 'arraybuffer';
    const send = (o) => { try { s.ws.send(JSON.stringify(o)); } catch (_) { /* closing */ } };
    s.ws.onopen = () => send({ action: 'auth', key: c.creds.key, secret: c.creds.secret });
    s.ws.onmessage = (e) => {
      let m;
      try { m = JSON.parse(typeof e.data === 'string' ? e.data : new TextDecoder().decode(e.data)); } catch (_) { return; }
      if (m.stream === 'authorization') {
        if (m.data?.status === 'authorized') send({ action: 'listen', data: { streams: ['trade_updates'] } });
        else { s.dead = true; console.warn('Alpaca order stream: the keys were refused'); }
      } else if (m.stream === 'listening') {
        const on = (m.data?.streams || []).includes('trade_updates');
        if (on !== s.live) { s.live = on; if (on) s.delay = 0; publish(); }
      } else if (m.stream === 'trade_updates') items([{ k: 'order', ev: m.data?.event || 'update' }]);
    };
    s.ws.onclose = () => {
      if (s.live) { s.live = false; publish(); }
      if (s.closed || s.dead) return;
      s.delay = Math.min(Math.max(s.delay * 2, 2e3), 5 * 60e3);
      s.timer = setTimeout(open, s.delay);
    };
  };
  s.close = () => { s.closed = true; clearTimeout(s.timer); try { s.ws?.close(); } catch (_) { /* closed */ } };
  open();
  return s;
}

// ------------------------------------------------------------------------------------- MessagePack
// Just what the options stream uses: maps, arrays, strings, numbers, booleans, nil, binary and timestamps (as ISO
// strings).
export function mpDecode(b) {
  const dv = new DataView(b.buffer, b.byteOffset, b.byteLength), td = new TextDecoder();
  let i = 0;
  const str = (n) => { const s = td.decode(b.subarray(i, i + n)); i += n; return s; };
  const arr = (n) => { const a = new Array(n); for (let k = 0; k < n; k++) a[k] = read(); return a; };
  const map = (n) => { const o = {}; for (let k = 0; k < n; k++) { const key = read(); o[key] = read(); } return o; };
  const u64 = (at) => dv.getUint32(at) * 2 ** 32 + dv.getUint32(at + 4);
  const ext = (n) => {
    const type = dv.getInt8(i++), at = i;
    i += n;
    if (type !== -1) return null;
    let sec, ns = 0;
    if (n === 4) sec = dv.getUint32(at);
    else if (n === 8) { const hi = dv.getUint32(at), lo = dv.getUint32(at + 4); ns = hi >>> 2; sec = (hi & 3) * 2 ** 32 + lo; }
    else if (n === 12) { ns = dv.getUint32(at); sec = Number(dv.getBigInt64(at + 4)); }
    else return null;
    return new Date(sec * 1000 + Math.floor(ns / 1e6)).toISOString();
  };
  function read() {
    const x = b[i++];
    if (x <= 0x7f) return x;
    if (x >= 0xe0) return x - 0x100;
    if ((x & 0xf0) === 0x80) return map(x & 0x0f);
    if ((x & 0xf0) === 0x90) return arr(x & 0x0f);
    if ((x & 0xe0) === 0xa0) return str(x & 0x1f);
    let v;
    switch (x) {
      case 0xc0: return null;
      case 0xc2: return false;
      case 0xc3: return true;
      case 0xc4: v = b[i]; i += 1; i += v; return b.slice(i - v, i);
      case 0xc5: v = dv.getUint16(i); i += 2; i += v; return b.slice(i - v, i);
      case 0xc6: v = dv.getUint32(i); i += 4; i += v; return b.slice(i - v, i);
      case 0xc7: v = b[i]; i += 1; return ext(v);
      case 0xc8: v = dv.getUint16(i); i += 2; return ext(v);
      case 0xc9: v = dv.getUint32(i); i += 4; return ext(v);
      case 0xca: v = dv.getFloat32(i); i += 4; return v;
      case 0xcb: v = dv.getFloat64(i); i += 8; return v;
      case 0xcc: return b[i++];
      case 0xcd: v = dv.getUint16(i); i += 2; return v;
      case 0xce: v = dv.getUint32(i); i += 4; return v;
      case 0xcf: v = u64(i); i += 8; return v;
      case 0xd0: v = dv.getInt8(i); i += 1; return v;
      case 0xd1: v = dv.getInt16(i); i += 2; return v;
      case 0xd2: v = dv.getInt32(i); i += 4; return v;
      case 0xd3: v = Number(dv.getBigInt64(i)); i += 8; return v;
      case 0xd4: return ext(1);
      case 0xd5: return ext(2);
      case 0xd6: return ext(4);
      case 0xd7: return ext(8);
      case 0xd8: return ext(16);
      case 0xd9: v = b[i]; i += 1; return str(v);
      case 0xda: v = dv.getUint16(i); i += 2; return str(v);
      case 0xdb: v = dv.getUint32(i); i += 4; return str(v);
      case 0xdc: v = dv.getUint16(i); i += 2; return arr(v);
      case 0xdd: v = dv.getUint32(i); i += 4; return arr(v);
      case 0xde: v = dv.getUint16(i); i += 2; return map(v);
      case 0xdf: v = dv.getUint32(i); i += 4; return map(v);
      default: throw new Error(`MessagePack: unknown type 0x${x.toString(16)}`);
    }
  }
  return read();
}
// the requests this file sends: maps of strings, arrays of strings, booleans and small whole numbers
export function mpEncode(o) {
  const out = [], te = new TextEncoder();
  const len = (n, fix, b8, b16, b32) => {
    if (fix != null && n < 16) out.push(fix | n);
    else if (b8 != null && n < 256) out.push(b8, n);
    else if (n < 65536) out.push(b16, n >> 8, n & 255);
    else out.push(b32, (n >>> 24) & 255, (n >> 16) & 255, (n >> 8) & 255, n & 255);
  };
  const w = (v) => {
    if (v == null) out.push(0xc0);
    else if (v === true || v === false) out.push(v ? 0xc3 : 0xc2);
    else if (typeof v === 'number') {
      if (Number.isInteger(v) && v >= 0 && v < 128) out.push(v);
      else { const d = new DataView(new ArrayBuffer(8)); d.setFloat64(0, v); out.push(0xcb, ...new Uint8Array(d.buffer)); }
    } else if (typeof v === 'string') {
      const s = te.encode(v);
      if (s.length < 32) out.push(0xa0 | s.length); else len(s.length, null, 0xd9, 0xda, 0xdb);
      out.push(...s);
    } else if (Array.isArray(v)) { len(v.length, 0x90, null, 0xdc, 0xdd); v.forEach(w); }
    else { const e = Object.entries(v).filter(([, x]) => x !== undefined); len(e.length, 0x80, null, 0xde, 0xdf); for (const [k, x] of e) { w(k); w(x); } }
  };
  w(o);
  return new Uint8Array(out);
}
