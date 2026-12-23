// Alpaca Trade Analyzer - static, client-side front end.
// Data flow: browser -> Alpaca REST (GET only) -> bundle JSON -> analysis engine (Rust, WebAssembly) -> report HTML.
// Credentials never leave this page except in request headers to *.alpaca.markets (enforced by CSP).

import { initStrategies, analyze as analyzePayoff, sessionsTo, expDays, sessionHiLo, dayRange, pricing, PRICINGS, PRICING_KEY, model, MODELS, MODEL_KEY, kf, factorK, factorData, feed as FEED, FEEDS, FEED_KEY } from './strategies.js';
import * as data from './data.js';
import * as stream from './stream.js';
import { BENCHMARKS } from './benchmarks.js';
import { initBacktest } from './backtest.js';
import { qrSvg } from './qr.js';
import './bugreport.js';
import { nyDay as nyDayOf, nyMin as nyMinOf, nyAt, regularOpen, stockLive, inRegularHours, justClosed, optionsOpen, nextOptionsOpen, REGULAR_CLOSE, SIP_DELAY_MS, latestSessionOpen } from './hours.js';

const STORE_KEY = 'alpaca-analyzer.credentials.v1';
const TRADING = { live: 'https://api.alpaca.markets', paper: 'https://paper-api.alpaca.markets' };
const DATA = 'https://data.alpaca.markets';
const OCC = /^([A-Z0-9.]{1,6}?)(\d{6})([CP])(\d{8})$/;

const $ = (id) => document.getElementById(id);

// ------------------------------------------------------------------ credential storage
const b64 = (buf) => btoa(String.fromCharCode(...new Uint8Array(buf)));
const unb64 = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));

async function deriveKey(pass, salt) {
  const base = await crypto.subtle.importKey('raw', new TextEncoder().encode(pass), 'PBKDF2', false, ['deriveKey']);
  return crypto.subtle.deriveKey({ name: 'PBKDF2', salt, iterations: 310000, hash: 'SHA-256' }, base,
    { name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']);
}

async function saveCreds(creds, pass) {
  let rec;
  if (pass) {
    const salt = crypto.getRandomValues(new Uint8Array(16));
    const iv = crypto.getRandomValues(new Uint8Array(12));
    const key = await deriveKey(pass, salt);
    const ct = await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, key, new TextEncoder().encode(JSON.stringify(creds)));
    rec = { v: 1, enc: true, env: creds.env, salt: b64(salt), iv: b64(iv), ct: b64(ct) };
  } else {
    rec = { v: 1, enc: false, ...creds };
  }
  try { localStorage.setItem(STORE_KEY, JSON.stringify(rec)); return true; } catch (e) { return false; }
}

function loadRecord() {
  try { return JSON.parse(localStorage.getItem(STORE_KEY) || 'null'); } catch (e) { return null; }
}

async function decryptRecord(rec, pass) {
  const key = await deriveKey(pass, unb64(rec.salt));
  const pt = await crypto.subtle.decrypt({ name: 'AES-GCM', iv: unb64(rec.iv) }, key, unb64(rec.ct));
  return JSON.parse(new TextDecoder().decode(pt));
}

async function forget() {
  try { localStorage.removeItem(STORE_KEY); } catch (e) { /* storage unavailable */ }
  await lockDevice();
  location.reload();
}

// ------------------------------------------------- "keep unlocked on this device"
// After a passphrase unlock, the credentials are also encrypted under a random AES key that the browser
// generates as NON-EXTRACTABLE and keeps in IndexedDB. Scripts on this origin can ask the browser to
// decrypt with it, but nothing can read the key's bytes, so the stored data is useless if copied out of
// the browser profile. The unlock expires after 30 days without a visit, and Lock / Forget delete it.
const IDB_NAME = 'alpaca-analyzer';
const IDB_STORE = 'device';
const UNLOCK_ID = 'unlock';
const UNLOCK_DAYS = 30;

function idb() {
  return new Promise((resolve, reject) => {
    const r = indexedDB.open(IDB_NAME, 1);
    r.onupgradeneeded = () => r.result.createObjectStore(IDB_STORE);
    r.onsuccess = () => resolve(r.result);
    r.onerror = () => reject(r.error);
  });
}
async function idbDo(mode, fn) {
  const db = await idb();
  return new Promise((resolve, reject) => {
    const req = fn(db.transaction(IDB_STORE, mode).objectStore(IDB_STORE));
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

async function keepUnlocked(creds) {
  try {
    const key = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']);
    const iv = crypto.getRandomValues(new Uint8Array(12));
    const ct = await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, key, new TextEncoder().encode(JSON.stringify(creds)));
    await idbDo('readwrite', (st) => st.put({ key, iv, ct, expires: Date.now() + UNLOCK_DAYS * 864e5 }, UNLOCK_ID));
    return true;
  } catch (e) {
    console.warn('Could not keep the device unlocked:', e);
    return false;
  }
}

async function deviceUnlock() {
  try {
    const rec = await idbDo('readonly', (st) => st.get(UNLOCK_ID));
    if (!rec) return null;
    if (!(rec.expires > Date.now())) { await lockDevice(); return null; }
    const pt = await crypto.subtle.decrypt({ name: 'AES-GCM', iv: rec.iv }, rec.key, rec.ct);
    rec.expires = Date.now() + UNLOCK_DAYS * 864e5;          // sliding window
    await idbDo('readwrite', (st) => st.put(rec, UNLOCK_ID));
    return JSON.parse(new TextDecoder().decode(pt));
  } catch (e) {
    await lockDevice();
    return null;
  }
}

async function lockDevice() {
  try { await idbDo('readwrite', (st) => st.delete(UNLOCK_ID)); } catch (e) { /* IndexedDB unavailable */ }
  await clearCache();
  await clearSavedBars();
}

// ---------------------------------------------------------------------- data cache
// Account history (activities, daily bars, equity history) doesn't change once it's in the past, so it's
// kept in IndexedDB and each refresh downloads only what's new. It's account data, so it's stored
// AES-GCM-encrypted under its own random NON-EXTRACTABLE key (same protection as "keep unlocked"), one
// record per key pair. Lock and "Forget saved keys" delete it.
const CACHE_KEY_ID = 'cachekey';
const CACHE_VERSION = 1;
const BARS_FULL_DAYS = 7;       // re-download all bars weekly (adjusted history changes on dividends)

async function cacheId(creds) {
  const h = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(`${creds.env}:${creds.key}`));
  return 'cache:' + b64(h).slice(0, 22);
}
// one key creation at a time: saves running together (the report's and the saved bars') must not each make their own
let keyMaking = null;
async function cacheKey(create) {
  if (keyMaking) return keyMaking;
  const key = await idbDo('readonly', (st) => st.get(CACHE_KEY_ID));
  if (key || !create) return key;
  keyMaking ||= (async () => {
    const k = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']);
    await idbDo('readwrite', (st) => st.put(k, CACHE_KEY_ID));
    return k;
  })();
  return keyMaking.catch((e) => { keyMaking = null; throw e; });
}
async function loadCache(creds) {
  try {
    const id = await cacheId(creds);
    const rec = await idbDo('readonly', (st) => st.get(id));
    const key = rec && await cacheKey(false);
    if (!rec || !key) return null;
    const pt = await crypto.subtle.decrypt({ name: 'AES-GCM', iv: rec.iv }, key, rec.ct);
    const c = JSON.parse(new TextDecoder().decode(pt));
    return c.v === CACHE_VERSION ? c : null;
  } catch (e) {
    console.warn('Ignoring unreadable data cache:', e);
    return null;
  }
}
// whether history is saved for these keys (and still readable)
async function hasCache(creds) {
  try { const id = await cacheId(creds); return !!(await idbDo('readonly', (st) => st.get(id))) && !!(await cacheKey(false)); } catch (_) { return false; }
}
async function saveCache(creds, data) {
  try {
    const key = await cacheKey(true);
    const iv = crypto.getRandomValues(new Uint8Array(12));
    const ct = await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, key,
      new TextEncoder().encode(JSON.stringify({ ...data, v: CACHE_VERSION })));
    const id = await cacheId(creds);
    await idbDo('readwrite', (st) => st.put({ iv, ct, savedAt: Date.now() }, id));
  } catch (e) {
    console.warn('Could not save the data cache:', e);
  }
}
// Stock bars the shared market-data cache (data.js) keeps between visits: their own IndexedDB database (the live
// app's older code never opens it, so /dev/ can't disturb it), one record per symbol, timeframe, feed and
// adjustment, under a hashed id and encrypted with the data cache's key (which symbols you follow is account data).
// Lock and "Forget saved keys" delete it.
const BARS_DB = 'alpaca-analyzer-bars';
let barsDb = null;
function barsDbOpen() {
  barsDb ||= new Promise((resolve, reject) => {
    const r = indexedDB.open(BARS_DB, 1);
    r.onupgradeneeded = () => r.result.createObjectStore('bars');
    r.onsuccess = () => resolve(r.result);
    r.onerror = () => { barsDb = null; reject(r.error); };
  });
  return barsDb;
}
async function barsDo(mode, fn) {
  const db = await barsDbOpen();
  return new Promise((resolve, reject) => {
    const req = fn(db.transaction('bars', mode).objectStore('bars'));
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}
const barsId = async (k) => b64(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(k))).slice(0, 32);
data.useSaved({
  async get(k) {
    const id = await barsId(k);
    const rec = await barsDo('readonly', (st) => st.get(id)).catch(() => null);
    const key = rec && await cacheKey(false);
    if (!rec || !key) return null;
    return JSON.parse(new TextDecoder().decode(await crypto.subtle.decrypt({ name: 'AES-GCM', iv: rec.iv }, key, rec.ct)));
  },
  // (`drop`: when the record can be deleted; snapshots, chains and the clock have one, bars don't: their ids and drop
  // times are listed in localStorage, so the stale ones are deleted without reading the database through)
  async put(k, entry, drop) {
    const key = await cacheKey(true), iv = crypto.getRandomValues(new Uint8Array(12)), id = await barsId(k);
    const ct = await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, key, new TextEncoder().encode(JSON.stringify(entry)));
    await barsDo('readwrite', (st) => st.put({ iv, ct }, id));
    if (drop) { const m = droppable(); m[id] = drop; droppable(m); }
  },
});
const DROP_STORE = 'alpaca-analyzer.bars-drop.v1';
function droppable(m) {
  try {
    if (m) { localStorage.setItem(DROP_STORE, JSON.stringify(m)); return m; }
    return JSON.parse(localStorage.getItem(DROP_STORE) || '{}') || {};
  } catch (_) { return {}; }
}
// the saved quotes, chains and clocks past their drop time are deleted when the page loads
(async () => {
  const m = droppable(), now = Date.now(), old = Object.keys(m).filter((id) => !(m[id] >= now));
  if (!old.length) return;
  try { for (const id of old) await barsDo('readwrite', (st) => st.delete(id)); } catch (_) { return; }
  const left = droppable();
  for (const id of old) if (!(left[id] >= now)) delete left[id];
  droppable(left);
})();
async function clearSavedBars() {
  try { localStorage.removeItem(DROP_STORE); } catch (_) { /* storage unavailable */ }
  barsDb?.then((db) => db.close()).catch(() => {});
  barsDb = null;
  await new Promise((resolve) => { const r = indexedDB.deleteDatabase(BARS_DB); r.onsuccess = r.onerror = r.onblocked = () => resolve(); });
}

async function clearCache() {
  keyMaking = null;
  try {
    const keys = await idbDo('readonly', (st) => st.getAllKeys());
    for (const k of keys) if (String(k).startsWith('cache')) await idbDo('readwrite', (st) => st.delete(k));
  } catch (e) { /* IndexedDB unavailable */ }
}

// Is anything trading right now? Any stock session (hours.js): pre-market, regular, after hours and the 23/5
// overnight session can move stock prices while option quotes are frozen. Friday 20:00 -> Sunday 20:00 ET (and
// around holidays) nothing trades.
const stockSessionLive = (now = new Date()) => stockLive(+now);

// ------------------------------------------------------------------------ progress UI
let currentStep = null;
let stepSink = null;      // during a refresh, progress goes to the inline status instead of the step list
let sinkText = '';
function step(text) {
  if (stepSink) { sinkText = text; stepSink(text); return; }
  if (currentStep) { currentStep.classList.remove('active'); currentStep.classList.add('done'); }
  currentStep = document.createElement('li');
  currentStep.textContent = text;
  currentStep.className = 'active';
  $('steps').appendChild(currentStep);
}
function note(text) {
  if (stepSink) { stepSink(`${sinkText} ${text}`); return; }
  if (currentStep) currentStep.textContent += ' ' + text;
}

// ----------------------------------------------------------------------- Alpaca client
const closedSeen = new Map();   // dataKey -> the last closed-orders download {at, from, list}
const OPTION_ROOTS = new Map();     // underlying -> its contracts' roots, when the explorer has listed them (fetchChain)
// Option quotes are asked for from OPRA by name: with no feed named, Alpaca answers an account without OPRA from the
// indicative feed without saying so. false once OPRA refused (403), so the page asks the indicative feed directly after that.
let opraOk = null, opraSaved = null;
const optionFeeds = () => (opraOk === false ? ['indicative'] : ['opra', 'indicative']);
const opraRefused = (e) => { if (e?.status === 403) opraOk = false; };
const opraAnswered = (feed) => { if (feed === 'opra') opraOk = true; };

class Alpaca {
  constructor({ key, secret, env }) {
    this.base = TRADING[env] || TRADING.live;
    // With both fields left empty no key headers are sent: Claude's cloud sessions get them added by their network proxy.
    this.headers = key || secret ? { 'APCA-API-KEY-ID': key, 'APCA-API-SECRET-KEY': secret, Accept: 'application/json' }
      : { Accept: 'application/json' };
    this.calls = 0;         // requests made, shown in the refresh status
    this.dataKey = `${env}|${key || ''}`;   // whose market-data cache (data.js) this client reads
  }

  async get(url, params = {}) {
    const u = new URL(url);
    for (const [k, v] of Object.entries(params)) if (v !== undefined && v !== null && v !== '') u.searchParams.set(k, v);
    for (let attempt = 0; attempt < 5; attempt++) {
      let r;
      this.calls++;
      try {
        // the browser's default cache mode: 'no-store' (or 'no-cache') makes Chrome repeat the CORS preflight before every
        // request; Alpaca's answers carry no caching headers, so the browser never answers one from its cache
        r = await fetch(u, { headers: this.headers, referrerPolicy: 'no-referrer' });
      } catch (e) {
        throw new Error(`Network error calling ${u.host}${u.pathname}. Check your connection or ad-blocker.`);
      }
      if (r.status === 429 || r.status >= 500) { await new Promise((res) => setTimeout(res, 1000 * 2 ** attempt)); continue; }
      if (!r.ok) {
        const body = (await r.text()).slice(0, 300);
        const err = new Error(`${r.status} from ${u.host}${u.pathname}: ${body}`);
        err.status = r.status;
        throw err;
      }
      return r.json();
    }
    const err = new Error(`Gave up on ${u.pathname} after repeated rate limits / server errors.`);
    err.status = 429;
    throw err;
  }

  account() { return this.get(`${this.base}/v2/account`); }

  // Order changes. Never retried: a repeat could act twice. Errors carry Alpaca's message.
  async send(method, path, body) {
    this.calls++;
    closedSeen.clear();      // an order change: the closed orders are downloaded again
    let r;
    try {
      r = await fetch(`${this.base}${path}`, { method, referrerPolicy: 'no-referrer',
        headers: body ? { ...this.headers, 'Content-Type': 'application/json' } : this.headers, body: body ? JSON.stringify(body) : undefined });
    } catch (e) {
      const err = new Error('network error: the request may or may not have reached Alpaca');
      err.network = true;
      throw err;
    }
    const text = await r.text();
    if (!r.ok) {
      let msg = text;
      try { msg = JSON.parse(text).message || text; } catch (_) { /* not JSON */ }
      const err = new Error(`${r.status}: ${msg.slice(0, 300)}`);
      err.status = r.status;
      throw err;
    }
    return text ? JSON.parse(text) : null;
  }
  replaceOrder(id, body) { return this.send('PATCH', `/v2/orders/${encodeURIComponent(id)}`, body); }
  cancelOrder(id) { return this.send('DELETE', `/v2/orders/${encodeURIComponent(id)}`); }
  getOrder(id) { return this.send('GET', `/v2/orders/${encodeURIComponent(id)}?nested=true`); }
  placeOrder(body) { return this.send('POST', '/v2/orders', body); }
  orderByClientId(cid) { return this.send('GET', `/v2/orders:by_client_order_id?client_order_id=${encodeURIComponent(cid)}`); }
  // the latest closed orders, newest submitted first, or only those submitted after `after` (Alpaca's "after"
  // filters on when an order was submitted, not when it was cancelled)
  // (one download serves the calls of the next 30 seconds that ask for the same or a later `after`: a refresh asks
  // twice, for the multi-leg orders' leg ids and for recent cancels)
  async closedOrders(after) {
    const k = this.dataKey, c = closedSeen.get(k), now = Date.now(), from = after ? Date.parse(after) : -Infinity;
    if (c && now - c.at < 30e3 && from === c.from) return c.list;     // the same download
    if (c && now - c.at < 30e3 && from > c.from) {
      const last = c.list.length ? Date.parse(c.list[c.list.length - 1].submitted_at) : Infinity;
      // the kept list holds every order submitted after `after` unless it was cut at 500 before reaching it
      if (c.list.length < 500 || from >= last) return c.list.filter((o) => !after || Date.parse(o.submitted_at) > from);
    }
    const list = await this.get(`${this.base}/v2/orders`, { status: 'closed', nested: true, limit: 500, direction: 'desc', after });
    closedSeen.set(k, { at: now, from, list: Array.isArray(list) ? list : [] });
    return list;
  }
  positions() { return this.get(`${this.base}/v2/positions`); }
  clock() { return data.clock(this, () => this.get(`${this.base}/v2/clock`)); }
  openOrders() { return this.get(`${this.base}/v2/orders?status=open&nested=true&limit=500&direction=desc`); }

  async activities(after) {
    const out = [];
    const params = { direction: 'asc', page_size: 100, after };
    for (;;) {
      const page = await this.get(`${this.base}/v2/account/activities`, params);
      if (!page || !page.length) break;
      out.push(...page);
      note(`${out.length}…`);
      if (page.length < 100 || !page[page.length - 1].id) break;
      params.page_token = page[page.length - 1].id;
    }
    return out;
  }

  // Alpaca defaults to a 1-month period when `end` is omitted: always send it, in yearly windows.
  async portfolioHistory(startISO) {
    const merged = { timestamp: [], equity: [], cashflow: {}, timeframe: '1D' };
    const seen = new Set();
    let cur = new Date(startISO);
    const end = new Date(), windows = [];
    while (cur < end) {
      const nxt = new Date(Math.min(cur.getTime() + 365 * 864e5, end.getTime()));
      windows.push([cur, nxt]);
      cur = nxt;
    }
    // every window at the same time, merged in order
    const got = await Promise.all(windows.map(([a, b]) => this.get(`${this.base}/v2/account/portfolio/history`, {
      timeframe: '1D', start: iso(a), end: iso(b), cashflow_types: 'ALL', pnl_reset: 'no_reset' })));
    for (const r of got) {
      (r.timestamp || []).forEach((t, i) => {
        if (seen.has(t)) return;
        seen.add(t);
        const n = merged.timestamp.push(t);
        merged.equity.push((r.equity || [])[i] ?? null);
        for (const [k, arr] of Object.entries(r.cashflow || {})) {
          const col = (merged.cashflow[k] ||= []);
          while (col.length < n - 1) col.push(0);
          col.push(arr[i] ?? 0);
        }
      });
    }
    for (const col of Object.values(merged.cashflow)) while (col.length < merged.timestamp.length) col.push(0);
    return merged;
  }

  // Every stock bar the app downloads comes through here, from the feed the header's Feed picks (feed.mode):
  //  sip: the full market feed, up to 16 minutes ago (free plans can't query its last 15 minutes); IEX if it's refused
  //  iex: the IEX exchange's own bars, live to now (a small share of the market's volume)
  //  mix: the full feed up to 16 minutes ago, then IEX's bars from the full feed's last bar on, to now
  // `timeframe`: Alpaca's (1Min, 5Min, 1Day, ...); `start` ISO; `adjustment` 'raw': the prices that actually traded.
  // Returns {bars: {symbol: [raw bar]} in time order, end: the time (ms) the bars reach}. A chunk of 50 symbols that
  // fails is retried a symbol at a time, skipping the ones that fail (one bad symbol fails the whole request).
  // Every request goes through the shared market-data cache (data.js), which downloads with fetchBars.
  stockBars(symbols, timeframe, start, opts = {}) {
    return data.stockBars(this, (...a) => this.fetchBars(...a), FEED.mode, symbols, timeframe, start, opts);
  }
  // A browser repeats the CORS preflight for every new URL, so a download up to now keeps its URLs the same for a
  // while: the full feed's end is rounded down to 5 minutes (the minutes after it come from IEX in mix mode), IEX's
  // downloads leave the end out (now), and intraday starts are rounded down to 15 minutes (the bars before `start`
  // are dropped again).
  async fetchBars(symbols, timeframe, start0, { adjustment, end: until } = {}) {
    const now = Date.now(), mode = FEED.mode, live = until == null, Q = 15 * 6e4;
    const sipEnd = live ? Math.floor((now - SIP_DELAY_MS) / 3e5) * 3e5 : Math.min(until, now - SIP_DELAY_MS);
    const from = Date.parse(start0);
    const start = live && timeframe !== '1Day' && Number.isFinite(from) ? iso(new Date(Math.floor(from / Q) * Q)) : start0;
    const res = await this.fetchBarsAt(symbols, timeframe, start, adjustment, until, now, mode, sipEnd, live);
    if (start !== start0) for (const [sym, list] of Object.entries(res.bars)) res.bars[sym] = list.filter((b) => Date.parse(b.t) >= from);
    return res;
  }
  async fetchBarsAt(symbols, timeframe, start, adjustment, until, now, mode, sipEnd, live) {
    const pull = async (feedName, endMs, startOf = () => start, syms = symbols) => {
      const out = {};
      const chunk = async (list, st0) => {
        const params = { symbols: list.join(','), timeframe, start: st0, end: endMs == null ? undefined : iso(new Date(endMs)), adjustment, limit: 10000, feed: feedName };
        for (;;) {
          const r = await this.get(`${DATA}/v2/stocks/bars`, params);
          for (const [sym, bars] of Object.entries(r?.bars || {})) (out[sym] ||= []).push(...bars);
          if (!r?.next_page_token) break;
          params.page_token = r.next_page_token;
        }
      };
      for (let i = 0; i < syms.length; i += 100) {
        const list = syms.slice(i, i + 100);
        const st0 = list.map(startOf).sort()[0];
        try { await chunk(list, st0); }
        catch (e) {
          if (e.status === 403 && !feedName) throw e;
          // a symbol Alpaca doesn't know fails the whole request (400 / 404 / 422): the others one at a time. Rate
          // limits and server errors aren't retried that way (it would multiply the requests): the download fails
          if (![400, 404, 422].includes(e.status) || list.length === 1) throw e;
          for (const s of list) { try { await chunk([s], startOf(s)); } catch (_) { /* unknown or delisted */ } }
        }
      }
      return out;
    };
    const iexEnd = live ? null : until;
    if (mode === 'iex') return { bars: await pull('iex', iexEnd), end: until ?? now };
    // mix: IEX from the bar the full feed's end falls in, downloaded at the same time as the full feed (the full feed
    // has every print before it, so the merge below is the same as starting IEX at each symbol's last full-feed bar)
    const mixed = mode === 'mix' && (until ?? now) > sipEnd;
    const len = { '1Min': 6e4, '5Min': 3e5, '15Min': 9e5, '30Min': 18e5, '1Hour': 36e5 }[timeframe];
    const edge = timeframe === '1Day' ? nyAt(nyDayOf(sipEnd), 0) : len ? Math.floor(sipEnd / Math.max(len, live ? 15 * 6e4 : len)) * Math.max(len, live ? 15 * 6e4 : len) : null;
    const early = mixed && edge != null ? pull('iex', iexEnd, () => iso(new Date(Math.max(Date.parse(start), edge)))).catch(() => ({})) : null;
    let bars, end = sipEnd;
    try { bars = await pull(undefined, sipEnd); }
    catch (e) {
      if (e.status !== 403) throw e;
      note('(using IEX feed)');
      return { bars: await pull('iex', iexEnd), end: until ?? now };
    }
    if (mixed) {
      // IEX from each symbol's last full-feed bar (its close is newer there), or from the start
      const lastT = (s) => bars[s]?.length ? bars[s][bars[s].length - 1].t : start;
      const tail = early ? await early : await pull('iex', iexEnd, lastT).catch(() => ({}));
      for (const [s, list] of Object.entries(tail)) {
        const from = bars[s]?.length ? Date.parse(bars[s][bars[s].length - 1].t) : -Infinity;
        const more = list.filter((b) => Date.parse(b.t) >= from);
        if (!more.length) continue;
        bars[s] = [...(bars[s] || []).filter((b) => Date.parse(b.t) < Date.parse(more[0].t)), ...more];
      }
      end = until ?? now;
    }
    return { bars, end };
  }

  // Daily bars, split/dividend adjusted, as {t, c}. `adjustment` 'raw': the prices that actually traded (for valuing
  // what was held on each day).
  async dailyBars(symbols, startISO, adjustment = 'all') {
    const { bars } = await this.stockBars(symbols, '1Day', startISO, { adjustment });
    return Object.fromEntries(Object.entries(bars).map(([s, list]) => [s, list.map((b) => ({ t: b.t, c: b.c }))]));
  }

  // 5-minute closes over the last two weeks (regular and extended hours; the engine keeps the regular session)
  async intradayBars(symbols) {
    try {
      const { bars } = await this.stockBars(symbols, '5Min', iso(new Date(Date.now() - data.INTRADAY_DAYS * 864e5)));
      return Object.fromEntries(Object.entries(bars).map(([s, list]) => [s, list.map((b) => ({ t: b.t, c: b.c }))]));
    } catch (_) { return {}; }
  }

  // Daily bars of option contracts (each day's closing trade; days without trades have no bar). Alpaca has
  // them since February 2024. `starts`: symbol -> ISO start.
  async optionBars(starts) {
    const out = {};
    const end = iso(new Date(Date.now() - SIP_DELAY_MS));
    const syms = Object.keys(starts).sort((a, b) => starts[a].localeCompare(starts[b]));
    const fetchChunk = async (chunk) => {
      const params = { symbols: chunk.join(','), timeframe: '1Day', start: starts[chunk[0]], end, limit: 10000 };
      for (;;) {
        const r = await this.get(`${DATA}/v1beta1/options/bars`, params);
        for (const [sym, bars] of Object.entries(r.bars || {})) (out[sym] ||= []).push(...bars.map((b) => ({ t: b.t, c: b.c })));
        if (!r.next_page_token) break;
        params.page_token = r.next_page_token;
      }
    };
    for (let i = 0; i < syms.length; i += 100) {
      const chunk = syms.slice(i, i + 100);
      try { await fetchChunk(chunk); }
      catch (_) { for (const s of chunk) { try { await fetchChunk([s]); } catch (_) { /* no data for it */ } } }
    }
    return out;
  }

  // option snapshots by contract, through the shared cache (data.js): unchanged while the options market is closed
  optionSnapshots(symbols) {
    return data.snapshots(this, 'option', symbols, (list) => this.fetchOptionSnapshots(list), data.optionsSettled);
  }
  async fetchOptionSnapshots(symbols) {
    const out = {};
    for (let i = 0; i < symbols.length; i += 100) {
      const syms = symbols.slice(i, i + 100).join(',');
      let r;
      for (const feed of optionFeeds()) {
        try { r = await this.get(`${DATA}/v1beta1/options/snapshots`, { symbols: syms, feed }); opraAnswered(feed); break; }
        catch (e) { if (feed === 'opra') opraRefused(e); }
      }
      if (!r) continue;
      Object.assign(out, r.snapshots || {});
    }
    return out;
  }

  // The option quotes' feed ('opra' or 'indicative'): known once any option quote was downloaded this page load,
  // else asked once with `sample` (an option contract); null when it can't be told.
  // The answer is saved on the device while the options market stays closed, so a reload then doesn't ask again.
  async optionFeed(sample) {
    if (opraOk === null && sample) {
      const kept = await data.savedGet(this, 'opra');
      if (kept && typeof kept.ok === 'boolean' && data.optionsSettled(kept.at)) opraOk = opraSaved = kept.ok;
    }
    if (opraOk === null && sample) {
      try { await this.get(`${DATA}/v1beta1/options/snapshots`, { symbols: sample, feed: 'opra' }); opraOk = true; }
      catch (e) { opraRefused(e); }
    }
    const now = Date.now();
    if (opraOk !== null && opraSaved !== opraOk && data.optionsSettled(now, now)) { data.savedPut(this, 'opra', { at: now, ok: opraOk }, now); opraSaved = opraOk; }
    return opraOk === null ? null : opraOk ? 'opra' : 'indicative';
  }

  // Raw stock snapshots (latest trade with time/size/conditions + daily bar). `feed` 'overnight' needs a
  // market-data subscription; without one it just comes back empty.
  // (through the shared cache, data.js: unchanged while no stock session trades)
  stockSnapshots(symbols, feed) {
    const book = feed || (FEED.mode === 'iex' ? 'iex' : 'default');
    return data.snapshots(this, `stock ${book}`, symbols, (list) => this.fetchStockSnapshots(list, feed), feed === 'overnight' ? data.overnightSettled : data.stocksSettled);
  }
  async fetchStockSnapshots(symbols, feed) {
    const out = {};
    for (let i = 0; i < symbols.length; i += 100) {
      const syms = symbols.slice(i, i + 100).join(',');
      let r;
      // the header's Feed at IEX: IEX's snapshots; otherwise the full feed's, IEX's when it's refused
      try { r = await this.get(`${DATA}/v2/stocks/snapshots`, { symbols: syms, feed: feed || (FEED.mode === 'iex' ? 'iex' : undefined) }); }
      catch (e) {
        if (feed) continue;
        try { r = await this.get(`${DATA}/v2/stocks/snapshots`, { symbols: syms, feed: 'iex' }); }
        catch (_) { continue; }
      }
      for (const [k, v] of Object.entries(r || {})) if (v) out[k] = v;
    }
    return out;
  }

  // the latest price of each symbol, from its stock snapshot (the same one stockSnapshots gets)
  async latestPrices(symbols) {
    const out = {};
    for (const [s, snap] of Object.entries(await this.stockSnapshots(symbols))) {
      // extended-hours prints (condition T/U) can sit far from the session close on thin books
      const ext = (snap?.latestTrade?.c || []).some((c) => c === 'T' || c === 'U');
      const px = (ext ? snap?.dailyBar?.c : null) ?? snap?.latestTrade?.p ?? snap?.dailyBar?.c;
      if (px) out[s] = px;
    }
    return out;
  }

  // One expiration's option chain snapshots (`range`: {gte, lte} strikes, optional), through the shared cache
  // (data.js): {rows: {contract: snapshot}, feed: 'opra' or 'indicative'}. The account's own feed when it
  // has one, else the indicative feed; throws when neither answers.
  optionChain(und, exp, range = null) {
    return data.optionChain(this, und, exp, range, () => this.fetchChain(und, { expiration_date: exp, strike_price_gte: range?.gte, strike_price_lte: range?.lte }));
  }
  // Several expirations' chains in one download (data.js keeps each like optionChain): {exp: {rows, feed}}
  optionChains(und, exps) {
    return data.optionChains(this, und, exps, (from, to) => this.fetchChain(und, from === to ? { expiration_date: from } : { expiration_date_gte: from, expiration_date_lte: to }));
  }
  // The chain download is by contract root, which for index options isn't always the underlying's symbol (VIX's
  // weeklies are listed as VIXW, SPX's as SPXW): the explorer records each underlying's roots from its contract list
  setOptionRoots(und, roots) { const r = [...roots].sort(); if (r.length) OPTION_ROOTS.set(und, r); }
  async fetchChain(und, query) {
    let err;
    for (const feed of optionFeeds()) {
      try {
        const rows = {};
        for (const root of OPTION_ROOTS.get(und) || [und]) {
          const url = `${DATA}/v1beta1/options/snapshots/${encodeURIComponent(root)}`, params = { ...query, limit: 1000, feed };
          for (let i = 0; i < 100; i++) {
            const r = await this.get(url, params);
            Object.assign(rows, r?.snapshots || {});
            if (!r?.next_page_token) break;
            params.page_token = r.next_page_token;
          }
        }
        opraAnswered(feed);
        return { rows, feed };
      } catch (e) { err = e; if (feed === 'opra') opraRefused(e); }
    }
    throw err;
  }
}

const iso = (d) => d.toISOString().replace(/\.\d{3}Z$/, 'Z');

function tradedUnderlyings(acts) {
  const s = new Set();
  for (const a of acts) {
    if (!a.symbol || !['FILL', 'OPTRD', 'OPEXP', 'OPASN', 'OPEXC'].includes(a.activity_type)) continue;
    const m = OCC.exec(a.symbol);
    s.add(m ? m[1] : a.symbol);
  }
  return [...s].filter((x) => /^[A-Z][A-Z.]{0,6}$/.test(x));
}

// Underlyings of open option orders where no contract has a quote, a trade or an implied volatility yet
// (a newly listed chain): the engine prices those legs from the stock's own recent volatility instead.
function unquotedUnderlyings(orders, snaps) {
  const quoted = new Set(), all = new Set();
  const has = (s) => s && ((s.latestQuote && (s.latestQuote.bp > 0 || s.latestQuote.ap > 0)) || s.latestTrade?.p > 0 || s.impliedVolatility > 0);
  for (const [sym, s] of Object.entries(snaps || {})) if (has(s)) quoted.add(OCC.exec(sym)?.[1]);
  for (const sym of orderOptionSymbols(orders)) all.add(OCC.exec(sym)[1]);
  return [...all].filter((u) => !quoted.has(u)).sort();
}
// Recent 5-minute prices of every underlying with an open option order: the stock's own volatility for contracts
// with no quotes yet, and at Model: Kalman filter the pace behind the chance of filling and of profit (they're loaded
// whichever Model is chosen, so switching to it finds them)
async function addIntraday(api, b) {
  const want = [...new Set([...orderOptionSymbols(b.orders)].map((s) => OCC.exec(s)[1]))].sort();
  if (!want.length) { b.intraday = {}; return; }
  const unquoted = unquotedUnderlyings(b.orders, b.option_snapshots);
  step(unquoted.length ? `No option quotes yet for ${unquoted.join(', ')}: loading recent 5-minute prices to estimate volatility…` : 'Loading recent 5-minute prices…');
  try { b.intraday = await api.intradayBars(want); } catch (_) { b.intraday = {}; }
  // the daily closes behind each one's pull toward its fair value (at Model: Kalman filter)
  // where the account's own daily prices don't cover it: the last 150 days
  const short = want.filter((u) => !((b.bars?.[u]?.length || 0) > 72));
  b.trend_bars = {};
  if (short.length) try { b.trend_bars = await api.dailyBars(short, new Date(Date.now() - 150 * 864e5).toISOString()); } catch (_) { /* no pull */ }
}

function orderOptionSymbols(orders) {
  const out = new Set();
  for (const o of orders) {
    for (const sym of [o.symbol, ...(o.legs || []).map((l) => l.symbol)]) if (sym && OCC.test(sym)) out.add(sym);
  }
  return out;
}
// The underlyings of the option positions and open orders' option legs.
function optionUnds(positions, orders) {
  const syms = [...(positions || []).filter((p) => p.asset_class === 'us_option').map((p) => p.symbol), ...orderOptionSymbols(orders || [])];
  return [...new Set(syms.map((s) => OCC.exec(s)?.[1]).filter(Boolean))];
}
// Whether any of `unds`' options trade at `now` (some trade outside the regular session: hours.js).
const undsTrading = (unds, now = Date.now()) => unds.some((u) => optionsOpen(now, u));
// The first instant after `now` at which any of `unds`' options trade, when that's before the market's next open
// (`next`, an ISO time); else `next`.
function firstOptionsOpen(next, unds, now = Date.now()) {
  const t = Math.min(Date.parse(next), ...unds.map((u) => nextOptionsOpen(now, u)));
  return t < Date.parse(next) ? new Date(t).toISOString() : next;
}
// What the report wants streamed (stream.js), most important first: the open option legs (positions, then open
// orders) and their underlyings, then stocks held and in open orders.
function streamWants(positions, orders) {
  const legs = [...new Set([...positions.filter((p) => p.asset_class === 'us_option').map((p) => p.symbol), ...orderOptionSymbols(orders)])];
  const stocks = [...legs.map((s) => OCC.exec(s)[1]), ...positions.filter((p) => !OCC.test(p.symbol)).map((p) => p.symbol),
    ...orders.flatMap((o) => [o.symbol, ...(o.legs || []).map((l) => l.symbol)]).filter((x) => x && !OCC.test(x))];
  return { stocks, options: legs };
}
const actDate = (a) => (a.transaction_time || a.date || '').slice(0, 10);
const posKey = (ps) => ps.map((p) => `${p.symbol}:${p.qty}`).sort().join(',');

function mergeActivities(old, fresh) {
  const seen = new Set(old.map((a) => a.id));
  return [...old, ...fresh.filter((a) => !a.id || !seen.has(a.id))];
}
function mergeHistory(old, fresh) {
  if (!fresh.timestamp.length) return old;
  const cut = fresh.timestamp[0];
  const keep = old.timestamp.findIndex((t) => t >= cut);
  const n = keep < 0 ? old.timestamp.length : keep;
  const out = { timestamp: [...old.timestamp.slice(0, n), ...fresh.timestamp],
                equity: [...old.equity.slice(0, n), ...fresh.equity], cashflow: {}, timeframe: '1D' };
  for (const k of new Set([...Object.keys(old.cashflow || {}), ...Object.keys(fresh.cashflow || {})])) {
    const a = (old.cashflow[k] || []).slice(0, n);
    while (a.length < n) a.push(0);
    const b = fresh.cashflow[k] || fresh.timestamp.map(() => 0);
    out.cashflow[k] = [...a, ...b];
  }
  return out;
}
// Merge freshly downloaded bars (which overlap the cached ones by a few days). Returns the symbols whose
// overlapping closes disagree with the cached copy: their adjusted history was rewritten (a split or a
// dividend), so the cached older bars are on the wrong scale and the full history must be re-downloaded.
function mergeBars(old, fresh) {
  const out = { ...old };
  const rescaled = [];
  for (const [sym, bars] of Object.entries(fresh)) {
    if (!bars.length) continue;
    const prev = new Map((old[sym] || []).map((b) => [b.t, b.c]));
    if (bars.some((b) => prev.has(b.t) && Math.abs(b.c / prev.get(b.t) - 1) > 0.005)) rescaled.push(sym);
    const cut = bars[0].t;
    out[sym] = [...(old[sym] || []).filter((b) => b.t < cut), ...bars];
  }
  return { bars: out, rescaled };
}

// Daily bars from a few days before each symbol's own last saved bar, one download per start date, so a symbol
// whose bars stopped long ago (delisted or renamed) doesn't pull every other symbol's whole history again.
async function dailyBarsSince(api, syms, lastOf, from, adjustment) {
  const groups = {};
  for (const s of syms) {
    const last = lastOf(s);
    const start = last ? new Date(Date.parse(last) - 5 * 864e5).toISOString().slice(0, 10) + 'T00:00:00Z' : from;
    (groups[start] ||= []).push(s);
  }
  const out = {};
  for (const [start, list] of Object.entries(groups)) Object.assign(out, await api.dailyBars(list, start, adjustment));
  return out;
}
// Unadjusted daily closes of every stock traded and daily bars of every option contract held, from which the
// engine rebuilds each day's equity at fair value. Only what is new since `prev` is downloaded: option
// contracts that had expired or were no longer held when their bars were last downloaded are complete.
async function addFairValueData(api, b, prev, barStart) {
  const today = new Date().toISOString().slice(0, 10);
  const back5 = (t) => new Date(Date.parse(t) - 5 * 864e5).toISOString().slice(0, 10) + 'T00:00:00Z';
  const stocks = tradedUnderlyings(b.activities);
  const raw = { ...(prev?.raw_bars || {}) };
  const rawTried = new Set(prev?.raw_bars ? prev.rawTried || [] : []);
  // daily bars downloaded 30 minutes or more after the close don't change until the next session: only new
  // symbols and contracts are downloaded until the market opens again
  const settled = prev?.fv_until && b.clock && !b.clock.is_open && b.clock.next_open === prev.fv_until && Date.now() < Date.parse(prev.fv_until);
  const fresh = stocks.filter((s) => !rawTried.has(s));
  const inc = settled ? [] : stocks.filter((s) => rawTried.has(s) && raw[s]?.length);
  if (fresh.length || inc.length) step(`Downloading unadjusted daily prices (${stocks.length} symbols)…`);
  if (fresh.length) Object.assign(raw, await api.dailyBars(fresh, barStart, 'raw'));
  if (inc.length) Object.assign(raw, mergeBars(raw, await dailyBarsSince(api, inc, (s) => raw[s].at(-1)?.t, barStart, 'raw')).bars);
  const first = {};
  for (const a of b.activities) {
    const d = actDate(a);
    if (a.symbol && OCC.test(a.symbol) && d && !(first[a.symbol] <= d)) first[a.symbol] = d;
  }
  const opt = { ...(prev?.raw_bars ? prev.option_bars || {} : {}) };
  const done = new Set(prev?.raw_bars ? prev.optDone || [] : []);
  const held = new Set((b.positions || []).map((p) => p.symbol));
  // while the market is open, a download since this session opened already holds every final bar of the contracts
  // held (today's isn't: the last day is valued at the live quote mids), so only new contracts are downloaded
  const sessionHas = !!(b.clock?.is_open && prev?.raw_bars && prev?.opt_at >= regularOpen(nyDayOf(Date.now())));
  const starts = {};
  for (const [sym, d] of Object.entries(first)) {
    if (done.has(sym) && !held.has(sym)) continue;
    const last = opt[sym]?.at(-1)?.t;
    if ((settled || sessionHas) && opt[sym]) continue;
    starts[sym] = last ? back5(last) : `${d}T00:00:00Z`;
  }
  const n = Object.keys(starts).length;
  if (n) {
    step(`Downloading daily option prices (${n} contracts)…`);
    const got = await api.optionBars(starts);
    Object.assign(opt, mergeBars(opt, got).bars);
    for (const sym of Object.keys(starts)) {
      const [, , ymd] = OCC.exec(sym);
      // complete once expired or no longer held (a contract held again is downloaded again from its last bar)
      if (`20${ymd.slice(0, 2)}-${ymd.slice(2, 4)}-${ymd.slice(4, 6)}` < today || !held.has(sym)) done.add(sym);
      else done.delete(sym);
    }
  }
  b.raw_bars = raw;
  b.option_bars = opt;
  return { rawTried: [...new Set([...rawTried, ...stocks])], optDone: [...done], opt_at: n ? Date.now() : prev?.opt_at,
    fv_until: settled ? prev.fv_until : closingQuotesFrom(b.clock, Date.now(), 30) };
}

// The data for each option leg's model price (Black-Scholes at the stock's latest price with the IV of the
// leg's last trade in the latest session, at the stock's price in that minute): the option underlyings'
// regular-hours 1-minute closes in their latest session, and last trades of other strikes for legs that
// didn't trade then (their IV comes from the strikes around them). The open legs' own last trades come with
// their quotes. While the market is closed: every strike of the held and ordered expirations, kept until the
// next open (the bars again at most once a minute while the session's last ones may still be missing: free
// plans can't query the latest 15 minutes). While it's open: the bars once a minute, and for a leg with no
// trade yet today only the strikes within 5% of its own, every 5 minutes.
// nyDayOf, nyMinOf: New York day and minute of an instant (hours.js)
async function lastTradeData(api, clock, optSyms, prev, snaps) {
  const p = prev?.last_trades;
  if (!clock) return p || null;
  const open = !!clock.is_open;
  if (!open && !clock.next_open) return null;
  const now = Date.now(), today = nyDayOf(now);
  const exps = {};
  for (const sym of optSyms) {
    const m = OCC.exec(sym);
    const exp = m && `20${m[2].slice(0, 2)}-${m[2].slice(2, 4)}-${m[2].slice(4, 6)}`;
    if (exp && exp >= today) (exps[m[1]] ||= new Set()).add(exp);
  }
  const unds = Object.keys(exps).sort();
  if (!unds.length) return null;
  const key = (open ? `open ${today} ` : `closed ${clock.next_open} `) + JSON.stringify(unds.map((u) => [u, [...exps[u]].sort()]));
  const same = p && p.key === key;
  // while open: the legs with no trade today (by their quotes' last trade), and whether that set changed
  const untraded = open ? optSyms.filter((x) => { const t = Date.parse(snaps?.[x]?.latestTrade?.t || ''); return !(Number.isFinite(t) && nyDayOf(t) === today); }).sort() : [];
  const needTrades = !same || (open && (untraded.join() !== (p.untraded || []).join() || (untraded.length && now - p.tradesAt >= 300e3)));
  const closedStep = () => step('Market closed: loading the options\' last trades and the stock prices at those times…');
  if (!open && needTrades) closedStep();
  let trades = same ? p.trades : {}, tradesAt = same ? p.tradesAt : 0;
  if (needTrades) {
    trades = {};
    // closed: every strike of each expiration; open: the strikes within 5% of each untraded leg's
    const jobs = [];
    // (one download per expiration: the untraded legs of one expiration share one strike range, from the lowest to
    // the highest; all of them at the same time)
    if (open) {
      const by = new Map();
      for (const x of untraded) {
        const m = OCC.exec(x), k = +m[4] / 1000, exp = `20${m[2].slice(0, 2)}-${m[2].slice(2, 4)}-${m[2].slice(4, 6)}`;
        const j = by.get(`${m[1]} ${exp}`);
        if (j) { j[2] = Math.min(j[2], k * 0.95); j[3] = Math.max(j[3], k * 1.05); j[4].push([k * 0.95, k * 1.05]); }
        else by.set(`${m[1]} ${exp}`, [m[1], exp, k * 0.95, k * 1.05, [[k * 0.95, k * 1.05]]]);
      }
      jobs.push(...by.values());
    } else for (const und of unds) for (const exp of exps[und]) jobs.push([und, exp]);
    const got = await Promise.all(jobs.map(([und, exp, lo, hi]) => api.optionChain(und, exp, lo == null ? null : { gte: lo.toFixed(2), lte: hi.toFixed(2) })
      .then((c) => c.rows, () => ({}))));      // neither feed answered: leave these strikes out
    for (const [i, rows] of got.entries()) {
      const near = jobs[i][4];      // only the strikes within 5% of one of the legs, as each leg's own range would have it
      for (const [sym, sn] of Object.entries(rows)) {
        if (near) { const k = +sym.slice(-8) / 1000; if (!near.some(([a, b]) => k >= +a.toFixed(2) && k <= +b.toFixed(2))) continue; }
        if (sn?.latestTrade?.p > 0 && sn.latestTrade.t) trades[sym] = { p: +sn.latestTrade.p, t: sn.latestTrade.t };
      }
    }
    tradesAt = now;
  }
  const needBars = !same || (!p.complete && now - p.barsAt >= 60e3);
  if (!needBars && !needTrades) return p;
  if (!open && needBars && !needTrades) closedStep();
  let bars = same ? p.bars : {}, complete = same ? p.complete : false, barsAt = same ? p.barsAt : 0;
  if (needBars) {
    // after the first download, only the minutes since the last one (less the 16 minutes free plans can't see yet)
    // (the first time, from the latest session's open: only that session is used; a symbol with no regular-hours bar
    // in it (a halt) is looked for over the last 6 days)
    const start = iso(new Date(same && barsAt ? barsAt - 20 * 6e4 : latestSessionOpen(now)));
    let raw = {}, end = new Date(now - SIP_DELAY_MS);
    try { const r = await api.stockBars(unds, '1Min', start); raw = r.bars; end = new Date(r.end); } catch (_) { raw = {}; }
    const none = same && barsAt ? [] : unds.filter((u) => !(raw[u] || []).some((b) => inRegularHours(Date.parse(b.t))));
    if (none.length) try { Object.assign(raw, (await api.stockBars(none, '1Min', iso(new Date(now - 6 * 864e5)))).bars); } catch (_) { /* as before */ }
    const had = bars;
    bars = {};
    complete = !open;
    for (const sym of new Set([...Object.keys(had), ...Object.keys(raw)])) {
      const byT = new Map([...(had[sym] || []), ...(raw[sym] || [])].map((b) => [Date.parse(b.t), b]));
      const rows = [...byT.values()];
      const reg = rows.map((b) => [Date.parse(b.t), +b.c]).filter(([t, c]) => Number.isFinite(t) && c > 0 && inRegularHours(t)).sort((a, b) => a[0] - b[0]);
      if (!reg.length) continue;
      const session = nyDayOf(reg[reg.length - 1][0]);
      bars[sym] = reg.filter(([t]) => nyDayOf(t) === session).map(([t, c]) => ({ t: new Date(t).toISOString(), c }));
      if (nyDayOf(end.getTime()) === session && nyMinOf(end.getTime()) < REGULAR_CLOSE) complete = false;
    }
    barsAt = now;
  }
  return { key, until: open ? null : clock.next_open, at: now, barsAt, complete, bars, tradesAt, untraded, trades };
}

// The next open that option quotes downloaded now stay unchanged until: set while the market is closed, except
// in the 15 minutes after a close (the indicative feed runs 15 minutes late, and some index ETFs' options trade
// to 16:15). null while the market is open or the clock is unknown. With `unds` (the quotes' underlyings), by
// their own options sessions too: null while any of them trades or has just closed, and the earliest of their next
// opens when that's before the market's (the Early Morning session's 7:30).
function closingQuotesFrom(clock, now = Date.now(), settle = 15, unds = []) {
  if (!clock || clock.is_open || !clock.next_open) return null;
  if (justClosed(now, settle)) return null;   // regular and early closes
  if (unds.some((u) => optionsOpen(now, u) || justClosed(now, settle, u))) return null;
  return firstOptionsOpen(clock.next_open, unds, now);
}
// The saved option quotes are the closing quotes of the session the market is still closed after (and none of
// `unds`' options has traded since).
function optionQuotesFinal(clock, prev, unds = []) {
  const f = prev?.option_quotes_final, now = Date.now();
  return f && clock && !clock.is_open && clock.next_open && now < Date.parse(f) && Date.parse(f) <= Date.parse(clock.next_open)
    && !undsTrading(unds, now) && unds.every((u) => nextOptionsOpen(now, u) >= Date.parse(f)) ? f : null;
}

async function fetchSnapshots(api, positions, orders, unds, bars, prev) {
  const orderOpts = orderOptionSymbols(orders);
  const orderUnds = [...orderOpts].map((s) => OCC.exec(s)[1]);
  const openOpts = [...new Set([...positions.filter((p) => p.asset_class === 'us_option').map((p) => p.symbol), ...orderOpts])];
  const rpUnds = [...new Set([...orderUnds, ...openOpts.map((s) => OCC.exec(s)[1])])].sort();
  const optUnds = optionUnds(positions, orders);
  // The clock and option quotes, and the stock prices and snapshots, don't depend on each other: both are downloaded
  // at the same time, and so are the model prices' data and the day ranges after them.
  const options = async () => {
    let clock = null;
    try { clock = await api.clock(); } catch (_) { clock = rpUnds.length ? prev?.clock || null : null; }
    // Option quotes don't change while the options market is closed: once the session's closing quotes are in
    // (option_quotes_final names the next open they hold until), only contracts not seen before are downloaded.
    const final = optionQuotesFinal(clock, prev, optUnds);
    const option_snapshots = {};
    if (openOpts.length) {
      const have = final ? prev.option_snapshots || {} : {};
      const need = openOpts.filter((s) => !have[s]);
      for (const s of openOpts) if (have[s]) option_snapshots[s] = have[s];
      if (need.length) {
        step(final ? `Market closed: loading quotes and Greeks for ${need.length} new option contracts…`
          : `Loading quotes and Greeks for ${need.length} option contracts (positions + open orders)…`);
        Object.assign(option_snapshots, await api.optionSnapshots(need));
      }
    }
    // the Orders tab marks mid and natural prices from Alpaca's indicative feed "(ind)"
    const option_feed = openOpts.length ? await api.optionFeed(openOpts[0]) ?? prev?.option_feed ?? null : null;
    return { clock, final, option_snapshots, option_feed };
  };
  // stock order symbols with no price history (never traded), for the Orders tab's Price now
  const orderStocks = orders.filter((o) => o.symbol && !OCC.test(o.symbol) && !(o.legs || []).some((l) => OCC.test(l.symbol || '')) && !bars[o.symbol]).map((o) => o.symbol);
  const missing = [...new Set([...unds.filter((s) => !bars[s]), ...orderUnds, ...orderStocks])];
  // From Friday 20:00 to Sunday 20:00 New York time no stock trades: prices downloaded once that quiet spell has
  // begun (5 minutes in) are kept until it ends, and only symbols not seen yet are downloaded
  const now = Date.now();
  const quiet = !stockSessionLive(new Date(now)) && prev?.stocks_quiet_at && now - prev.stocks_quiet_at < 2 * 864e5 ? prev : null;
  const stocks = async () => {
    const havePx = quiet?.prices || {};
    const needPx = missing.filter((s) => !(s in havePx));
    const haveSnap = quiet?.stock_snapshots || {};
    const needSnap = rpUnds.filter((u) => !haveSnap.default?.[u]);
    // the prices and the underlyings' snapshots are the same kind of download: one request for both, and the
    // overnight feed's beside it
    const night = needSnap.length ? api.stockSnapshots(needSnap, 'overnight') : null;
    if (needPx.length && needSnap.length) await api.stockSnapshots([...new Set([...needSnap, ...needPx])]);
    const prices = { ...Object.fromEntries(missing.filter((s) => s in havePx).map((s) => [s, havePx[s]])),
      ...(needPx.length ? await api.latestPrices(needPx) : {}) };
    let stock_snapshots = {};
    if (rpUnds.length) {
      const pick = (book) => Object.fromEntries(rpUnds.filter((u) => book?.[u]).map((u) => [u, book[u]]));
      stock_snapshots = { default: pick(haveSnap.default) };
      if (haveSnap.overnight) stock_snapshots.overnight = pick(haveSnap.overnight);
    }
    if (needSnap.length) {
      step('Checking after-hours and overnight prices for option underlyings…');
      const [dflt, nightSnaps] = await Promise.all([api.stockSnapshots(needSnap), night]);
      Object.assign(stock_snapshots.default, dflt);
      if (Object.keys(nightSnaps).length) stock_snapshots.overnight = { ...(stock_snapshots.overnight || {}), ...nightSnaps };
    }
    return { prices, stock_snapshots };
  };
  const [{ clock, final, option_snapshots, option_feed }, { prices, stock_snapshots }] = await Promise.all([options(), stocks()]);
  const out = { option_snapshots, option_feed, prices, clock, stock_snapshots, last_trades: null, option_quotes_final: final || closingQuotesFrom(clock, Date.now(), 15, optUnds),
    stocks_quiet_at: quiet ? quiet.stocks_quiet_at : !stockSessionLive(new Date(now - 5 * 6e4)) && !stockSessionLive(new Date(now)) ? now : null };
  [out.last_trades] = await Promise.all([lastTradeData(api, clock, openOpts, prev, option_snapshots), addDayRanges(api, out, prev, rpUnds)]);
  return out;
}

// The option underlyings' range over the last day (the latest trading day's sessions, overnight from 20:00 the
// evening before included, plus the current one while it trades), shaded on the P&L charts: b.day_range = {underlying: [low, high]}. The sessions' 5-minute
// bars (b.session_days) are downloaded again at most once a minute, and only while they can still change.
async function addDayRanges(api, b, prev, unds) {
  const key = JSON.stringify(unds);
  // (session_days: trading days with the overnight session; the older session_hilo, 4:00 to 20:00 days, is left to
  // the live app's copy of this code, which reads the same saved history)
  const p = prev?.session_days, now = Date.now();
  // bars fetched once no stock session trades (Friday 20:00 to Sunday 20:00, holidays) are complete until one does
  const settled = p && data.stocksSettled(p.at, now);
  let hl = p;
    if (unds.length && !(p && p.key === key && (settled || now - p.at < 60e3))) {
    try {
      // after the first download, only the bars since the last one (less the 16 minutes free plans can't see yet),
      // widening each day's saved range
      const more = p?.key === key && p.data;
      const got = await sessionHiLo(api, DATA, unds, more ? p.at - 20 * 6e4 : null);
      const data = more ? structuredClone(p.data) : got;
      if (more) {
        for (const [sym, days] of Object.entries(got)) {
          const d = (data[sym] ||= {});
          for (const [day, [lo, hi]] of Object.entries(days)) d[day] = d[day] ? [Math.min(d[day][0], lo), Math.max(d[day][1], hi)] : [lo, hi];
        }
        const cut = nyDayOf(now - 8 * 864e5);
        for (const d of Object.values(data)) for (const day of Object.keys(d)) if (day < cut) delete d[day];
      }
      hl = { key, at: now, data };
    } catch (_) { hl = p; }
  }
  b.session_days = hl || null;
  b.day_range = {};
  for (const u of unds) {
    const r = dayRange(hl?.data?.[u], [b.stock_snapshots?.default?.[u], b.stock_snapshots?.overnight?.[u]], now);
    if (r) b.day_range[u] = r;
  }
}

// mode: 'full' (no cache / forced), 'update' (download only what's new), 'closed' (market closed since the
// cached copy: only open orders and positions are checked, plus stock prints while a session trades)
async function fetchBundle(creds, benchmarks, force = false) {
  const api = new Alpaca(creds);
  const cache = force ? null : await loadCache(creds);
  const now = Date.now();
  const clockC = cache?.clock;
  const closedSince = cache && clockC && !clockC.is_open && clockC.next_open && now < Date.parse(clockC.next_open);
  const syms = (acts) => [...new Set([...tradedUnderlyings(acts), ...benchmarks])].sort();

  let pre = null;              // positions/orders already fetched by the closed-market check
  if (closedSince) {
    step('Market closed since the last download: checking open orders and positions…');
    let positions, orders;
    try { [positions, orders] = await Promise.all([api.positions(), api.openOrders()]); }
    catch (e) {
      if (e.status === 401 || e.status === 403) throw new Error(`Alpaca rejected these keys for the ${creds.env} endpoint.`);
      throw e;
    }
    if (posKey(positions) === posKey(cache.positions || [])) {
      const [parents, clockNow] = await Promise.all([legParents(api, cache, orders), api.clock().catch(() => null)]);
      const b = { ...cache, positions, orders, ...parents };
      // the saved quotes are the closing ones (fetch just new contracts), else fetch them all once more
      if (clockNow) b.clock = clockNow;
      const optUnds = optionUnds(positions, orders);
      const final = optionQuotesFinal(b.clock, cache, optUnds);
      const allOpts = [...new Set([...positions.filter((p) => p.asset_class === 'us_option').map((p) => p.symbol), ...orderOptionSymbols(orders)])];
      b.option_snapshots = { ...(b.option_snapshots || {}) };
      const newOpts = final ? allOpts.filter((s) => !b.option_snapshots[s]) : allOpts;
      if (newOpts.length) {
        step(`Loading quotes and Greeks for ${newOpts.length} option contracts…`);
        Object.assign(b.option_snapshots, await api.optionSnapshots(newOpts));
      }
      if (allOpts.length) b.option_feed = await api.optionFeed(allOpts[0]) ?? b.option_feed ?? null;
      b.option_quotes_final = final || closingQuotesFrom(b.clock, Date.now(), 15, optUnds);
      const rpUnds = [...new Set([...orderOptionSymbols(orders)].map((s) => OCC.exec(s)[1]))];
      const newUnds = rpUnds.filter((u) => !(b.stock_snapshots?.default || {})[u]);
      if (stockSessionLive() || newUnds.length) {
        const want = stockSessionLive() ? [...new Set([...rpUnds, ...Object.keys(b.stock_snapshots?.default || {})])] : newUnds;
        step('Checking after-hours / overnight prices…');
        const [dflt, night] = await Promise.all([api.stockSnapshots(want), api.stockSnapshots(want, 'overnight')]);
        b.stock_snapshots = { default: { ...(b.stock_snapshots?.default || {}), ...dflt },
                              overnight: { ...(b.stock_snapshots?.overnight || {}), ...night } };
      }
      await addDayRanges(api, b, cache, [...new Set([...rpUnds, ...positions.filter((p) => p.asset_class === 'us_option').map((p) => OCC.exec(p.symbol)?.[1]).filter(Boolean)])].sort());
      const tried = new Set(b.barsTried || Object.keys(b.bars));
      const needBars = syms(b.activities).filter((s) => !tried.has(s));
      if (needBars.length) {
        b.bars = { ...b.bars, ...await api.dailyBars(needBars, b.barStart) };
        b.barsTried = [...tried, ...needBars];
      }
      const optSyms = [...new Set([...positions.filter((p) => p.asset_class === 'us_option').map((p) => p.symbol), ...orderOptionSymbols(orders)])];
      b.last_trades = await lastTradeData(api, b.clock, optSyms, cache, b.option_snapshots);
      await addIntraday(api, b);
      const fv = await addFairValueData(api, b, cache, b.barStart);
      await saveCache(creds, { ...b, ...fv, savedAt: cache.savedAt });
      return { bundle: b, meta: { mode: 'closed', calls: api.calls, savedAt: cache.savedAt } };
    }
    step('Positions changed since the last download (expiration, assignment or a fill): updating…');
    pre = { positions, orders };
  }

  step('Checking keys and loading account…');
  // what doesn't depend on anything downloads at the same time as the key check: the new activity and, on an update,
  // the equity history since the last download (a refused key still reports the key check's error)
  const quiet = (p) => { p.catch(() => {}); return p; };
  const lastAct = cache && cache.activities.map(actDate).filter(Boolean).sort().pop();
  const actsP = quiet(cache ? api.activities(lastAct ? new Date(Date.parse(lastAct) - 3 * 864e5).toISOString().slice(0, 10) : undefined) : api.activities());
  const lastTs = cache?.portfolio_history?.timestamp?.at(-1);
  const histP = cache && lastTs ? quiet(api.portfolioHistory(iso(new Date((lastTs - 7 * 86400) * 1000)))) : null;
  let account;
  try { account = await api.account(); }
  catch (e) {
    if (e.status === 401 || e.status === 403) {
      throw new Error(`Alpaca rejected these keys for the ${creds.env} endpoint. Check the key pair and the Live/Paper switch.`);
    }
    throw e;
  }
  let activities, portfolio_history, bars, barStart, barsFullAt, newActs = [];
  if (cache) {
    step('Downloading new account activity…');
    const fresh = await actsP;
    const known = new Set(cache.activities.map((a) => a.id));
    newActs = fresh.filter((a) => !a.id || !known.has(a.id));
    activities = mergeActivities(cache.activities, fresh);
    note(`${newActs.length} new`);
  } else {
    step('Downloading account activity…');
    activities = await actsP;
  }
  const first = activities.map(actDate).filter(Boolean).sort()[0] || new Date(now - 365 * 864e5).toISOString().slice(0, 10);
  barStart = new Date(new Date(first).getTime() - 7 * 864e5).toISOString().slice(0, 10) + 'T00:00:00Z';
  // the equity history, positions, open orders and daily prices don't depend on each other: all at the same time
  step('Downloading equity history, positions, open orders and daily prices…');
  const phP = cache ? (histP ? histP.then((h) => mergeHistory(cache.portfolio_history, h)) : Promise.resolve(cache.portfolio_history))
    : api.portfolioHistory(`${first}T00:00:00Z`);
  const posP = quiet(pre ? Promise.resolve(pre.positions) : api.positions());
  const ordP = quiet(pre ? Promise.resolve(pre.orders) : api.openOrders());
  quiet(phP);
  const allSyms = syms(activities);
  let barsTried;
  const weekly = !cache || !(now - (cache.barsFullAt || 0) < BARS_FULL_DAYS * 864e5) || cache.barStart !== barStart;
  if (weekly) {
    step(`Downloading daily prices for ${allSyms.length} symbols…`);
    bars = await api.dailyBars(allSyms, barStart);
    barsFullAt = now;
    barsTried = allSyms;
  } else {
    // a split rewrites a symbol's whole adjusted history; new symbols need their full history too
    const split = new Set(newActs.filter((a) => /^(SPLIT|SPIN|REORG|NC)$/.test(a.activity_type || '') && a.symbol)
      .map((a) => (OCC.exec(a.symbol)?.[1] || a.symbol)));
    const tried = new Set(cache.barsTried || Object.keys(cache.bars));
    const full = allSyms.filter((s) => !tried.has(s) || split.has(s));
    const inc = allSyms.filter((s) => !full.includes(s) && cache.bars[s]);   // symbols with no bars stay skipped
    barsTried = [...new Set([...tried, ...allSyms])];
    step(`Updating daily prices (${inc.length} symbols${full.length ? `, ${full.length} in full` : ''})…`);
    const merged = mergeBars(cache.bars, inc.length ? await dailyBarsSince(api, inc, (s) => cache.bars[s].at(-1)?.t, barStart) : {});
    bars = merged.bars;
    const redo = [...new Set([...full, ...merged.rescaled])];
    if (merged.rescaled.length) note(`(re-adjusted history: ${merged.rescaled.join(', ')})`);
    if (redo.length) bars = { ...bars, ...await api.dailyBars(redo, barStart) };
    barsFullAt = cache.barsFullAt;
  }
  const [ph, positions, orders] = await Promise.all([phP, posP, ordP]);
  portfolio_history = ph;
  if (!cache) note(`${portfolio_history.timestamp.length} days`);
  const [snaps, parents] = await Promise.all([fetchSnapshots(api, positions, orders, tradedUnderlyings(activities), bars, cache), legParents(api, cache, orders)]);
  const bundle = { account, activities, portfolio_history, positions, bars, orders, ...parents, ...snaps };
  const [, fv] = await Promise.all([addIntraday(api, bundle), addFairValueData(api, bundle, cache, barStart)]);
  await saveCache(creds, { ...bundle, ...fv, barStart, barsFullAt, barsTried, savedAt: now });
  return { bundle, meta: { mode: cache ? 'update' : 'full', calls: api.calls, newActs: newActs.length } };
}

// Multi-leg orders' leg order id -> the order's id, so the engine can tie a multi-leg order's leg fills (each
// carries its leg's own order id) to the one order that placed them. Kept with the saved history: the first
// download takes the latest 500 closed orders, later ones only those submitted since shortly before the last
// download, plus the open orders (one placed earlier that fills later was open at an earlier download).
// Best effort: when Alpaca can't be reached, the map stays as it was and fills are grouped as before.
async function legParents(api, cache, openOrders) {
  const prev = cache?.mleg_parents && cache.mleg_parents_at ? cache : null;
  const map = { ...(prev?.mleg_parents || {}) };
  const add = (list) => {
    for (const o of list || []) if (o.order_class === 'mleg' && o.id) for (const l of o.legs || []) if (l.id) map[l.id] = o.id;
  };
  add(openOrders);
  let at = prev?.mleg_parents_at || 0;
  try {
    const now = Date.now();
    // a page's first look at the cancelled orders (recentCancels, right after) needs the latest 500 closed orders: the
    // same download answers this one too (closedOrders keeps it for 30 seconds)
    if (prev && !cancelSeen) await api.closedOrders();
    add(await api.closedOrders(prev ? new Date(prev.mleg_parents_at - 5 * 6e4).toISOString() : undefined));
    at = now;
  } catch (_) { /* keep what we had */ }
  return at ? { mleg_parents: map, mleg_parents_at: at } : { mleg_parents: map };
}

// ------------------------------------------------------------------------------ engine
// The analysis engine is a Rust program compiled to WebAssembly (engine-<build>.wasm, ~0.5 MB). It has a
// tiny C-style interface: copy two UTF-8 strings in, call aa_run, read the JSON result back out.
let engineReady = null;
function loadEngine() {
  if (engineReady) return engineReady;
  engineReady = (async () => {
    let file = MY_BUILD ? `engine-${MY_BUILD}.wasm` : null;
    if (!file) file = (await (await fetch('manifest.json', { cache: 'no-store' })).json()).engine;   // local preview
    const res = await fetch(file);
    if (!res.ok) {
      throw new Error(res.status === 404 ? 'A new version of this page was published: reload the page to use it.'
        : `Could not download the analysis engine (HTTP ${res.status}).`);
    }
    return WebAssembly.compile(await res.arrayBuffer());
  })();
  return engineReady;
}

// The engine runs in a worker (engine-worker.js): a rebuild, including the live 5-second ones, never
// blocks scrolling or clicks. Same code inline if the browser can't start the worker.
let engineWorker = null, engineSeq = 0;
const enginePending = new Map();
function getWorker() {
  if (engineWorker !== null) return engineWorker;
  try {
    engineWorker = new Worker(new URL('./engine-worker.js', import.meta.url));
    engineWorker.onmessage = ({ data }) => {
      const p = enginePending.get(data.id);
      if (!p) return;
      enginePending.delete(data.id);
      if (data.error) p.reject(new Error(data.error)); else p.resolve(data.out);
    };
    engineWorker.onerror = (e) => {
      console.warn('Engine worker failed; running the engine on the page instead:', e.message);
      for (const p of enginePending.values()) p.reject(new Error('The analysis engine stopped: ' + (e.message || 'worker error')));
      enginePending.clear();
      engineWorker = false;
    };
  } catch (e) {
    console.warn('No engine worker; running the engine on the page:', e);
    engineWorker = false;
  }
  return engineWorker;
}
// the engine hands back its Kalman filters (see kf in strategies.js) with every report: kept and saved
async function runEngine(mod, bundleJson, optsJson) {
  const out = await runEngineOn(mod, bundleJson, optsJson);
  if (out?.kf) { kf.merge(out.kf); delete out.kf; }
  return out;
}
async function runEngineOn(mod, bundleJson, optsJson) {
  const w = getWorker();
  if (w) {
    const id = ++engineSeq;
    return new Promise((resolve, reject) => {
      enginePending.set(id, { resolve, reject });
      w.postMessage({ id, mod, bundleJson, optsJson, now: Date.now(), tz: -new Date().getTimezoneOffset() });
    });
  }
  return runEngineHere(mod, bundleJson, optsJson);
}
// one instance kept between runs, as in the worker (a new one after a failure)
let hereInst = null, hereMod = null;
async function runEngineHere(mod, bundleJson, optsJson) {
  if (!hereInst || hereMod !== mod) { hereInst = (await WebAssembly.instantiate(mod, {})).exports; hereMod = mod; }
  const x = hereInst;
  const enc = new TextEncoder();
  const put = (str) => {
    const b = enc.encode(str);
    const p = x.aa_alloc(b.length);
    new Uint8Array(x.memory.buffer, p, b.length).set(b);
    return [p, b.length];
  };
  const read = (p, n) => new TextDecoder().decode(new Uint8Array(x.memory.buffer, p, n));
  const [bp, bl] = put(bundleJson);
  const [op, ol] = put(optsJson);
  try {
    x.aa_run(bp, bl, op, ol, Date.now(), -new Date().getTimezoneOffset());
  } catch (e) {   // a panic in the engine aborts the call; it left its message behind
    const msg = read(x.aa_panic_ptr(), x.aa_panic_len());
    hereInst = null;
    throw new Error('The analysis engine failed' + (msg ? `: ${msg}` : ` (${e.message})`));
  }
  x.aa_free(bp, bl); x.aa_free(op, ol);
  const out = JSON.parse(read(x.aa_out_ptr(), x.aa_out_len()));
  if (out.error) throw new Error(out.error);
  return out;
}

// ------------------------------------------------------------------------------- run
let reports = null;

// the Benchmarks box starts at the default list (benchmarks.js); a run compares against what it holds, or the default when it's empty
$('bench').defaultValue = BENCHMARKS.join(' ');
const benchList = () => ($('bench').value || BENCHMARKS.join(' ')).toUpperCase().split(/[\s,]+/).filter(Boolean);

let lastCreds = null;     // kept in memory for this tab only, so Refresh needs no re-entry
let currentView = 'full';
let currentTab = null;    // report tab the viewer is on
let rep = null;           // the shown report's controls, from its own script
let resumeY = 0;          // scroll position to come back to after a reload for a new version
try {                     // restored after an automatic reload for a new version
  const keep = JSON.parse(sessionStorage.getItem('aa-resume') || 'null');
  sessionStorage.removeItem('aa-resume');
  if (keep) {
    currentTab = /^[a-z]{1,30}$/.test(keep.tab || '') ? keep.tab : null;
    currentView = keep.view === 'share' ? 'share' : 'full';
    $('viewFull').classList.toggle('on', currentView === 'full');     // the switch shows the view that comes back
    $('viewShare').classList.toggle('on', currentView === 'share');
    if (Number.isFinite(keep.y)) resumeY = Math.max(0, keep.y);
  }
} catch (e) { /* storage unavailable */ }

// ------------------------------------------------------------------ new deployments
// Every deployment has a new build id (in app.js?v=<build> and manifest.json). When a newer one is live,
// reload into it: straight back to the report if this device is kept unlocked, otherwise offer a button
// (reloading would drop keys held only in this tab's memory).
const MY_BUILD = new URL(import.meta.url).searchParams.get('v');
const MY_TIME = Number(new URL(import.meta.url).searchParams.get('t')) || 0;     // when this build was made (seconds)
// GitHub Pages lets browsers and its CDN keep index.html for up to 10 minutes, so a plain reload can bring
// back the old page. The manifest is fetched past both caches, and an update loads the page under a new
// URL (?b=<build>), which neither cache has seen.
async function liveBuild() {
  if (!MY_BUILD) return null;           // local preview without build stamps
  try {
    const m = await (await fetch(`manifest.json?t=${Date.now()}`, { cache: 'no-store' })).json();
    if (typeof m.build !== 'string' || !/^[0-9a-f]{6,40}$/.test(m.build)) return null;
    // the CDN can still hand out an older deployment's manifest for a few minutes after a newer one: only move forward
    if (MY_TIME && !(Number(m.time) > MY_TIME)) return null;
    return m.build;
  } catch (e) { return null; }
}
async function newerBuild() {
  const b = await liveBuild();
  return b && b !== MY_BUILD ? b : null;
}
let pendingBuild = null;
function reloadForUpdate() {
  try { sessionStorage.setItem('aa-resume', JSON.stringify({ tab: currentTab, view: currentView, y: Math.round(scrollY) })); } catch (e) { /* ignore */ }
  const u = new URL(location.href);
  if (pendingBuild) u.searchParams.set('b', pendingBuild); else u.searchParams.set('b', String(Date.now()));
  location.replace(u.href);
}
let reloadWhenIdle = false;
async function checkForUpdate() {
  const nb = refreshing ? null : await newerBuild();
  if (!nb) return false;
  pendingBuild = nb;
  const st = $('refreshStatus');
  if (st.querySelector('.linkbtn')) return true;       // already offered
  st.classList.remove('err');
  if (!$('lock').hidden) {              // kept unlocked: the reload reopens the report by itself
    // never while the reader is busy: an order or bug report popup open, or re-pricing edits; reload once they're done
    if ($('ordDlg').open || $('repDlg').open || rpEdited()) {
      st.textContent = `· A new version is live: it loads when you close the ${$('repDlg').open ? 'bug report' : 'order'} popup.`;
      reloadWhenIdle = true;
      return true;
    }
    st.textContent = '· A new version is live: reloading…';
    setTimeout(reloadForUpdate, 600);
  } else {
    st.textContent = '· A new version is live. ';
    const b = document.createElement('button');
    b.type = 'button'; b.className = 'linkbtn'; b.textContent = 'Reload to update';
    b.title = 'Reload the page; keys that were only held in this tab will need to be entered again';
    b.onclick = reloadForUpdate;
    st.append(b);
  }
  return true;
}
// Opened or reloaded into an old copy of the page: go to the live one right away, unless keys have been
// typed (they'd be lost) or a report is loading from keys held only in this tab. One try per build.
let keysTyped = false;
for (const id of ['form', 'unlockForm']) $(id).addEventListener('input', () => { keysTyped = true; });
(async () => {
  const here = new URL(location.href);
  const tried = here.searchParams.get('b');
  const nb = await newerBuild();
  if (!nb) {
    if (tried && MY_BUILD) { here.searchParams.delete('b'); history.replaceState(history.state, '', here.href); }
    return;
  }
  if (tried === nb) return;                         // the new page didn't come: don't loop; the usual checks offer it later
  pendingBuild = nb;
  const busy = !$('progress').hidden && $('lock').hidden;
  if (!keysTyped && !busy && $('result').hidden) { reloadForUpdate(); return; }
  if (!$('result').hidden) { checkForUpdate(); return; }
  // still on the form or loading: offer the update where it can be seen (the report's status line isn't yet)
  const note = document.createElement('p');
  note.className = 'updnote';
  note.textContent = 'A new version of this page is live. ';
  const b = document.createElement('button');
  b.type = 'button'; b.className = 'linkbtn'; b.textContent = 'Reload to update';
  b.title = 'Reload the page; keys typed here but not saved will need to be entered again';
  b.onclick = reloadForUpdate;
  note.append(b);
  document.querySelector('main').prepend(note);
  new MutationObserver((_, mo) => { if (!$('result').hidden) { note.remove(); mo.disconnect(); checkForUpdate(); } })
    .observe($('result'), { attributes: true, attributeFilter: ['hidden'] });
})();
// backup for a tab left open: look for a new version every few minutes (reloads by itself when it can)
setInterval(() => { if (!$('result').hidden) checkForUpdate(); }, 5 * 60e3);
// coming back to the page: a new version of the app if there is one, otherwise fresh data (updated in place)
document.addEventListener('visibilitychange', async () => {
  if (document.visibilityState === 'visible' && !$('result').hidden && !(await checkForUpdate())) autoRefresh();
});
// switching back from another window (not another tab) only fires focus
let lastFocusCheck = 0;
window.addEventListener('focus', () => {
  if ($('result').hidden || Date.now() - lastFocusCheck < 30e3) return;
  lastFocusCheck = Date.now();
  // the page stayed visible behind the other window (DevTools, say): its live updates kept running and already have
  // what changes (positions, open orders, quotes; a fill changes the positions, which starts a full refresh)
  checkForUpdate().then((upd) => { if (!upd && !(Date.now() - lastLiveAt < 2 * LIVE_EVERY)) autoRefresh(); });
});
let refreshing = false;
let applying = false;      // the Ignore popup's Apply is working out the report (the tab bar's spinner shows)
let altPending = null;     // after an Apply, the report at the other Pricing, which follows the one shown
// The tab bar's spinner, just left of Pricing (of Theme in the shareable view): it turns while a refresh
// (the Refresh button or an automatic one) or a live update is downloading, or while one of the Strategy explorer's screeners
// (its lists and its scan) is loading (screening: how many are).
let screening = 0;
const spinL = document.createElement('span');
spinL.className = 'spin';
spinL.setAttribute('aria-hidden', 'true');
spinL.title = 'Updating';
const spin = () => spinL.classList.toggle('on', refreshing || liveBusy || applying || screening > 0 || $('refresh').disabled);   // disabled: a refresh is starting

// Keep the report current without a manual Refresh: on coming back to the page, re-check orders, positions and quotes (at most every 30 s, every 10 minutes while the market is closed) and redraw only if something changed. Switching report tabs reuses what's already loaded.
// Skipped while the order popup is open or the re-pricing inputs hold edits (a redraw would drop them).
let lastAutoAt = 0;
// While the market is closed, automatic updates (live updates and coming back to the page) run at most every 10 minutes.
const CLOSED_EVERY = 10 * 60e3;
// While it's open, live updates (here and in the Strategy explorer's live price panel) run every 15 seconds.
const LIVE_EVERY = 15e3;
// (closed: unless options held or in open orders trade in an extended session now, hours.js)
const marketClosed = () => lastBundle?.clock?.is_open === false && !undsTrading(optionUnds(lastBundle.positions, lastBundle.orders));
const rpEdited = () => Boolean(rep && rep.edited());
// Update once more a minute after the next market open (fresh quotes), whatever the page is doing; or after the
// next extended options session's open, when options held or in open orders trade in it first.
let openTimer = null;
function scheduleOpen(clock, unds = []) {
  clearTimeout(openTimer);
  const t = clock && !clock.is_open && clock.next_open && Date.parse(firstOptionsOpen(clock.next_open, unds.filter((u) => !optionsOpen(Date.now(), u))));
  if (!t) return;
  const wait = Math.min(Math.max(t - Date.now(), 0) + 60e3, 2 ** 31 - 1);
  openTimer = setTimeout(function tick() {
    if (!lastCreds) return;
    if (refreshing || $('ordDlg').open || rpEdited()) { openTimer = setTimeout(tick, 60e3); return; }   // try again shortly
    lastAutoAt = 0;
    refresh(false, true);
  }, wait);
}
function autoRefresh() {
  if (!lastCreds || refreshing || $('result').hidden || $('ordDlg').open || rpEdited()) return;
  if (Date.now() - lastAutoAt < (marketClosed() ? CLOSED_EVERY : 30e3)) return;
  refresh(false, true);
}

// Live updates, like the strategy explorer's: every 15 seconds on every tab (every 10 minutes while the market is closed), fetch fresh
// positions, open orders and quotes (nothing else) and rebuild the report from the saved history when any
// of them moved. A changed position means a fill or expiration: that takes a full refresh instead.
// The reader's view (tab, scroll, dropdowns, row checkboxes, sorting, re-pricing edits) is kept by render().
let liveBusy = false;
let lastLiveAt = 0;
// The bundle as JSON: the history part (activities, bars, equity history...) only changes on a full
// refresh, so its text is kept and the live part (positions, orders, quotes, clock) is spliced in.
const LIVE_KEYS = ['positions', 'orders', 'option_snapshots', 'option_feed', 'stock_snapshots', 'prices', 'clock', 'last_trades', 'day_range'];
let histJson = { acts: null, bars: null, text: '' };
function bundleJson(b) {
  if (histJson.acts !== b.activities || histJson.bars !== b.bars) {
    const rest = { ...b };
    for (const k of LIVE_KEYS) delete rest[k];
    delete rest.session_hilo; delete rest.session_days;     // only the app uses them (for day_range)
    delete rest.option_quotes_final;
    delete rest.stocks_quiet_at;
    histJson = { acts: b.activities, bars: b.bars, text: JSON.stringify(rest) };
  }
  const live = JSON.stringify(Object.fromEntries(LIVE_KEYS.map((k) => [k, b[k] ?? null])));
  return histJson.text.length > 2 ? histJson.text.slice(0, -1) + ',' + live.slice(1) : live;
}
// A redraw waits until the reader has stopped scrolling (or dragging, or touching) for a moment.
// A redraw must never interrupt you: it waits while you scroll, move or hold the mouse, type, hover a
// chart (its tooltip would vanish) or have a field or dropdown focused (the cursor or open list would go).
let lastScrollAt = 0, pointerHeld = false, overChart = false;
for (const ev of ['scroll', 'wheel', 'touchstart', 'touchmove', 'pointerdown', 'pointermove', 'keydown', 'input']) {
  addEventListener(ev, () => { lastScrollAt = Date.now(); }, { passive: true, capture: true });
}
addEventListener('pointerdown', () => { pointerHeld = true; }, { passive: true, capture: true });
for (const ev of ['pointerup', 'pointercancel', 'blur']) addEventListener(ev, () => { pointerHeld = false; }, { passive: true, capture: true });
addEventListener('pointerover', (e) => { overChart = !!e.target.closest?.('.js-plotly-plot'); }, { passive: true, capture: true });
document.addEventListener('pointerleave', () => { overChart = false; }, { passive: true });
const editing = () => { const a = document.activeElement; return !!a && a !== document.body && a.matches('input, select, textarea, [contenteditable]'); };
const userBusy = (ms = 1200) => Date.now() - lastScrollAt < ms || pointerHeld || overChart || editing();
async function whenStill(ms = 1200) {
  while (userBusy(ms)) await new Promise((r) => setTimeout(r, 200));
}
// Order events stream (stream.js): positions and open orders are downloaded on an event (or a reconnection, which
// may have missed some), and at least every ORDERS_EVERY in case something changes them without one; otherwise
// a live update keeps the ones it has. Without the stream they're downloaded on every live update.
const ORDERS_EVERY = 5 * 60e3;
let ordersDirty = false, lastOrdersAt = 0, orderTimer = null;
let tpTimer = 0;
function orderEvent() {
  ordersDirty = true;
  clearTimeout(tpTimer);
  tpTimer = setTimeout(() => tpCheck(), 600);       // a take-profit follows a fill even while the report can't redraw
  clearTimeout(orderTimer);
  orderTimer = setTimeout(liveTick, 400);
}
async function liveTick() {
  if (liveBusy || refreshing || !lastCreds || !lastBundle || document.hidden || $('result').hidden || currentView !== 'full'
      || $('ordDlg').open || rpEdited()) return;
  if (!ordersDirty && marketClosed() && Date.now() - Math.max(lastLiveAt, lastAutoAt) < CLOSED_EVERY) return;
  lastLiveAt = Date.now();
  liveBusy = true;
  spin();
  const sink = stepSink;
  stepSink = () => {};
  try {
    const api = new Alpaca(lastCreds);
    const keep = stream.ordersLive() && !ordersDirty && Date.now() - lastOrdersAt < ORDERS_EVERY;
    if (!keep) { ordersDirty = false; lastOrdersAt = Date.now(); }
    const [positions, orders] = keep ? [lastBundle.positions || [], lastBundle.orders || []] : await Promise.all([api.positions(), api.openOrders()]);
    if (!keep) tpCheck(orders);
    if (posKey(positions) !== posKey(lastBundle.positions || [])) { stepSink = sink; liveBusy = false; return refresh(false, true); }
    stream.want('report', streamWants(positions, orders));
    const snaps = await fetchSnapshots(api, positions, orders, tradedUnderlyings(lastBundle.activities), lastBundle.bars, lastBundle);
    const b = { ...lastBundle, positions, orders, ...snaps, prices: { ...(lastBundle.prices || {}), ...snaps.prices } };
    if (!snaps.clock) b.clock = lastBundle.clock;
    const sig = bundleSig(b);
    if (sig === lastSig || refreshing) return;
    const mod = await loadEngine();
    const benchmarks = benchList();
    const out = await runEngine(mod, bundleJson(b), JSON.stringify({ benchmarks, start: $('start').value || null, pricing: pricing.mode, ...(await modelOpts()), ignore: ignoreOpt() }));
    await whenStill();
    if (refreshing || $('ordDlg').open || rpEdited() || lastBundle.activities !== b.activities) return;   // something else took over meanwhile
    lastBundle = b; lastSig = sig; lastOrders = orders; lastPositions = positions;
    applyResult(out);
  } catch (e) {
    console.warn('Live update failed:', e);
  } finally {
    stepSink = sink;
    liveBusy = false;
    spin();
    if (ordersDirty) orderEvent();      // an order event came in meanwhile
  }
}
setInterval(liveTick, LIVE_EVERY);

let lastMeta = null;
let lastOrders = [];
let lastPositions = [];
let lastCancelled = [];    // option limit orders cancelled in the last day and not placed again (Re-place)       // open orders as Alpaca returned them, for the change-price popup
// What a report is built from that changes during the day: open orders, positions and their marks,
// quotes and stock prints. Equal signatures mean re-running the engine would draw the same report.
function bundleSig(b) {
  const q = (s) => [s?.latestQuote?.bp, s?.latestQuote?.ap, s?.latestTrade?.p, s?.impliedVolatility];
  return JSON.stringify([
    (b.orders || []).map((o) => [o.id, o.status, o.limit_price, o.stop_price, o.qty, o.filled_qty]),
    (b.positions || []).map((p) => [p.symbol, p.qty, p.current_price]),
    Object.entries(b.option_snapshots || {}).map(([k, v]) => [k, q(v)]),
    Object.entries(b.stock_snapshots || {}).map(([f, book]) => [f, Object.entries(book || {}).map(([k, v]) => [k, v?.latestTrade?.p, v?.dailyBar?.c])]),
    b.prices, (b.activities || []).length, b.clock?.is_open, b.last_trades?.at, b.day_range,
  ]);
}
let lastSig = null;
// what the Ignore popup leaves out (see the popup, further down)
const IGNORE_KEY = 'aa-ignore';
const undOf = (sym) => { const m = /^([A-Z.]+)\d{6}[CP]\d{8}$/.exec(sym || ''); return m ? m[1] : sym; };
// closed trades can no longer be ignored: forget any saved by earlier versions of the popup
try {
  const v = JSON.parse(localStorage.getItem(IGNORE_KEY) || 'null');
  if (v && 'trades' in v) { delete v.trades; localStorage.setItem(IGNORE_KEY, JSON.stringify(v)); }
} catch (_) { /* storage unavailable */ }
function ignoreOpt() {
  try {
    const v = JSON.parse(localStorage.getItem(IGNORE_KEY) || '{}');
    const keys = (x) => (Array.isArray(x) ? x : []).map((t) => t.key);
    return { symbols: Array.isArray(v.symbols) ? v.symbols : [], fills: keys(v.fills) };
  } catch (_) { return { symbols: [], fills: [] }; }
}
const isIgnored = (sym) => { const s = ignoreOpt().symbols; return !!sym && (s.includes(sym) || s.includes(undOf(sym))); };
const orderIgnored = (o) => isIgnored(o.symbol) || (o.legs || []).some((l) => isIgnored(l.symbol));
let lastBundle = null;     // what the report on screen was built from (live updates swap in fresh quotes)
async function analyze(creds, force = false, onlyIfChanged = false) {
  const benchmarks = benchList();
  const engine = loadEngine();   // download the engine in parallel with the API calls
  ordersDirty = false; lastOrdersAt = Date.now();     // positions and open orders are downloaded now
  const { bundle, meta } = await fetchBundle(creds, benchmarks, force);
  lastMeta = meta;
  lastOrders = bundle.orders || [];
  lastPositions = bundle.positions || [];
  stream.want('report', streamWants(lastPositions, lastOrders));
  lastCancelled = await recentCancels(new Alpaca(creds), lastOrders);
  tpCheck(lastOrders);
  scheduleOpen(bundle.clock, optionUnds(lastPositions, lastOrders));
  const sig = bundleSig(bundle);
  if (onlyIfChanged && sig === lastSig) return null;      // nothing new: keep the report as it is
  lastSig = sig;
  step('Starting the analysis engine…');
  const mod = await engine;
  step(`Rebuilding ${bundle.activities.length} activities into lots, strategies and charts…`);
  await new Promise((r) => setTimeout(r, 30));  // let the progress text paint
  await kf.ready;
  const opts = { benchmarks, start: $('start').value || null, pricing: pricing.mode, ...(await modelOpts()), ignore: ignoreOpt() };
  const out = await runEngine(mod, bundleJson(bundle), JSON.stringify(opts));
  lastBundle = bundle;
  return out;
}

// The engine sends the full report at both Pricing settings (mid and model; Auto is one of them): which one
// the header's Pricing picks now
const pricedKey = (out) => (pricing.mode === 'auto' ? out.auto : pricing.mode);
function applyResult(out) {
  if (out.alt && !out.byPricing) out.byPricing = { [out.pricing]: { full: out.full, summary: out.summary }, [out.alt.pricing]: { full: out.alt.full, summary: out.alt.summary } };
  const k = out.byPricing ? pricedKey(out) : null;
  if (k && out.byPricing[k]) { out.full = out.byPricing[k].full; out.summary = out.byPricing[k].summary; out.pricing = k; }
  reports = out;
  renderCancelled();
  render(reports[currentView]);
  preparseAlt();
  const s = out.summary;
  $('summary').innerHTML = s
    ? `<b>${fmtMoney(s.equity)}</b> equity · P&amp;L <b>${fmtMoney(s.pnl, true)}</b> · unrealized <b>${fmtMoney(s.unrealized, true)}</b> · time-weighted <b>${fmtPct(s.twr)}</b> · max drawdown <b>${fmtPct(s.max_dd)}</b>`
    : 'Report ready.';
  const t = (ms) => new Date(ms).toLocaleString([], { weekday: 'short', hour: 'numeric', minute: '2-digit' });
  const m = lastMeta || {};
  const how = m.mode === 'closed'
    ? ` · market closed: ${m.calls} request${m.calls === 1 ? '' : 's'}, history from the copy saved ${t(m.savedAt)}`
    : m.mode === 'update' ? ` · ${m.calls} requests, only new data (${m.newActs} new activit${m.newActs === 1 ? 'y' : 'ies'})`
    : m.mode === 'full' ? ` · full download, ${m.calls} requests` : '';
  $('updated').textContent = 'Updated ' + new Date().toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' }) + how;
  $('refreshAll').hidden = !(m.mode === 'closed' || m.mode === 'update');
}

async function run(creds) {
  lastCreds = creds;
  stream.start(creds, { feed: () => FEED.mode, onOrder: orderEvent });
  $('login').hidden = true;
  $('unlock').hidden = true;
  $('progress').hidden = false;
  $('error').hidden = true;
  $('steps').innerHTML = '';
  currentStep = null;
  try {
    const out = await analyze(creds);
    lastAutoAt = Date.now();
    step('Done.');
    currentStep.classList.replace('active', 'done');
    $('progress').hidden = true;
    $('result').hidden = false;
    applyResult(out);
  } catch (e) {
    console.error(e);
    $('error').textContent = e.message || String(e);
    $('error').hidden = false;
    const back = document.createElement('button');
    back.textContent = 'Back';
    back.className = 'ghost';
    back.onclick = () => location.reload();
    $('error').after(back);
  }
}

// Re-fetch and re-analyze with the in-memory keys; the current report stays up until the new one is ready.
async function refresh(force = false, auto = false) {
  if (!lastCreds || refreshing) return;
  lastAutoAt = Date.now();
  const btn = $('refresh');
  btn.disabled = true;                  // immediate feedback, also while checking for a new version
  btn.textContent = 'Refreshing…';
  spin();
  if (await checkForUpdate()) { btn.disabled = false; btn.textContent = 'Refresh'; spin(); return; }   // the new version re-runs the report itself
  refreshing = true;
  $('refreshStatus').classList.remove('err');
  stepSink = (t) => { $('refreshStatus').textContent = '· ' + t; };
  try {
    const out = await analyze(lastCreds, force, auto);
    if (out && auto) await whenStill();      // an automatic redraw waits until scrolling has stopped
    if (out) applyResult(out);
    $('refreshStatus').textContent = auto && out ? '· Updated: orders or quotes changed' : '';
  } catch (e) {
    console.error(e);
    $('refreshStatus').textContent = '· Refresh failed: ' + (e.message || String(e)) + ' Showing the previous report.';
    $('refreshStatus').classList.add('err');
  } finally {
    stepSink = null;
    refreshing = false;
    btn.disabled = false;
    btn.textContent = 'Refresh';
    spin();
  }
}

function show(which) {
  currentView = which;
  render(reports[which]);
  $('viewFull').classList.toggle('on', which === 'full');
  $('viewShare').classList.toggle('on', which === 'share');
}

function download(which) {
  const blob = new Blob([reports[which]], { type: 'text/html' });
  const a = document.createElement('a');
  a.href = URL.createObjectURL(blob);
  a.download = which === 'share' ? 'alpaca-report-shareable.html' : 'alpaca-report.html';
  a.click();
  setTimeout(() => URL.revokeObjectURL(a.href), 5000);
}

const fmtMoney = (v, signed) => (v < 0 ? '−' : signed && v > 0 ? '+' : '') + '$' +
  Math.abs(v).toLocaleString(undefined, { maximumFractionDigits: 0 });
const fmtPct = (v) => (v < 0 ? '−' : '+') + Math.abs(v * 100).toFixed(1) + '%';

// ------------------------------------------------------------------------------- theme
const THEME_KEY = 'alpaca-analyzer.theme';
const darkMQ = matchMedia('(prefers-color-scheme: dark)');
const effectiveTheme = () => document.documentElement.dataset.theme || (darkMQ.matches ? 'dark' : 'light');

function setTheme(t) {
  document.documentElement.dataset.theme = t;
  try { localStorage.setItem(THEME_KEY, t); } catch (e) { /* storage unavailable */ }
  if (rep) rep.retheme();
}

$('themeBtn').addEventListener('click', () => setTheme(effectiveTheme() === 'dark' ? 'light' : 'dark'));

// ------------------------------------------------------------------------------- pricing
// The header's Pricing (mid, model, or auto: the model while the market is closed): the explorer and the
// report again at once, from what's already downloaded
// It lives in the report's sticky tab bar, beside the Theme button: render() puts it back after each redraw.
const pricingL = $('pricingTpl').content.firstElementChild.cloneNode(true);
const pricingSel = pricingL.querySelector('select');
pricingSel.value = pricing.mode;
pricingSel.addEventListener('change', async (e) => {
  const v = e.target.value;
  if (!PRICINGS.includes(v)) return;
  const prev = pricing.mode;
  pricing.mode = v;
  try { localStorage.setItem(PRICING_KEY, v); } catch (_) { /* storage unavailable */ }
  strategies.repriced(prev);
  // the report at the other method is already worked out: show it, with no new run; nothing at all when the
  // method stays the same (Auto and Model while the market is closed)
  if (!reports?.byPricing || pricedKey(reports) === reports.pricing) return;
  if (!reports.byPricing[pricedKey(reports)] && altPending) {    // right after an Ignore Apply: it's on its way
    const r = reports;
    await altPending;
    if (reports !== r || pricing.mode !== v) return;
  }
  applyResult(reports);
});
// The engine run's options for the header's Model: the Model, the Kalman filters, and at 3-factor and 5-factor the
// factor data (the published factors and the factor ETFs' bars, see factorData)
async function modelOpts() {
  const o = { model: model.mode, kf: kf.state };
  if (factorK() && lastCreds) {
    const f = await factorData.get(new Alpaca(lastCreds)).catch(() => null);
    if (f) o.factors = f;
  }
  return o;
}
// The header's Model (what the model values are built from: each contract's last trade, or the Kalman filters):
// the explorer and the report again, from what's already downloaded (the report needs a new engine run)
const modelL = $('modelTpl').content.firstElementChild.cloneNode(true);
const modelSel = modelL.querySelector('select');
modelSel.value = model.mode;
modelSel.addEventListener('change', async (e) => {
  const v = e.target.value;
  if (!MODELS.includes(v) || v === model.mode) return;
  model.mode = v;
  try { localStorage.setItem(MODEL_KEY, v); } catch (_) { /* storage unavailable */ }
  strategies.remodeled();
  backtest.remodeled();
  if (!lastBundle || refreshing) return;
  while (liveBusy) await new Promise((r) => setTimeout(r, 200));
  const b = lastBundle;
  try {
    const mod = await loadEngine();
    const benchmarks = benchList();
    const out = await runEngine(mod, bundleJson(b), JSON.stringify({ benchmarks, start: $('start').value || null, pricing: pricing.mode, ...(await modelOpts()), ignore: ignoreOpt() }));
    if (refreshing || lastBundle !== b || model.mode !== v) return;
    applyResult(out);
  } catch (err) {
    console.warn('Redraw for the new Model failed:', err);
  }
});
// The header's Feed (where every stock price and bar comes from, see Alpaca.stockBars): used from the next download
// on; the explorer's moving average and bands again at once
const feedL = $('feedTpl').content.firstElementChild.cloneNode(true);
const feedSel = feedL.querySelector('select');
feedSel.value = FEED.mode;
feedSel.addEventListener('change', (e) => {
  const v = e.target.value;
  if (!FEEDS.includes(v) || v === FEED.mode) return;
  FEED.mode = v;
  try { localStorage.setItem(FEED_KEY, v); } catch (_) { /* storage unavailable */ }
  strategies.refed();
  backtest.refed();
});
// charts the viewer switched to log scale (ids only), restored into every report
const LOG_STORE = 'alpaca-analyzer.logcharts';
function logCharts() {
  try { return (JSON.parse(localStorage.getItem(LOG_STORE) || '[]') || []).filter((x) => typeof x === 'string'); }
  catch (_) { return []; }
}

// ------------------------------------------------------------------------------- the report
// The engine's report is drawn straight into this page (#report): its markup goes in the box, its rules are
// scoped to the box, and its script runs on the box. A redraw replaces the box's content in one task, after
// taking the reader's view (scroll, readings, sorting, expanded groups, re-pricing edits) from the old one,
// so the page never flashes or loses its place.
window.AA_EMBED = true;              // the report's script must not start itself on this page's body
const host = {
  startTab: () => currentTab,
  onTab(id) {
    currentTab = id;
    strategies.shown(id);
    backtest.shown(id);
  },
  editOrder: (d) => openOrderDialog(d),
  // an order's Explore button on the Orders tab: open it in the strategy explorer to change it
  editInExplorer: (id) => strategies.edit(id),
  theme: (t) => setTheme(t),
  logIds: logCharts,
  log(id, on) {
    const ids = new Set(logCharts());
    if (on) ids.add(id); else ids.delete(id);
    try { localStorage.setItem(LOG_STORE, JSON.stringify([...ids])); } catch (_) { /* storage unavailable */ }
  },
};
const plotlyLoads = {};
function loadScript(src, integrity) {
  return plotlyLoads[src] ||= new Promise((res, rej) => {
    const s = document.createElement('script');
    s.src = src;
    if (integrity) s.integrity = integrity;
    s.crossOrigin = 'anonymous';
    s.onload = res;
    s.onerror = () => { delete plotlyLoads[src]; rej(new Error('Could not load the chart library')); };
    document.head.append(s);
  });
}
function styleEl(id) {
  let el = document.getElementById(id);
  if (!el) { el = document.createElement('style'); el.id = id; document.head.append(el); }
  return el;
}
const strategies = initStrategies(loadScript, {
  api: () => (lastCreds ? new Alpaca(lastCreds) : null),
  data: DATA,
  positions: () => lastPositions.filter((p) => !isIgnored(p.symbol)),
  place: (order, ref) => openOrderDialog({ id: 'strat', order, ref }, true),
  orders: () => lastOrders.filter((o) => !orderIgnored(o)),
  // the option contracts held, by the order that opened them (the engine's lots), for the open positions list
  openGroups: () => reports?.open_groups || [],
  // the compiled engine, for the explorer's Kalman filters
  engine: () => loadEngine(),
  // the explorer's symbol, streamed after the report's (stream.js)
  want: (w) => stream.want('explorer', w),
  // an open order changed in the explorer: a new limit only -> the usual change popup (replaced in place);
  // other legs or quantity -> cancel it and place the new order, putting the original back if that fails
  edit: (id, ref) => openOrderDialog({ id, ref }),
  swap: (id, order, ref) => openOrderDialog({ id: 'swap', swapId: id, order, ref }),
  // close option legs (symbol, signed qty) of a position: the open order that already closes exactly them,
  // or a new closing order, like the report's close buttons; basis/value in dollars
  close: (legs, basis, value, label, extra) => openOrderDialog(closeTarget(legs, basis, value, label, extra)),
  // one order closing a position and opening its replacement
  roll: (order, ref) => openOrderDialog({ id: 'roll', order, ref }, true),
  // a screener list started (true) or finished (false) loading: the tab bar's spinner turns while any is
  busy: (on) => { screening = Math.max(0, screening + (on ? 1 : -1)); spin(); },
});
// The Backtesting tab: its replays run in workers of their own (engine-worker.js), one for each of the machine's cores
// but one, so a long replay is spread over them and never holds up the report's live rebuilds; on the page itself if
// workers can't start. Each call goes to the first idle worker, in the order made (a score, which draws the charts, ahead of the queued forecasts); `stale()`, when given, is asked
// as a queued call is about to start, so the calls of a replay already left behind are dropped.
const BT_WORKERS = Math.max(1, (navigator.hardwareConcurrency || 2) - 1);
let btPool = null, btSeq = 0;
const btQueue = [];
function btNext() {
  for (const w of btPool) {
    if (w.busy || w.dead) continue;
    let job;
    while ((job = btQueue.shift()) && job.stale?.()) job.reject(new Error('stale'));
    if (!job) return;
    w.busy = job;
    w.worker.postMessage({ id: job.id, mod: job.mod, backtest: job.which, reqJson: job.reqJson });
  }
}
async function backtestCall(which, req, stale) {
  const mod = await loadEngine();
  if (btPool === null) {
    btPool = [];
    for (let i = 0; i < BT_WORKERS; i++) {
      let worker;
      try { worker = new Worker(new URL('./engine-worker.js', import.meta.url)); } catch (_) { break; }
      const w = { worker, busy: null, dead: false };
      worker.onmessage = ({ data }) => { const j = w.busy; w.busy = null; if (j && j.id === data.id) { if (data.error) j.reject(new Error(data.error)); else j.resolve(data.out); } btNext(); };
      worker.onerror = (e) => {
        w.dead = true; worker.terminate();
        if (w.busy) { w.busy.reject(new Error('The backtest stopped: ' + (e.message || 'worker error'))); w.busy = null; }
        if (btPool.every((x) => x.dead)) for (const j of btQueue.splice(0)) j.reject(new Error('The backtest stopped: ' + (e.message || 'worker error')));
        else btNext();
      };
      btPool.push(w);
    }
  }
  const reqJson = JSON.stringify(req);
  if (btPool.some((w) => !w.dead)) {
    return new Promise((resolve, reject) => { const job = { id: ++btSeq, mod, which, reqJson, stale, resolve, reject }; if (which === 1) btQueue.unshift(job); else btQueue.push(job); btNext(); });
  }
  const x = (await WebAssembly.instantiate(mod, {})).exports;
  const b = new TextEncoder().encode(reqJson);
  const p = x.aa_alloc(b.length);
  new Uint8Array(x.memory.buffer, p, b.length).set(b);
  x.aa_backtest(which, p, b.length);
  const out = JSON.parse(new TextDecoder().decode(new Uint8Array(x.memory.buffer, x.aa_out_ptr(), x.aa_out_len())));
  if (out.error) throw new Error(out.error);
  return out;
}
const backtest = initBacktest({
  api: () => (lastCreds ? new Alpaca(lastCreds) : null),
  engine: () => loadEngine(),
  call: backtestCall,
  workers: BT_WORKERS,
  explorer: strategies,
  // every symbol in the trade history (option contracts as their underlyings), less the ignored ones
  traded: () => [...new Set((lastBundle?.activities || []).filter((a) => a.symbol).map((a) => undOf(a.symbol)))].filter((s) => !isIgnored(s)),
});
function closeTarget(legs, basis, value, label, extra = {}) {
  const sz = (o, l) => (l.side === 'sell' ? -1 : 1) * (o.legs?.length ? (+l.ratio_qty || 1) * +o.qty : +o.qty);
  const exact = lastOrders.find((o) => o.type === 'limit' && o.limit_price != null && (o.legs?.length ? o.legs : [o]).length === legs.length &&
    (o.legs?.length ? o.legs : [o]).every((l) => legs.some((x) => x.symbol === l.symbol && Math.abs(sz(o, l) + x.qty) < 1e-9)));
  const ref = { basis, label, ...extra };
  if (Number.isFinite(value)) ref.target = value - basis;
  if (exact) return { id: exact.id, ref: { ...ref, scale: +exact.qty * 100 } };
  const g = legs.reduce((a, x) => { let b = Math.round(Math.abs(x.qty)); while (b) [a, b] = [b, a % b]; return a; }, 0) || 1;
  ref.scale = g * 100;
  ref.new = { qty: g, legs: legs.map((x) => ({ symbol: x.symbol, side: x.qty > 0 ? 'sell' : 'buy',
    position_intent: x.qty > 0 ? 'sell_to_close' : 'buy_to_close', ratio_qty: Math.round(Math.abs(x.qty) / g) })) };
  return { id: 'new:0', ref };
}
let renderSeq = 0;
// The report at the other Pricing, parsed ahead while the page is idle, so switching to it doesn't wait for that
let preparsed = null;     // { html, doc }
function preparseAlt() {
  const k = reports?.byPricing && (reports.pricing === 'model' ? 'mid' : 'model');
  const html = k && reports.byPricing[k]?.full;
  if (!html || preparsed?.html === html) return;
  const idle = window.requestIdleCallback || ((f) => setTimeout(f, 200));
  idle(() => { if (reports?.byPricing?.[k]?.full === html) preparsed = { html, doc: new DOMParser().parseFromString(html, 'text/html') }; });
}
async function render(html) {
  const seq = ++renderSeq;
  const doc = preparsed?.html === html ? preparsed.doc : new DOMParser().parseFromString(html, 'text/html');
  if (preparsed?.html === html) preparsed = null;   // its nodes move into the page
  const lib = doc.querySelector('script[src]');
  if (lib) await loadScript(lib.getAttribute('src'), lib.getAttribute('integrity')).catch((e) => console.error(e));
  if (seq !== renderSeq) return;                    // a newer report arrived meanwhile
  const code = doc.getElementById('aa-script')?.textContent || '';
  const tokens = doc.getElementById('aa-tokens')?.textContent || '';
  const css = '@scope (#report) {\n' + (doc.getElementById('aa-css')?.textContent || '') + '\n}';
  doc.querySelectorAll('script:not([type="application/json"])').forEach((x) => x.remove());
  // from here on synchronous: nothing is painted between taking the old report down and drawing the new one
  const box = $('report');
  const state = rep ? rep.captureState() : (resumeY > 0 ? { y: resumeY } : null);
  resumeY = 0;
  if (rep) { rep.destroy(); rep = null; }
  if (styleEl('report-tokens').textContent !== tokens) styleEl('report-tokens').textContent = tokens;
  if (styleEl('report-css').textContent !== css) styleEl('report-css').textContent = css;
  box.className = '';
  box.replaceChildren(...doc.body.childNodes);
  box.querySelector('nav #theme')?.before(spinL, ...(currentView === 'full' ? [pricingL, modelL, feedL] : []));   // the spinner, then the header's Pricing, Model and Feed (app only)
  if (currentView === 'full') { strategies.mount(box); backtest.mount(box); }   // the strategy explorer and backtesting tabs (app only, use the account)
  const s = document.createElement('script');      // defines aaReport()
  s.textContent = code;
  document.head.append(s);
  s.remove();
  if (typeof window.aaReport !== 'function') return;
  rep = window.aaReport(box, host);
  mountQr(box);
  tpMark();
  if (state) {
    try { rep.applyState(state); } catch (e) { console.error(e); }
    // again once lazily drawn charts have their size
    if (state.y > 0) for (const t of [300, 900]) setTimeout(() => { if (Math.abs(scrollY - state.y) > 2 && scrollY < 5) scrollTo(0, state.y); }, t);
  }
}

// ------------------------------------------------------------------------------ sign-in QR
// A card at the bottom of Overview (in the app only, never in a downloaded file) with a QR code that opens this
// page on another device. In the full report it carries the keys this tab holds, after the '#', which a browser
// never sends to the server; the page that opens takes them out of its address and history at once, and the code
// stays hidden until the reader asks for it. In the shareable view it carries only the page's address.
let qrShown = false;      // the full report's code was revealed in this tab (kept across refreshes)
const QR_KEYS = /^#k=/;
function mountQr(box) {
  const sec = box.querySelector('section#overview');
  if (!sec) return;
  const base = location.origin + location.pathname;
  const priv = currentView === 'full' && lastCreds;
  const fig = document.createElement('figure');
  fig.className = 'card' + (priv ? ' qr-private' : '');
  const h = document.createElement('h3');
  h.textContent = 'Open on another device';
  const sub = document.createElement('p');
  sub.className = 'sub';
  const wrap = document.createElement('div');
  wrap.className = 'qr';
  fig.append(h, sub, wrap);
  if (!priv) {
    sub.textContent = 'Scan to open this page; it carries no keys, so the other device starts at the sign-in form.';
    wrap.append(qrSvg(base));
  } else {
    sub.innerHTML = '<b>Private.</b> This code signs in with your API keys: anyone who scans or photographs it can trade on your account.';
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'scalebtn';                    // the charts' Log toggle, at the card's top right
    btn.title = 'Show or hide the code that signs in with your keys';
    const draw = () => {
      wrap.replaceChildren();
      if (qrShown) {
        const q = new URLSearchParams({ k: lastCreds.key, s: lastCreds.secret, e: lastCreds.env === 'paper' ? 'paper' : 'live' });
        wrap.append(qrSvg(base + '#' + q.toString()));
      }
      btn.textContent = qrShown ? 'Hide QR code' : 'Show QR code';
      btn.setAttribute('aria-pressed', String(qrShown));
    };
    btn.addEventListener('click', () => { qrShown = !qrShown; draw(); });
    fig.prepend(btn);
    draw();
  }
  sec.append(fig);
}
// Opened from the full report's code: the address loses the keys after the '#' before anything else runs, and
// they're sealed on this device (``sealScanned``) and the report opens; on a device that already has keys saved,
// they only fill the form, and the reader picks Remember and presses Analyze.
function qrKeys() {
  if (!QR_KEYS.test(location.hash)) return null;
  const q = new URLSearchParams(location.hash.slice(1));
  history.replaceState(history.state, '', location.pathname + location.search);
  const key = (q.get('k') || '').trim(), secret = (q.get('s') || '').trim();
  return key && secret ? { key, secret, env: q.get('e') === 'paper' ? 'paper' : 'live' } : null;
}
const scanned = qrKeys();
// Keys from the code are kept on this device the way "Keep unlocked" keeps them, with no passphrase: sealed under
// the non-extractable device key, so the page opens straight into the report (a phone's browser reloads it after a
// link opens another app) until Lock, Forget, or 30 days without a visit. The saved record holds no keys.
async function sealScanned(creds) {
  if (await hasCache(creds)) { try { await idbDo('readwrite', (st) => st.delete(UNLOCK_ID)); } catch (_) { /* IndexedDB unavailable */ } }
  else await lockDevice();
  if (await keepUnlocked(creds)) {
    try { localStorage.setItem(STORE_KEY, JSON.stringify({ v: 1, enc: true, sealed: true, env: creds.env })); } catch (_) { /* storage unavailable */ }
    $('lock').hidden = false;
  }
  run(creds);
}

// ------------------------------------------------------------------------------ wiring
$('origin').textContent = location.origin;
$('remember').addEventListener('change', (e) => {
  $('passrow').hidden = !e.target.checked;
  $('keeprow').hidden = !e.target.checked || !$('pass').value;
});
$('pass').addEventListener('input', () => { $('keeprow').hidden = !$('remember').checked || !$('pass').value; });

$('form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const creds = { key: $('key').value.trim(), secret: $('secret').value.trim(),
    env: document.querySelector('input[name=env]:checked').value };
  const pass = $('pass').value;
  // new keys replace any previous unlock and saved history; the keys whose history is saved here (saved keys that
  // prefill the form, or the same ones typed again) keep it, so it isn't all downloaded again
  if (await hasCache(creds)) { try { await idbDo('readwrite', (st) => st.delete(UNLOCK_ID)); } catch (_) { /* IndexedDB unavailable */ } }
  else await lockDevice();
  if ($('remember').checked) {
    const ok = await saveCreds(creds, pass);
    if (!ok) alert('This browser blocked local storage, so the keys were not saved.');
    if (ok && pass && $('keep').checked && await keepUnlocked(creds)) $('lock').hidden = false;
  } else {
    try { localStorage.removeItem(STORE_KEY); } catch (_) { /* storage unavailable */ }
  }
  $('pass').value = '';
  run(creds);
});

$('unlockForm').addEventListener('submit', async (e) => {
  e.preventDefault();
  try {
    const creds = await decryptRecord(loadRecord(), $('unlockPass').value);
    $('unlockPass').value = '';
    if ($('unlockKeep').checked && await keepUnlocked(creds)) $('lock').hidden = false;
    run(creds);
  } catch (err) {
    $('unlockErr').textContent = 'Wrong passphrase.';
    $('unlockErr').hidden = false;
  }
});

$('forget').addEventListener('click', forget);
$('unlockForget').addEventListener('click', forget);
$('viewFull').addEventListener('click', () => show('full'));
$('viewShare').addEventListener('click', () => show('share'));
$('dlFull').addEventListener('click', () => download('full'));

// ------------------------------------------------------------------------------- ignore
// The Ignore popup: symbols and fills the reader leaves out of every tab, as if they never happened. A "fill" is any
// activity that changes a position (order fills, and the assignments, exercises, expirations and share deliveries
// they bring). Saved in this browser as {symbols: [...], fills: [{key, label}]} (a fill's key is its activity id);
// the engine takes them out of the account data (``analysis::Ignore``), and the explorer's positions and orders
// leave out the ignored symbols.
function ignoreList() {
  try {
    const v = JSON.parse(localStorage.getItem(IGNORE_KEY) || '{}');
    const arr = (x) => (Array.isArray(x) ? x : []);
    return { symbols: arr(v.symbols), fills: arr(v.fills) };
  } catch (_) { return { symbols: [], fills: [] }; }
}
let ignLabels = {};       // key -> label of every fill listed in the popup, saved with the ticked ones
let ignFillRows = {};     // fill key -> its activity, for the net-position warning
// Only the fills whose label has every word typed in Search, and that fall within From and To
function ignFilter() {
  const words = $('ignQ').value.toLowerCase().split(/\s+/).filter(Boolean);
  const from = $('ignFrom').value, to = $('ignTo').value;
  for (const l of $('ignFills').children) {
    const text = l.textContent.toLowerCase();
    const days = (text.match(/\d{4}-\d{2}-\d{2}/g) || []).sort();
    const d0 = days[0], d1 = days[days.length - 1];
    l.hidden = !(words.every((w) => text.includes(w)) && (!from || !d1 || d1 >= from) && (!to || !d0 || d0 <= to));
  }
}
// The activities that change a position, and by how much (an order fill by its side, the others by their signed qty)
const POS_TYPES = ['FILL', 'OPASN', 'OPEXC', 'OPEXP', 'OPTRD', 'OPCA', 'SPLIT', 'SPIN', 'MA', 'NC', 'REORG', 'JNLS', 'ACATS'];
const fillQty = (a) => (a.activity_type === 'FILL' ? Math.abs(Number(a.qty) || 0) * (String(a.side).startsWith('sell') ? -1 : 1) : Number(a.qty) || 0);
// Ticked fills that change what's held: a loud warning naming each symbol, with its net position before and after
function ignWarn() {
  const gone = new Set([...$('ignSyms').querySelectorAll('input:checked')].map((cb) => cb.dataset.k));
  const delta = {};
  for (const cb of $('ignFills').querySelectorAll('input:checked')) {
    const a = ignFillRows[cb.dataset.k];
    if (!a || gone.has(undOf(a.symbol))) continue;
    delta[a.symbol] = (delta[a.symbol] || 0) + fillQty(a);
  }
  const held = {};
  for (const p of lastBundle?.positions || []) held[p.symbol] = (held[p.symbol] || 0) + (Number(p.qty) || 0);
  const unit = (sym, v) => {
    const n = +v.toFixed(4), one = Math.abs(n) === 1;
    return `${n} ${undOf(sym) !== sym ? (one ? 'contract' : 'contracts') : (one ? 'share' : 'shares')}`;
  };
  const off = Object.entries(delta).filter(([, d]) => Math.abs(d) > 1e-9).sort(([a], [b]) => a.localeCompare(b))
    .map(([sym, d]) => `${sym}: ${unit(sym, held[sym] || 0)} before, ${unit(sym, (held[sym] || 0) - d)} after`);
  $('ignWarn').textContent = off.length ? `⚠ The ticked fills change your net position, so it won't match your account. ${off.join('; ')}.` : '';
  $('ignWarn').hidden = !off.length;
}
$('ignoreBtn').addEventListener('click', () => {
  if (!lastBundle) return;
  const ig = ignoreList();
  const box = (key, label, on) => {
    const l = document.createElement('label');
    l.className = 'check';
    const cb = document.createElement('input');
    cb.type = 'checkbox'; cb.checked = on; cb.dataset.k = key;
    l.append(cb, ' ' + label);
    return l;
  };
  const syms = new Set(ig.symbols);
  for (const a of lastBundle.activities || []) if (a.symbol) syms.add(undOf(a.symbol));
  for (const p of lastBundle.positions || []) if (p.symbol) syms.add(undOf(p.symbol));
  $('ignSyms').replaceChildren(...[...syms].sort().map((x) => box(x, x, ig.symbols.includes(x))));
  const day = (t) => String(t || '').slice(0, 10);
  // every activity that changed a position, newest first, with the ignored ones at the top, ticked
  const acts = (lastBundle.activities || []).filter((a) => POS_TYPES.includes(a.activity_type) && a.id && a.symbol && fillQty(a));
  ignFillRows = Object.fromEntries(acts.map((a) => [a.id, a]));
  const when = (a) => String(a.transaction_time || a.date || '');
  const label = (a) => {
    if (a.activity_type === 'FILL') return `${day(when(a))} ${a.symbol} ${a.side} ${+a.qty} @ $${+a.price}`;
    const q = fillQty(a), px = Number(a.price) || 0;
    return `${day(when(a))} ${a.symbol} ${a.description || a.activity_type} ${q > 0 ? '+' : ''}${+q}${px ? ` @ $${px}` : ''}`;
  };
  const fills = acts.map((a) => ({ key: a.id, t: when(a), label: label(a) }))
    .sort((x, y) => (x.t < y.t ? 1 : x.t > y.t ? -1 : 0));
  const off = new Set(ig.fills.map((f) => f.key));
  const listed = new Set(fills.map((f) => f.key));
  $('ignFills').replaceChildren(...ig.fills.filter((f) => !listed.has(f.key)).map((f) => box(f.key, f.label, true)),
    ...fills.filter((f) => off.has(f.key)).map((f) => box(f.key, f.label, true)),
    ...fills.filter((f) => !off.has(f.key)).map((f) => box(f.key, f.label, false)));
  ignLabels = Object.fromEntries([...ig.fills, ...fills].map((t) => [t.key, t.label]));
  ignFilter();
  ignWarn();
  $('ignDlg').showModal();
});
for (const id of ['ignQ', 'ignFrom', 'ignTo']) $(id).addEventListener('input', ignFilter);
$('ignSyms').addEventListener('change', ignWarn);
$('ignFills').addEventListener('change', ignWarn);
$('ignCancel').addEventListener('click', () => $('ignDlg').close());
$('ignGo').addEventListener('click', async () => {
  const on = (id) => [...$(id).querySelectorAll('input:checked')].map((cb) => cb.dataset.k);
  const lab = (key) => ({ key, label: ignLabels[key] || key });
  const next = { symbols: on('ignSyms'), fills: on('ignFills').map(lab) };
  $('ignDlg').close();
  const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
  if (same(next, ignoreList())) return;
  try { localStorage.setItem(IGNORE_KEY, JSON.stringify(next)); } catch (_) { /* storage unavailable */ }
  if (!lastBundle || refreshing) return;
  applying = true;
  spin();
  try {
    while (liveBusy) await new Promise((r) => setTimeout(r, 200));
    const b = lastBundle;
    const mod = await loadEngine();
    const benchmarks = benchList();
    const opts = { benchmarks, start: $('start').value || null, pricing: pricing.mode, ...(await modelOpts()), ignore: ignoreOpt() };
    // the report at the Pricing shown, alone, so it's up as soon as possible
    const out = await runEngine(mod, bundleJson(b), JSON.stringify({ ...opts, only: true }));
    if (refreshing || lastBundle !== b) return;
    out.byPricing = { [out.pricing]: { full: out.full, summary: out.summary } };
    applyResult(out);
    // then the one at the other Pricing, for switching to: the engine kept the analysis, so it only draws the reports
    altPending = runEngine(mod, bundleJson(b), JSON.stringify(opts)).then((o) => {
      if (reports !== out || !o?.alt) return;
      out.byPricing[o.alt.pricing] = { full: o.alt.full, summary: o.alt.summary };
      preparseAlt();
    }).catch((err) => console.warn('The other Pricing after Ignore failed:', err)).finally(() => { altPending = null; });
  } catch (err) {
    console.warn('Redraw after Ignore failed:', err);
  } finally {
    applying = false;
    spin();
  }
});
$('dlShare').addEventListener('click', () => download('share'));
$('again').addEventListener('click', () => location.reload());
$('refresh').addEventListener('click', () => refresh());
$('refreshAll').addEventListener('click', () => refresh(true));
$('lock').addEventListener('click', async () => {
  await lockDevice();
  $('lock').hidden = true;
  $('refreshStatus').classList.remove('err');
  $('refreshStatus').textContent = '· Locked: the passphrase will be needed next time.';
});

// Saved keys: plain ones prefill the form; encrypted ones open straight into the report while the
// device is kept unlocked, and otherwise ask for the passphrase.
const rec = loadRecord();
if (scanned) {
  keysTyped = true;                                 // an update reload would lose them
  $('key').value = scanned.key;
  $('secret').value = scanned.secret;
  const env = document.querySelector(`input[name=env][value=${scanned.env}]`);
  if (env) env.checked = true;
  $('remember').checked = false;
  // keys already saved here would be replaced: leave that choice to the reader
  if (rec) $('savedNote').textContent = 'Keys from the QR code. Press Analyze my account; tick Remember to replace the keys saved on this device.';
  else sealScanned(scanned);
} else if (rec && rec.enc) {
  $('login').hidden = true;
  deviceUnlock().then((creds) => {
    if (creds) {
      $('lock').hidden = false;
      run(creds);
    } else if (rec.sealed) {                        // sealed from a QR code, with no passphrase: locked or expired
      try { localStorage.removeItem(STORE_KEY); } catch (_) { /* storage unavailable */ }
      $('login').hidden = false;
      $('savedNote').textContent = 'The keys from the QR code were locked or expired on this device: scan the code again, or enter them.';
    } else {
      $('unlock').hidden = false;
      $('unlockPass').focus();
    }
  });
} else if (rec) {
  $('key').value = rec.key || '';
  $('secret').value = rec.secret || '';
  const env = document.querySelector(`input[name=env][value=${rec.env === 'paper' ? 'paper' : 'live'}]`);
  if (env) env.checked = true;
  $('remember').checked = true;
  $('forget').hidden = false;
  $('savedNote').textContent = 'Using keys saved on this device (unencrypted).';
}
// Fetch the engine while the user fills in the form.
if ('requestIdleCallback' in window) requestIdleCallback(() => loadEngine().catch(() => { engineReady = null; }));

// ------------------------------------------------------------------------- change an order's limit price
// Opened from a limit price in the report. The report only names the order and passes reference prices to
// show; everything that is sent (which order, its legs and quantity, the old price) comes from the order as
// Alpaca returned it. Nothing is sent before the second, explicit confirmation.
const NOT_REPLACEABLE = { accepted: 'accepted (queued, not yet at the exchange)', pending_new: 'pending new',
  pending_cancel: 'being cancelled', pending_replace: 'already being changed' };
let ordCur = null;
const money2 = (v) => '$' + Math.abs(v).toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits: Math.abs(v) < 1 ? 4 : 2 });
const dc = (v, mleg) => (mleg ? `${money2(v)} ${v < 0 ? 'credit' : v > 0 ? 'debit' : 'even'}` : money2(v));
function legText(o) {
  const legs = o.legs?.length ? o.legs : [o];
  return legs.map((l) => {
    const m = OCC.exec(l.symbol || '');
    const what = m ? `${m[2].slice(2, 4)}/${m[2].slice(4, 6)} ${+m[4] / 1000}${m[3]}` : l.symbol;
    const q = +(l.ratio_qty || 1);
    return `${l.side === 'sell' ? 'sell' : 'buy'} ${q !== 1 ? q + '× ' : ''}${what}`;
  }).join(', ');
}
// A new order closing an open option position, from the report's "All option strategies" P&L. Every leg
// must close (part of) a position Alpaca lists, so the report can't ask for anything else.
function closingOrderFrom(n) {
  if (!n || typeof n !== 'object' || !Array.isArray(n.legs) || !n.legs.length || n.legs.length > 4) return null;
  const qty = n.qty;
  if (!Number.isInteger(qty) || qty < 1 || qty > 10000) return null;
  const legs = [];
  for (const l of n.legs) {
    if (!l || typeof l.symbol !== 'string' || !Number.isInteger(l.ratio_qty) || l.ratio_qty < 1) return null;
    if (!OCC.test(l.symbol) && (n.legs.length > 1 || !/^[A-Z][A-Z0-9.]{0,9}$/.test(l.symbol))) return null;   // stock: alone
    const p = lastPositions.find((x) => x.symbol === l.symbol);
    const pq = p ? +p.qty : 0;
    const side = pq > 0 ? 'sell' : 'buy';
    if (!p || l.side !== side || l.ratio_qty * qty > Math.abs(pq) + 1e-9) return null;
    legs.push({ symbol: l.symbol, side, position_intent: side === 'sell' ? 'sell_to_close' : 'buy_to_close', ratio_qty: String(l.ratio_qty) });
  }
  // closing orders default to GTC (a DAY one expires at the close and leaves the position without one)
  const base = { id: null, synthetic: true, type: 'limit', time_in_force: 'gtc', limit_price: '0', status: 'new', qty: String(qty) };
  return legs.length > 1 ? { ...base, order_class: 'mleg', legs }
    : { ...base, order_class: 'simple', symbol: legs[0].symbol, side: legs[0].side, position_intent: legs[0].position_intent, qty: String(qty * +legs[0].ratio_qty) };
}
// A new opening order from the strategy explorer: 1-4 option legs, each a listed contract it picked from
// Alpaca's contract list, opened (buy_to_open / sell_to_open) at a ratio; the quantity is fixed.
function openingOrderFrom(n) {
  if (!n || typeof n !== 'object') return null;
  const qty = Number(n.qty);
  if (!Number.isInteger(qty) || qty < 1 || qty > 10000) return null;
  const leg = (l) => l && OCC.test(l.symbol || '') && (l.side === 'buy' || l.side === 'sell') &&
    l.position_intent === (l.side === 'buy' ? 'buy_to_open' : 'sell_to_open');
  const base = { id: null, synthetic: true, opening: true, type: 'limit', time_in_force: 'day', limit_price: '0', status: 'new', qty: String(qty) };
  if (n.order_class === 'simple') {
    if (!leg(n)) return null;
    return { ...base, order_class: 'simple', symbol: n.symbol, side: n.side, position_intent: n.position_intent };
  }
  if (n.order_class !== 'mleg' || !Array.isArray(n.legs) || n.legs.length < 2 || n.legs.length > 4) return null;
  const legs = [];
  for (const l of n.legs) {
    const r = Number(l?.ratio_qty);
    if (!leg(l) || !Number.isInteger(r) || r < 1 || r > 100) return null;
    legs.push({ symbol: l.symbol, side: l.side, position_intent: l.position_intent, ratio_qty: String(r) });
  }
  if (new Set(legs.map((l) => l.symbol)).size !== legs.length) return null;
  return { ...base, order_class: 'mleg', legs };
}
// A roll from the strategy explorer: 2-4 option legs in one order, closing legs that close (part of) a
// position Alpaca lists, and opening legs; every contract once.
function rollOrderFrom(n) {
  if (!n || typeof n !== 'object' || n.order_class !== 'mleg' || !Array.isArray(n.legs) || n.legs.length < 2 || n.legs.length > 4) return null;
  const qty = Number(n.qty);
  if (!Number.isInteger(qty) || qty < 1 || qty > 10000) return null;
  const legs = [];
  let closes = 0;
  for (const l of n.legs) {
    const r = Number(l?.ratio_qty);
    if (!l || !OCC.test(l.symbol || '') || !(l.side === 'buy' || l.side === 'sell') || !Number.isInteger(r) || r < 1 || r > 1000) return null;
    const closing = /_to_close$/.test(l.position_intent || '');
    if (l.position_intent !== `${l.side}_to_${closing ? 'close' : 'open'}`) return null;
    if (closing) {
      const p = lastPositions.find((x) => x.symbol === l.symbol), pq = p ? +p.qty : 0;
      if (!p || l.side !== (pq > 0 ? 'sell' : 'buy') || r * qty > Math.abs(pq) + 1e-9) return null;
      closes++;
    }
    legs.push({ symbol: l.symbol, side: l.side, position_intent: l.position_intent, ratio_qty: String(r) });
  }
  if (!closes || new Set(legs.map((l) => l.symbol)).size !== legs.length) return null;
  return { id: null, synthetic: true, opening: true, roll: true, type: 'limit', time_in_force: 'gtc', limit_price: '0', status: 'new', qty: String(qty), order_class: 'mleg', legs };
}
// A new limit buy of a stock (from the reinvestment plan); the quantity stays editable in the popup.
function buyOrderFrom(d) {
  const b = d.ref?.buy;
  const sym = d.id.slice(4);
  if (!b || b.symbol !== sym || !/^[A-Z][A-Z0-9.]{0,9}$/.test(sym)) return null;
  const qty = Math.round(Number(b.qty));
  if (!Number.isInteger(qty) || qty < 1 || qty > 100000) return null;
  return { id: null, synthetic: true, buyNew: true, order_class: 'simple', symbol: sym, side: 'buy', position_intent: 'buy_to_open',
    type: 'limit', time_in_force: 'gtc', limit_price: '0', status: 'new', qty: String(qty) };
}
// An order's opening option legs at DTE0 (expiring at today's close: red) or DTE1 (the next trading
// session's: brown), counted as the DTE badges are: the warning the order popup shows, or null.
function expWarning(o) {
  let worst = null;
  for (const l of (o.legs?.length ? o.legs : [o])) {
    if (!(/_to_open$/.test(l.position_intent || '') || (!l.position_intent && o.opening))) continue;
    const m = OCC.exec(l.symbol || '');
    if (!m) continue;
    const exp = `20${m[2].slice(0, 2)}-${m[2].slice(2, 4)}-${m[2].slice(4, 6)}`;
    const n = sessionsTo(exp);
    if (n === null || n > 1 || (worst && worst.n < n)) continue;
    const what = `${m[2].slice(2, 4)}/${m[2].slice(4, 6)} ${+m[4] / 1000}${m[3]}`;
    worst = worst && worst.n === n ? { ...worst, what: [...worst.what, what] } : { n, exp, what: [what] };
  }
  if (!worst) return null;
  const today = expDays()?.today;
  const tomorrow = today && new Date(Date.parse(today + 'T12:00:00Z') + 864e5).toISOString().slice(0, 10) === worst.exp;
  const when = worst.n === 0 ? 'today' : tomorrow ? 'tomorrow' : new Date(worst.exp + 'T12:00:00Z').toLocaleDateString('en-US', { weekday: 'long', timeZone: 'UTC' });
  const many = worst.what.length > 1;
  return { cls: worst.n === 0 ? 'today' : 'next', text: `⚠ DTE${worst.n}: this order opens ${worst.what.join(', ')}, which expire${many ? '' : 's'} at ${worst.n === 0 ? "today's close" : `the close ${when} (the next trading session)`}.` };
}
// What an order requires under Reg T at the close of the session it fills in, if it fills at net limit `lim`
// (debit positive): bought option legs that open positions in full (long options have no loan value), at the
// price each would fill at, and a stock buy at the limit × the initial margin rate (50%, or all of it when the
// stock isn't marginable). As in the engine (fullypaid::leg_fill_prices): a single leg fills at the limit; in a
// multi-leg order each leg starts at its quote mid and the gap to the limit is shared out in proportion to each
// leg's half bid/ask spread.
const longLegs = (o) => (o.legs?.length ? o.legs : [o]).filter((l) => l.side === 'buy' && OCC.test(l.symbol || '')
  && (/_to_open$/.test(l.position_intent || '') || (!l.position_intent && (o.opening || o.roll || !o.synthetic))));
function legFillPrices(legs, lim) {      // legs: [{ r: signed ratio, b, a }]
  if (legs.length === 1) return [Math.abs(lim) / Math.abs(legs[0].r)];
  if (legs.some((l) => !(l.a > 0 && l.b > 0 && l.a >= l.b))) return legs.map(() => null);
  const netMid = legs.reduce((t, l) => t + l.r * (l.a + l.b) / 2, 0);
  const h = legs.reduce((t, l) => t + Math.abs(l.r) * (l.a - l.b) / 2, 0);
  const gap = lim - netMid, n = legs.reduce((t, l) => t + Math.abs(l.r), 0);
  return legs.map((l) => Math.max(0, (l.a + l.b) / 2 + Math.sign(l.r) * (h > 1e-9 ? gap * (l.a - l.b) / 2 / h : gap / n)));
}
function orderNeed(o, lim, extra = {}) {
  const snaps = { ...(lastBundle?.option_snapshots || {}), ...extra };
  const all = o.legs?.length ? o.legs : [o];
  if (all.some((l) => OCC.test(l.symbol || ''))) {
    const legs = all.map((l) => { const q = snaps[l.symbol]?.latestQuote || {}; return { r: (+(l.ratio_qty || 1)) * (l.side === 'buy' ? 1 : -1), b: +q.bp, a: +q.ap }; });
    const px = legFillPrices(legs, lim);
    const long = new Set(longLegs(o));
    return all.reduce((t, l, i) => t + (long.has(l) && px[i] !== null ? (+o.qty || 0) * (+(l.ratio_qty || 1)) * px[i] * 100 : 0), 0);
  }
  if (o.side === 'buy' && !/_to_close$/.test(o.position_intent || '')) {
    const p = (lastBundle?.positions || []).find((x) => x.symbol === o.symbol);
    const rate = p?.asset_marginable === false ? 1 : 0.5;
    const short = p && +p.qty < 0 ? -p.qty : 0;
    return Math.max(0, (+o.qty || 0) - short) * Math.abs(lim) * rate;
  }
  return 0;
}
// A new order that would take what the session's purchases require at the close (due so far today, plus open
// orders, plus this order) past the Special Memorandum Account (SMA) Alpaca reported at the last close: a Reg T call at the close.
function regtWarning(c, extra) {
  const fp = reports?.fully_paid, sma = Number(lastBundle?.account?.sma);
  if (!fp || !Number.isFinite(sma)) return null;
  const lim = newLimit();
  if (lim === null) return null;
  const qty = c.qtyEdit ? Number($('ordQty').value) || c.qty : c.qty;
  const add = (c.place || c.swap ? orderNeed({ ...c.order, qty }, lim, extra) : 0) - (c.swap ? orderNeed(c.swap, swapLim(c.swap), extra) : 0);
  if (!(add > 0)) return null;
  // after today's close the order can only fill in the next session, where today's purchases no longer count
  const due = lastBundle?.clock?.is_open === false && nyMinOf(Date.now()) >= REGULAR_CLOSE ? 0 : fp.due_today;
  const total = due + fp.open_need + add;
  if (total <= sma) return null;
  return `⚠ REG T CALL: this order needs ${money2(add)} at the close. With ${money2(due)} already due from today's purchases and ${money2(fp.open_need)} for your other open orders, ` +
    `that is ${money2(total)}, which is ${money2(total - sma)} more than the ${money2(sma)} in your Special Memorandum Account (SMA), the Reg T excess Alpaca reported at the last close that can cover new purchases. ` +
    'If all of it fills this session, expect a Reg T call at the close.';
}
// shown when the popup opens; legs with no quote in the report (e.g. a cancelled order's) are fetched first
async function showRegt(c) {
  $('ordRegT').hidden = true;
  if (!c || !(c.place || c.swap)) return;
  const have = lastBundle?.option_snapshots || {};
  const optLegs = (o) => (o.legs?.length ? o.legs : [o]).filter((l) => OCC.test(l.symbol || ''));
  const missing = [...new Set([...optLegs(c.order), ...(c.swap ? optLegs(c.swap) : [])].map((l) => l.symbol).filter((s) => !have[s]))];
  let extra = {};
  if (missing.length && lastCreds) {
    try { extra = await new Alpaca(lastCreds).optionSnapshots(missing); } catch (_) { extra = {}; }
  }
  if (ordCur !== c) return;
  c.regtExtra = extra;
  const w = regtWarning(c, extra);
  $('ordRegT').hidden = !w;
  $('ordRegT').textContent = w || '';
}
// Open limit orders (stock, option or multi-leg) that close any shares or contract new closing order `o` closes
function closingConflicts(o) {
  const mine = o.legs?.length ? o.legs : [o];
  const live = (x) => !['canceled', 'filled', 'expired', 'rejected', 'done_for_day', 'replaced', 'pending_cancel'].includes(x.status);
  return lastOrders.filter((x) => live(x) && x.type === 'limit' && x.limit_price != null && (x.order_class === 'mleg' || x.order_class === 'simple' || !x.order_class) &&
    (x.legs?.length ? x.legs : [x]).some((l) => l.symbol && mine.some((m) => m.symbol === l.symbol && m.side === l.side)));
}
// Every open order closing what new closing order `o` closes, the kinds the popup can't cancel and place again (a stop,
// an OCO) too: they reserve shares and contracts at Alpaca just the same
function closingOrders(o) {
  const mine = o.legs?.length ? o.legs : [o];
  return lastOrders.filter((x) => (x.order_class === 'mleg' && x.legs?.length ? x.legs : [x]).some((l) => mine.some((m) => m.symbol === l.symbol && m.side === l.side)));
}
const occTxt = (sym) => { const m = OCC.exec(sym || ''); return m ? `${m[1]} ${m[2].slice(2, 4)}/${m[2].slice(4, 6)} ${+m[4] / 1000}${m[3]}` : sym; };
// What a closing order would leave uncovered once it fills: each short call needs a long call on the same
// underlying expiring the same day or later, or 100 shares; each short put a long put expiring the same day
// or later, or cash to secure it (strike × 100). Only shorts the order uncovers count (not ones already
// uncovered before it). Returns { calls: [symbol…], puts: [symbol…], putCash: extra cash the puts need }.
function uncoveredBy(o) {
  const qty = new Map(lastPositions.map((p) => [p.symbol, +p.qty || 0]));
  const after = new Map(qty);
  for (const l of o.legs?.length ? o.legs : [o]) {
    const n = (o.legs?.length ? (+l.ratio_qty || 1) * +o.qty : +o.qty) * (l.side === 'sell' ? -1 : 1);
    after.set(l.symbol, (after.get(l.symbol) || 0) + n);
  }
  const unds = new Set((o.legs?.length ? o.legs : [o]).map((l) => (OCC.exec(l.symbol || '') || [])[1]).filter(Boolean));
  const open = (pos) => {          // uncovered short contracts per underlying, one entry per contract
    const out = { C: [], P: [] };
    for (const u of unds) {
      const shares = Math.max(0, pos.get(u) || 0);
      for (const t of ['C', 'P']) {
        const legs = [...pos].map(([s, q]) => [OCC.exec(s), s, q]).filter(([m, , q]) => m && m[1] === u && m[3] === t && Math.abs(q) > 1e-9)
          .map(([m, s, q]) => ({ s, q: Math.round(q), exp: m[2], k: +m[4] / 1000 }));
        const longs = legs.filter((x) => x.q > 0).flatMap((x) => Array(x.q).fill(x.exp));
        const shorts = legs.filter((x) => x.q < 0).flatMap((x) => Array(-x.q).fill(x)).sort((a, b) => (a.exp < b.exp ? 1 : a.exp > b.exp ? -1 : 0));
        let free = t === 'C' ? Math.floor(shares / 100) : 0;
        for (const sh of shorts) {        // latest-expiring short first: any long that covers it covers the earlier ones too
          const i = longs.findIndex((e) => e >= sh.exp);
          if (i >= 0) longs.splice(i, 1);
          else if (free > 0) free--;
          else out[t].push(sh);
        }
      }
    }
    return out;
  };
  const b = open(qty), a = open(after);
  const extra = (t) => { const left = [...b[t]]; return a[t].filter((x) => { const i = left.findIndex((y) => y.s === x.s); if (i >= 0) { left.splice(i, 1); return false; } return true; }); };
  const calls = extra('C'), puts = extra('P');
  return { calls: [...new Set(calls.map((x) => x.s))], puts: [...new Set(puts.map((x) => x.s))], putCash: puts.reduce((s, x) => s + x.k * 100, 0) };
}
// An order that closes (sells or buys back) a position: Alpaca keeps those contracts or shares reserved for
// it until its cancel completes, so a new order closing them is refused while the cancel is pending
const holdsQty = (o) => (o.legs?.length ? o.legs : [o]).some((l) => /_to_close$/.test(l.position_intent || '') || (!OCC.test(l.symbol || '') && l.side === 'sell'));
// Whether Alpaca holds the cancel of an order closing a position until the open: outside the regular session, unless it
// is a stock order while a stock session trades (pre-market, after hours, overnight), which cancels right away
const cancelHeld = (o) => (o.legs?.length ? o.legs : [o]).some((l) => OCC.test(l.symbol || '')) || !stockLive(Date.now());
const reservedTxt = (os) => (os.every((o) => !o.legs?.length && !OCC.test(o.symbol || '')) ? 'shares' : 'contracts');
// Contracts the cancelled closing orders close that the new one doesn't: left with no closing order
function leftOpen(c) {
  const n = new Map();
  const add = (o, sgn) => { for (const l of o.legs?.length ? o.legs : [o]) n.set(l.symbol, (n.get(l.symbol) || 0) + sgn * (o.legs?.length ? (+l.ratio_qty || 1) * +o.qty : +o.qty)); };
  for (const x of c.conflicts) add(x, 1);
  add(c.order, -1);
  return [...n].filter(([, q]) => q > 1e-9).map(([s, q]) => `${occTxt(s)}${q !== 1 ? ` (${q})` : ''}`).join(', ');
}
function openOrderDialog(d, place = false) {
  if (typeof d.id !== 'string') return;
  let o, swapOf = null;
  if (/^buy:[A-Z][A-Z0-9.]{0,9}$/.test(d.id)) {
    o = buyOrderFrom(d);
    place = true;
  } else if (d.id === 'strat') {
    o = openingOrderFrom(d.order);
    place = true;
  } else if (d.id === 'roll') {
    o = rollOrderFrom(d.order);
    place = true;
  } else if (d.id === 'swap') {
    swapOf = typeof d.swapId === 'string' ? lastOrders.find((x) => x.id === d.swapId) : null;
    o = swapOf && swapOf.type === 'limit' && swapOf.limit_price != null ? openingOrderFrom(d.order) : null;
    place = false;
  } else if (/^new:\d{1,9}$/.test(d.id)) {
    o = closingOrderFrom(d.ref?.new);
    place = true;
  } else {
    if (!/^[0-9a-f-]{8,64}$/i.test(d.id)) return;
    o = (place ? lastCancelled : lastOrders).find((x) => x.id === d.id);
  }
  const dlg = $('ordDlg');
  $('ordErr').hidden = true; $('ordConfirm').hidden = true;
  $('ordGo').textContent = 'Review change'; $('ordGo').disabled = false; $('ordMode').hidden = true;
  if (!o || o.type !== 'limit' || o.limit_price == null) {
    $('ordWhat').textContent = 'This order is no longer open or has no limit price to change. Refresh to update the report.';
    $('ordRefs').textContent = ''; $('ordPx').closest('.ordrow').hidden = true; $('ordGo').disabled = true;
    $('ordProfitRow').hidden = true; $('ordKill').hidden = true; $('ordQtyRow').hidden = true; $('ordRegT').hidden = true;
    $('ordPickRow').hidden = true; $('ordTpRow').hidden = true; $('ordTpNote').hidden = true;
    ordCur = null; if (!dlg.open) dlg.showModal(); return;
  }
  $('ordPx').closest('.ordrow').hidden = false;
  const mleg = o.order_class === 'mleg';
  const und = (OCC.exec((o.legs?.[0] || o).symbol || '') || [])[1] || o.symbol;
  const qty = +o.qty;
  const lim = +o.limit_price;
  // Alpaca can't change an order in place while it is "accepted" (held until the session opens): cancel it
  // and place the same order at the new price instead, after its own confirmation
  const ref = d.ref && typeof d.ref === 'object' ? d.ref : {};
  const num = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : null);
  const isOpt = (o.legs?.length ? o.legs : [o]).every((l) => OCC.test(l.symbol || ''));
  // a stock limit order placed without extended hours (Alpaca can't turn them on in place): changing it cancels it and
  // places it again with extended hours, so it can fill outside the regular session
  const noExt = !place && !mleg && !isOpt && o.type === 'limit' && o.order_class !== 'oco' && !o.extended_hours;
  ordCur = { id: o.id, mleg, qty, lim, und, order: o, recreate: !place && (o.status === 'accepted' || noExt), noExt, place, maxloss: num(ref.maxloss), mult: isOpt ? 100 : 1 };
  const label = typeof ref.label === 'string' ? ref.label.slice(0, 160) : `${und} · ${legText(o)}`;
  if (o.synthetic && !o.buyNew && !o.opening) ordCur.closing = true;
  ordCur.opening = !!o.opening;
  ordCur.roll = !!o.roll;
  ordCur.buyNew = !!o.buyNew;
  if (swapOf) {         // cancel `swapOf`, then place `o`; `swapOf` is placed again if `o` is rejected
    Object.assign(ordCur, { swap: swapOf, id: swapOf.id, recreate: true, opening: false, closing: false, heldBp: num(ref.held) });
  }
  // several open buys of one stock (reinvest table's Vs. plan): pick which one to change
  const pick = !place && Array.isArray(ref.pick) ? ref.pick.map((id) => lastOrders.find((x) => x.id === id)).filter((x) => x && x.type === 'limit' && x.limit_price != null) : [];
  $('ordPickRow').hidden = pick.length < 2 || !pick.includes(o);
  if (!$('ordPickRow').hidden) {
    $('ordPick').replaceChildren(...pick.map((x) => {
      const op = document.createElement('option');
      const placed = new Date(x.created_at || x.submitted_at || '');
      op.value = x.id;
      op.textContent = `${+x.qty} ${+x.qty === 1 ? 'share' : 'shares'} @ ${dc(+x.limit_price)}` +
        (Number.isNaN(placed.getTime()) ? '' : ` · placed ${placed.toLocaleString('en-US', { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' })}`);
      return op;
    }));
    $('ordPick').value = o.id;
    $('ordPick').onchange = () => openOrderDialog({ ...d, id: $('ordPick').value });
  }
  // a new order that closes a position (a roll too, and placing a cancelled one again) defaults to GTC; a new
  // option order that only opens defaults to DAY; a changed order keeps its own
  const closes = (o.legs?.length ? o.legs : [o]).some((l) => /_to_close$/.test(l.position_intent || ''));
  $('ordTif').value = place ? (closes || !isOpt ? 'gtc' : 'day') : o.time_in_force === 'day' ? 'day' : 'gtc';
  // the quantity is editable for a new buy, for an existing stock order (a plan click can prefill N), and for an
  // order that closes a position, new or existing: there it starts at the order's own (all of it) and stops at what is held
  const closeQty = !!ordCur.closing || (!place && !swapOf && isOpt && num(ref.basis) !== null && closes && o.type === 'limit' && o.order_class !== 'oco');
  ordCur.qtyMax = closeQty ? heldUnits(o) : null;
  ordCur.qtyEdit = !!o.buyNew || (closeQty && ordCur.qtyMax >= 1) || (!mleg && !isOpt && !o.synthetic && o.type === 'limit' && o.order_class !== 'oco');
  ordCur.qty0 = qty;
  $('ordQtyRow').hidden = !ordCur.qtyEdit;
  $('ordQtyRow').firstChild.textContent = !isOpt ? 'Shares' : mleg ? 'Spreads' : 'Contracts';
  $('ordQty').max = ordCur.qtyMax ? String(ordCur.qtyMax) : '';
  const qPre = Number(ref.qty);
  $('ordQty').value = String(ordCur.qtyEdit && Number.isInteger(qPre) && qPre >= 1 && qPre <= 100000 && !o.buyNew ? qPre : qty);
  ordCur.overlap = o.synthetic && typeof ref.overlap === 'string' ? ref.overlap.slice(0, 300) : '';
  // a new closing order whose legs other open limit orders already close (e.g. legging out of a position
  // that has a closing order for all of it): those are cancelled in the same step and this one placed
  // a roll: the open orders closing the contracts it closes (a take-profit's closing order) are cancelled the same way
  ordCur.conflicts = ordCur.closing ? closingConflicts(o) : ordCur.roll ? closingConflicts({ legs: o.legs.filter((l) => /_to_close$/.test(l.position_intent)) }) : [];
  ordCur.conflictsAll = ordCur.conflicts;
  ordCur.closingAll = ordCur.closing ? closingOrders(o) : [];
  // the warning stays for orders the popup can't cancel and place again
  ordCur.overlapAll = !ordCur.conflicts.length || ordCur.closingAll.length > ordCur.conflicts.length ? ordCur.overlap : '';
  ordCur.overlap = ordCur.overlapAll;
  if (ordCur.closing) conflictSync();
  $('ordWhat').textContent = `${label} · ${qty} ${mleg ? (qty === 1 ? 'spread' : 'spreads') : !isOpt ? (qty === 1 ? 'share' : 'shares') : (qty === 1 ? 'contract' : 'contracts')} · ${(o.time_in_force || '').toUpperCase()} · ${o.status}` +
    (lastCreds?.env === 'paper' ? ' · paper account' : ' · LIVE account');
  const refs = [[o.synthetic ? null : place ? 'was' : 'now', mleg ? lim : (o.side === 'sell' ? -lim : lim)], ['mid', num(ref.mid)], ['natural', num(ref.natural)], ['est.', num(ref.est)]]
    .filter(([k, v]) => k !== null && v !== null).map(([k, v]) => `${k} ${dc(v, true)}`);
  ordCur.refsText = refs.join(' · ');
  $('ordRefs').textContent = ordCur.refsText;
  // an order that opens contracts expiring today or on the next trading day: say so, loudly
  {
    const x = expWarning(o);
    $('ordXwarn').hidden = !x;
    if (x) { $('ordXwarn').className = 'xwarn ' + x.cls; $('ordXwarn').textContent = x.text; }
  }
  showRegt(ordCur);
  // a clicked natural / estimate price prefills the input (debit positive, like the report shows it)
  let pre = num(ref.prefill);
  if (pre !== null && !mleg) pre = Math.abs(pre);
  const start = pre !== null && Math.abs(pre) <= 100000 ? Math.round(pre * 100) / 100 : lim;
  $('ordPx').value = fmtPx(ordCur, start);
  $('ordSide').value = start < 0 ? 'credit' : 'debit';
  $('ordSideL').hidden = !mleg;
  $('ordPx').previousSibling.textContent = mleg ? 'New limit (per spread)' : `New limit (per contract, ${o.side === 'sell' ? 'sell' : 'buy'})`;
  setOrdMode();
  showOverlap(ordCur);
  if (NOT_REPLACEABLE[o.status] && !ordCur.recreate && !place) {
    $('ordErr').textContent = `Alpaca can't change an order while it is ${NOT_REPLACEABLE[o.status]}. Try again in a moment.`;
    $('ordErr').hidden = false;
  }
  if (!dlg.open) dlg.showModal();
  // closing orders: work from a target profit too (cash at the limit − cost basis of what it closes)
  const basis = num(ref.basis), scale = num(ref.scale);
  ordCur.basis = basis !== null && scale > 0 && (!place || o.synthetic) ? basis : null;
  ordCur.scale = scale;
  ordCur.bases = Array.isArray(ref.bases) && ref.bases.length === qty ? ref.bases : null;
  ordCur.value = num(ref.target) !== null && basis !== null ? basis + ref.target : null;       // what all of it is worth now
  $('ordProfitRow').hidden = ordCur.basis === null;
  // stock closing orders can carry a stop-loss: an OCO (take-profit limit + stop) — Alpaca has no OCO for options
  const isOco = o.order_class === 'oco';
  const stopLeg = isOco ? (o.legs || []).find((l) => l.stop_price != null) : null;
  ordCur.isOco = isOco;
  ordCur.recreate0 = ordCur.recreate;
  if (ordCur.swap) $('ordMode').hidden = true;
  ordCur.stopLeg = stopLeg;
  ordCur.ocoOk = !mleg && ordCur.mult === 1 && o.type === 'limit' && Number.isInteger(+o.qty) &&
    (isOco || ordCur.basis !== null || /_to_close$/.test(o.position_intent || ''));
  $('ordSlRow').hidden = !ordCur.ocoOk;
  $('ordSlOn').checked = isOco; $('ordSlOn').disabled = isOco;
  $('ordSl').value = stopLeg ? (+stopLeg.stop_price).toString() : '';
  $('ordSlLim').value = stopLeg?.limit_price != null ? (+stopLeg.limit_price).toString() : '';
  slSync();
  // an order that only opens option contracts can carry a take-profit (this app places the closing order on
  // the fill); a changed order (or the one a swap replaces) shows the one it has
  // a roll can carry one for the contracts it opens, priced from what they fill at; it starts at the take-profit of the
  // closing order it cancels (rollTpCarry)
  ordCur.tpOk = ordCur.roll ? tpEligible(tpOpenOf(o)) : tpEligible(o) && !ordCur.closing;
  if (ordCur.roll) Object.assign(ordCur, { tpView: tpOpenOf(o), tpG: tpOpenOf(o).g || 1, closeNet: num(ref.closeNet) ?? 0 });
  ordCur.tp0 = ordCur.tpOk && !place ? tpFor(o)?.pct ?? null : null;
  ordCur.tpTag = ordCur.tpOk && !place ? tpTagOf(o) : null;
  $('ordTpRow').hidden = !ordCur.tpOk;
  $('ordTpOn').checked = ordCur.tp0 !== null;
  $('ordTp').value = ordCur.tp0 !== null ? String(ordCur.tp0) : '';
  tpSync();
  if (ordCur.roll && ordCur.tpOk && ordCur.conflicts.length) rollTpCarry(ordCur);
  $('ordKill').hidden = place;
  if (ordCur.basis !== null) syncProfit();
  // clicked Unrealized: set the limit that closes at that profit
  const target = num(ref.target);
  if (ordCur.basis !== null && target !== null) {
    $('ordProfit').value = target.toFixed(2);
    $('ordProfit').dispatchEvent(new Event('input'));
  }
  const focus = ordCur.basis !== null && ref.profit ? $('ordProfit') : $('ordPx');
  focus.focus(); focus.select();
  // "Cancel order…" on an order's payoff card: open straight at the cancel confirmation
  if (ref.kill && !place && !$('ordKill').hidden) { $('ordKill').click(); $('ordKill').focus(); }
}
// how many units of order `o` (its quantity) the held positions can close
function heldUnits(o) {
  return Math.min(...(o.legs?.length ? o.legs : [o]).map((l) => {
    const p = lastPositions.find((x) => x.symbol === l.symbol), q = p ? +p.qty : 0;
    return (l.side === 'sell') === (q > 0) ? Math.floor(Math.abs(q) / (o.legs?.length ? +l.ratio_qty || 1 : 1) + 1e-9) : 0;
  }));
}
// the quantity typed, or the order's own when it isn't editable (or isn't a whole number yet)
function qtyNow(c) {
  const q = c.qtyEdit ? Number($('ordQty').value) : c.qty0;
  return Number.isInteger(q) && q >= 1 ? q : c.qty0;
}
// what the typed quantity closes: its cost basis and its dollars per point of price. The engine sends the basis of each
// smaller quantity of an option position (Analysis::close_basis); without them it works the same way, what stays open
// counting at its value now; shares cost the same share of the basis each.
function closingPart(c) {
  const q = qtyNow(c), f = q / c.qty0, b = c.bases?.[q - 1];
  const basis = f === 1 ? c.basis : typeof b === 'number' ? b : c.mult === 100 && c.value !== null && f < 1 ? c.basis - (1 - f) * c.value : c.basis * f;
  return { basis, scale: c.scale * f };
}
// orders already closing the position: kept in the reference line so the warning stays visible while typing
function showOverlap(c) {
  $('ordRefs').textContent = !c.overlap ? c.refsText : `⚠ Already being closed by another open order: ${c.overlap}. Alpaca may refuse a second ` +
    `closing order for the same ${c.mult === 1 ? 'shares' : 'contracts'}; change or cancel that one instead (Positions tab).`;
}
// the open closing orders the new one must replace: none while the position covers them and the typed quantity together
function conflictSync() {
  const c = ordCur, q = qtyNow(c), units = (o, l) => (o.legs?.length ? (+l.ratio_qty || 1) : 1);
  const fits = (c.order.legs?.length ? c.order.legs : [c.order]).every((l) => {
    const held = Math.abs(+(lastPositions.find((x) => x.symbol === l.symbol)?.qty || 0));
    const taken = c.closingAll.reduce((t, o) => t + (o.order_class === 'mleg' && o.legs?.length ? o.legs : [o]).filter((m) => m.symbol === l.symbol && m.side === l.side)
      .reduce((u, m) => u + units(o, m) * (+o.qty - (+o.filled_qty || 0)), 0), 0);
    return taken + units(c.order, l) * q <= held + 1e-9;
  });
  c.conflicts = fits ? [] : c.conflictsAll;
  c.overlap = fits ? '' : c.overlapAll;
}
// stop-loss inputs: enabled with the checkbox; the note shows the P&L at the stop against the cost basis
function slVals() {
  const c = ordCur;
  if (!c?.ocoOk || !$('ordSlOn').checked) return null;
  const sp = Number($('ordSl').value), sl = $('ordSlLim').value === '' ? null : Number($('ordSlLim').value);
  return { stop: Number.isFinite(sp) && sp > 0 ? roundPx(c, sp) : null, limit: sl !== null && Number.isFinite(sl) && sl > 0 ? roundPx(c, sl) : null };
}
function slSync() {
  const c = ordCur, on = !!c?.ocoOk && $('ordSlOn').checked;
  $('ordSl').disabled = !on; $('ordSlLim').disabled = !on;
  const v = slVals();
  let t = '';
  if (on && v?.stop && c.basis !== null) {
    const px = v.limit ?? v.stop, sgn = c.order.side === 'sell' ? 1 : -1;
    const pnl = sgn * px * qtyNow(c) - closingPart(c).basis;
    t = `At the stop: ${pnl < 0 ? '−' : '+'}${money2(pnl)} vs. cost basis` + (v.limit ? ' (if it fills at the stop limit)' : ' (a stop becomes a market order: it can fill worse in a gap)');
  } else if (on) t = c.isOco ? '' : 'The order becomes an OCO: the take-profit limit above, and a stop-loss; whichever fills first cancels the other.';
  $('ordSlNote').textContent = t; $('ordSlNote').hidden = !t;
}
for (const id of ['ordSlOn', 'ordSl', 'ordSlLim']) $(id).addEventListener('input', () => { slSync(); setOrdMode(); $('ordErr').hidden = true; });
// take-profit input: enabled with the checkbox; the note shows the closing order it makes at this limit
function tpVals() {
  const c = ordCur;
  if (!c?.tpOk || !$('ordTpOn').checked) return null;
  const v = $('ordTp').value === '' ? NaN : Number($('ordTp').value);
  return { pct: Number.isFinite(v) && v > 0 && v <= 100000 ? Math.round(v * 100) / 100 : null };
}
const tpPctTxt = (m) => (m === Infinity ? 'unlimited' : `${Math.floor(m * 100 + 1e-6) / 100}% of the premium`);
function tpSync() {
  const c = ordCur, on = !!c?.tpOk && $('ordTpOn').checked;
  $('ordTp').disabled = !on;
  const v = tpVals(), nl = c ? newLimit() : null;
  let t = '';
  if (on && nl !== null) {
    const { o: tv, net, qty } = tpNetOf(c, nl), mx = tpMaxPct(tv, net);
    const maxTxt = mx === null ? ' Max profit can\'t be told for legs expiring on different days.' : ` Max profit at this limit: ${tpPctTxt(mx)}.`;
    if (!(Math.abs(net) > 0)) t = 'A take-profit needs a premium: enter a limit other than 0.';
    else if (v?.pct) {
      const close = tpClosePx(net, v.pct);
      const closeTxt = c.mleg ? dc(close, true) : `${close > 0 ? 'buy' : 'sell'} at ${money2(close)}`;
      t = (mx !== null && v.pct > mx + 1e-9 ? `More than the max profit. ` : '') +
        `Once it fills, this app places a GTC closing order for what ${c.roll ? 'it opened' : 'filled'}: ${closeTxt} if it fills at this limit${c.roll ? ' with the closing legs at their mid' : ''}, ` +
        `a profit of ${money2(v.pct / 100 * Math.abs(net) * qty * c.mult)} (${v.pct}% of the ${c.roll ? 'new position\'s ' : ''}premium). The price is worked out from the actual fill.` + maxTxt;
    } else t = maxTxt.trim();
    t += ' Works while this app is open on a device signed in to this account.';
  }
  $('ordTpNote').textContent = t; $('ordTpNote').hidden = !t;
}
for (const id of ['ordTpOn', 'ordTp']) $(id).addEventListener('input', () => { tpSync(); setOrdMode(); $('ordErr').hidden = true; });
// the same stock position closed by an OCO: take-profit limit + stop-loss (stop, or stop-limit)
function ocoBody(o, tp, sl, tif) {
  const stop = { stop_price: fmtPx(ordCur, sl.stop) };
  if (sl.limit) stop.limit_price = fmtPx(ordCur, sl.limit);
  const t = tif || o.time_in_force;
  return { symbol: o.symbol, qty: o.qty, side: o.side, type: 'limit', time_in_force: t === 'day' ? 'day' : 'gtc', order_class: 'oco',
    take_profit: { limit_price: fmtPx(ordCur, tp) }, stop_loss: stop };
}
// Alpaca can't change a multi-leg order's time in force in place: such a change is a cancel & re-place
const tifRecreate = (c) => !!c && c.mleg && !c.place && !c.swap && $('ordTif').value !== (c.order.time_in_force === 'day' ? 'day' : 'gtc');
// a multi-leg order's new quantity goes the same way
const qtyRecreate = (c) => !!c && c.mleg && c.qtyEdit && !c.place && !c.swap && qtyNow(c) !== c.qty0;
const ORD_MODE_ACCEPTED = 'This order is "accepted" (held by Alpaca until the market opens), so it can\'t be changed in place: it will be cancelled and placed again at the new price.';
const ORD_MODE_NO_EXT = 'This order was placed without extended hours, so it only fills in the regular session, and Alpaca can\'t turn them on in place: it will be cancelled and placed again with extended hours at the new price.';
function setOrdMode() {
  $('ordConfirm').hidden = true;
  if (ordCur) ordCur.killing = false;
  $('ordKill').textContent = 'Cancel order…'; $('ordKill').disabled = false;
  $('ordGo').disabled = false;
  const tifRe = !ordCur?.recreate0 && tifRecreate(ordCur);
  const qtyRe = !ordCur?.recreate0 && qtyRecreate(ordCur);
  $('ordGo').textContent = ordCur?.place ? 'Review new order' : ordCur?.recreate || tifRe || qtyRe ? 'Review cancel & re-place' : 'Review change';
  $('ordMode').textContent = tifRe ? `Alpaca can't change the time in force of a multi-leg order in place: it will be cancelled and placed again as ${$('ordTif').value.toUpperCase()} at the new price.` : qtyRe ? 'A multi-leg order\'s quantity is changed by cancelling it and placing it again with the new quantity.' : ordCur?.noExt ? ORD_MODE_NO_EXT : ORD_MODE_ACCEPTED;
  $('ordMode').hidden = !(ordCur?.recreate || tifRe || qtyRe) || !!ordCur?.swap;
  if (ordCur?.conflicts?.length) {
    $('ordGo').textContent = 'Review cancel & re-place';
    $('ordMode').textContent = `Your open ${ordCur.conflicts.length === 1 ? 'order' : 'orders'} closing these ${reservedTxt(ordCur.conflicts)} (` +
      ordCur.conflicts.map((x) => `${legText(x)}, quantity ${x.qty}, at ${dc(swapLim(x), true)}`).join('; ') +
      `) will be cancelled and ${ordCur.roll ? 'the roll' : 'this closing order'} placed instead.`;
    $('ordMode').hidden = false;
  }
  $('ordTitle').textContent = ordCur?.roll ? 'Roll position' : ordCur?.swap ? 'Change open order' : ordCur?.opening ? 'Place new order' : ordCur?.buyNew ? 'New limit buy' : ordCur?.closing ? 'Close this position' : ordCur?.place ? 'Place this order again' : ordCur?.qtyEdit ? 'Change order' : 'Change limit price';
}
// an order's limit as the popup shows it: debit positive, credit negative
const swapLim = (o) => (o.order_class === 'mleg' ? +o.limit_price : (o.side === 'sell' ? -o.limit_price : +o.limit_price));
// the same order (legs, quantity, sides, time in force) at a new limit. A stock order is sent with extended_hours, so
// it can fill in the pre-market, after-hours and overnight sessions too (Alpaca allows it on DAY and GTC limit orders).
function orderBody(o, nl, tif) {
  const base = { type: 'limit', qty: o.qty, time_in_force: tif || o.time_in_force, limit_price: (nl < 0 ? '-' : '') + fmtPx(ordCur, nl) };
  if (o.order_class === 'mleg') {
    return { ...base, order_class: 'mleg',
      legs: o.legs.map((l) => ({ symbol: l.symbol, ratio_qty: l.ratio_qty, side: l.side, position_intent: l.position_intent })) };
  }
  const stock = !OCC.test(o.symbol || '');
  return { ...base, symbol: o.symbol, side: o.side, position_intent: o.position_intent, ...(stock ? { extended_hours: true } : {}) };
}
// Options buying power an order at limit `p` ties up: the premium for a debit, and at least its max loss
// (the max loss moves dollar for dollar with the price). null when it can't be told (undefined risk).
function bpNeed(c, p) {
  if (c.closing || c.basis !== null) return 0;     // an order that only closes positions frees buying power
  const q = c.qty * c.mult;
  const signed = (v) => (c.mleg ? v : (c.order.side === 'sell' ? -v : v));      // debit positive
  const debit = Math.max(0, signed(p)) * q;
  const allBuy = (c.order.legs?.length ? c.order.legs : [c.order]).every((l) => l.side === 'buy');
  if (c.maxloss === null) return signed(p) >= 0 && (allBuy || !c.mleg) && c.order.side !== 'sell' ? debit : null;
  const lossAt = c.maxloss - (signed(p) - signed(c.lim)) * q;                   // negative = a loss
  return Math.max(debit, -Math.min(0, lossAt));
}
// price decimals: stocks under $1 trade in hundredths of a cent, everything else in cents
const pxDec = (c, v) => (c && c.mult === 1 && Math.abs(v) < 1 ? 4 : 2);
const roundPx = (c, v) => { const k = 10 ** pxDec(c, v); return Math.round(v * k) / k; };
const fmtPx = (c, v) => Math.abs(v).toFixed(pxDec(c, v));
function newLimit() {
  const v = Number($('ordPx').value);
  if (!Number.isFinite(v) || v < 0 || v > 100000) return null;
  const r = roundPx(ordCur, v);
  return ordCur.mleg && $('ordSide').value === 'credit' ? -r : r;
}
for (const id of ['ordPx', 'ordSide', 'ordQty', 'ordTif']) $(id).addEventListener('input', () => { if (ordCur?.closing) { conflictSync(); showOverlap(ordCur); } setOrdMode(); $('ordErr').hidden = true; syncProfit(); slSync(); regtSync(); tpSync(); });
// A change made once the review is showing counts as reviewed: the review is redone with it (after the
// typing pauses), so the button stays at Confirm instead of asking for another Review click
let reReviewTimer = 0;
$('ordDlg').addEventListener('input', (e) => {
  const c = ordCur;
  if (!c?.reviewed || e.target.id === 'ordPick') return;
  clearTimeout(reReviewTimer);
  reReviewTimer = setTimeout(() => {
    if (ordCur === c && c.reviewed && !c.killing && $('ordConfirm').hidden && !$('ordGo').disabled && $('ordDlg').open) $('ordGo').click();
  }, e.target.tagName === 'SELECT' || e.target.type === 'checkbox' ? 0 : 500);
});
// the Reg T warning follows the limit and quantity as they are typed (once the popup's quotes are in)
function regtSync() {
  const c = ordCur;
  if (!c || !c.regtExtra) return;
  const w = regtWarning(c, c.regtExtra);
  $('ordRegT').hidden = !w;
  $('ordRegT').textContent = w || '';
}
// signed (debit positive) <-> what the inputs hold
const signedOf = (c, nl) => (c.mleg ? nl : (c.order.side === 'sell' ? -nl : nl));
function syncProfit() {          // price typed: show the profit it gives
  const c = ordCur;
  if (!c || c.basis === null) return;
  const nl = newLimit();
  const part = closingPart(c);
  $('ordProfit').value = nl === null ? '' : (-signedOf(c, nl) * part.scale - part.basis).toFixed(2);
  $('ordProfitNote').textContent = '';
}
$('ordProfit').addEventListener('input', () => {      // profit typed: set the price that gives it
  const c = ordCur;
  if (!c || c.basis === null) return;
  setOrdMode(); $('ordErr').hidden = true;
  const want = Number($('ordProfit').value);
  if ($('ordProfit').value === '' || !Number.isFinite(want)) { $('ordProfitNote').textContent = ''; return; }
  const part = closingPart(c);
  const net = roundPx(c, -(want + part.basis) / part.scale);      // signed, debit positive
  if (!c.mleg && (c.order.side === 'sell' ? net > 0 : net < 0)) {
    $('ordProfitNote').textContent = `needs a ${c.order.side === 'sell' ? 'negative sale' : 'negative'} price: not possible`;
    return;
  }
  $('ordPx').value = fmtPx(c, net);
  $('ordSide').value = net < 0 ? 'credit' : 'debit';
  const got = -net * part.scale - part.basis;
  $('ordProfitNote').textContent = `→ ${dc(net, c.mleg)}` + (Math.abs(got - want) >= 0.005 ? ` (profit ${got < 0 ? '−' : ''}${money2(got)} after rounding to the cent)` : '');
  regtSync();
});

// Cancel the order outright (two clicks)
$('ordKill').addEventListener('click', async () => {
  const c = ordCur;
  if (!c || c.place || !lastCreds) return;
  if (!c.killing) {
    c.killing = true;
    $('ordConfirm').textContent = `Cancel this order at Alpaca (limit ${dc(c.lim, c.mleg)}, quantity ${c.qty}, ${(c.order.time_in_force || '').toUpperCase()})? ` +
      'It will be listed under "Cancelled in the last day", where you can place it again.';
    $('ordConfirm').hidden = false; $('ordErr').hidden = true;
    $('ordKill').textContent = 'Confirm: cancel order';
    return;
  }
  $('ordKill').disabled = true; $('ordGo').disabled = true; $('ordKill').textContent = 'Cancelling…';
  const api = new Alpaca(lastCreds);
  try {
    await api.cancelOrder(c.id);
  } catch (e) {
    showOrdErr(`Alpaca refused to cancel the order (${e.message}).`);
    $('ordKill').disabled = false; $('ordGo').disabled = false; $('ordKill').textContent = 'Confirm: cancel order';
    return;
  }
  let st = '';
  for (let i = 0; i < 10; i++) {
    try { st = (await api.getOrder(c.id))?.status || ''; } catch (_) { st = ''; }
    if (['canceled', 'filled', 'expired'].includes(st)) break;
    await new Promise((r) => setTimeout(r, 500));
  }
  await afterOrderChange(st === 'canceled' ? `· ${c.und} order cancelled` : `· ${c.und} cancel requested (status ${st || 'unknown'})`, st !== 'canceled');
});
$('ordCancel').addEventListener('click', () => $('ordDlg').close());
for (const id of ['ordDlg', 'repDlg']) $(id).addEventListener('close', () => {
  if (reloadWhenIdle && !rpEdited()) setTimeout(() => { if (!$('ordDlg').open && !$('repDlg').open) checkForUpdate(); }, 1500);
});
async function afterOrderChange(msg, err) {
  $('ordDlg').close();
  $('refreshStatus').classList.toggle('err', !!err);
  $('refreshStatus').textContent = msg + '; refreshing…';
  await new Promise((r) => setTimeout(r, 800));       // let Alpaca list the new order
  await refresh();
  if (!$('refreshStatus').classList.contains('err') || err) {
    $('refreshStatus').textContent = msg;
    $('refreshStatus').classList.toggle('err', !!err);
  }
}
const showOrdErr = (t) => { $('ordErr').textContent = t; $('ordErr').hidden = false; };
$('ordGo').addEventListener('click', async () => {
  if (!ordCur || !lastCreds) return;
  const nl = newLimit();
  if (nl === null) { showOrdErr('Enter a price, e.g. 2.45.'); return; }
  const c = ordCur;
  if (c.killing) setOrdMode();             // the cancel confirmation was showing: start this review afresh
  if ($('ordConfirm').hidden) {           // first click: show exactly what will be sent
    c.qtyChanged = false;
    if (c.qtyEdit) {                      // the quantity is editable: a new buy, an existing stock order, or a closing order
      const q = Number($('ordQty').value);
      if (!Number.isInteger(q) || q < 1 || q > 100000) { showOrdErr(`Enter a whole number of ${c.mult === 1 ? 'shares' : c.mleg ? 'spreads' : 'contracts'}.`); return; }
      if (c.qtyMax && q > c.qtyMax) { showOrdErr(`You hold ${c.qtyMax}: enter at most that many to close.`); return; }
      c.qty = q;
      if (c.buyNew || c.closing) c.order.qty = String(q); else c.qtyChanged = q !== c.qty0;
    }
    c.tif = $('ordTif').value;
    c.tifChanged = !c.place && c.tif !== (c.order.time_in_force === 'day' ? 'day' : 'gtc');
    const sl = slVals();
    const slOld = c.stopLeg ? { stop: +c.stopLeg.stop_price, limit: c.stopLeg.limit_price != null ? +c.stopLeg.limit_price : null } : null;
    const slChanged = !!sl && (!slOld || sl.stop !== slOld.stop || (sl.limit ?? null) !== (slOld.limit ?? null));
    if (sl) {
      if (!sl.stop) { showOrdErr('Enter a stop price, or untick Stop-loss.'); return; }
      const sell = c.order.side === 'sell';
      if (sell ? !(sl.stop < nl) : !(sl.stop > nl)) { showOrdErr(`The stop must be ${sell ? 'below' : 'above'} the take-profit limit.`); return; }
      if (sl.limit && (sell ? sl.limit > sl.stop : sl.limit < sl.stop)) { showOrdErr(`The stop limit must be at or ${sell ? 'below' : 'above'} the stop price.`); return; }
    }
    c.sl = sl; c.slChanged = slChanged;
    const tp = tpVals();
    if (tp) {
      if (!tp.pct) { showOrdErr('Enter the take-profit as a percent of the premium, e.g. 30, or untick Take-profit.'); return; }
      const { o: tv, net } = tpNetOf(c, nl), mx = tpMaxPct(tv, net);
      if (!(Math.abs(net) > 0)) { showOrdErr(c.roll ? 'A take-profit needs a premium: the new position opens for nothing at this limit.' : 'A take-profit needs a premium: enter a limit other than 0.'); return; }
      if (mx !== null && tp.pct > mx + 1e-9) { showOrdErr(`At this limit the most it can make is ${tpPctTxt(mx)}: enter a take-profit of at most that.`); return; }
      if (net < 0 && !(tpClosePx(net, tp.pct) > 0)) { showOrdErr(`At ${tp.pct}% of the premium the closing order would be $0.00, which Alpaca can't take: enter less.`); return; }
    }
    c.tp = tp ? tp.pct : null;
    c.tpChanged = !!c.tpOk && c.tp !== c.tp0;
    // turning a plain order into an OCO: cancel it and place the OCO (Alpaca can't convert in place)
    c.convert = !!sl && !c.isOco && !c.place;
    c.recreate = c.recreate0 || c.convert || tifRecreate(c) || qtyRecreate(c);
    // only the take-profit changed: it is saved in this browser, and nothing is sent to Alpaca
    c.tpOnly = nl === c.lim && !c.place && !c.swap && !slChanged && !c.tifChanged && !c.qtyChanged && c.tpChanged;
    if (c.tpOnly) {
      $('ordConfirm').textContent = c.tp
        ? `Save a take-profit of ${c.tp}% of the premium on this order. Nothing is sent to Alpaca now: once the order fills, this app places a GTC closing order for what filled, while it is open in this browser.` +
          (c.tpTag ? ` Other devices still follow the ${c.tpTag}% saved with the order at Alpaca, and whichever acts first places the closing order.` : '')
        : 'Remove the take-profit from this order. Nothing is sent to Alpaca.' +
          (c.tpTag ? ` Other devices signed in to this account still follow the ${c.tpTag}% saved with the order at Alpaca.` : '');
      $('ordConfirm').hidden = false;
      c.reviewed = true;
      $('ordGo').textContent = 'Confirm: save';
      return;
    }
    if (nl === c.lim && !c.place && !c.swap && !c.noExt && !slChanged && !c.tifChanged && !c.qtyChanged) { showOrdErr('That is the current limit and time in force.'); return; }
    // Outside market hours Alpaca holds the cancel of an order already at the exchange until the open, and
    // keeps what it closes reserved meanwhile: a new order closing the same contracts would be refused, and
    // the old one couldn't be put back either, so nothing is cancelled
    const kill = c.conflicts?.length ? c.conflicts : c.recreate && !c.place ? [c.order] : [];
    if (kill.some(holdsQty)) {
      let closed = false;
      try { closed = (await new Alpaca(lastCreds).clock())?.is_open === false; } catch (_) { /* unknown: let Alpaca decide */ }
      // a stock order without extended hours isn't at an exchange outside the regular session: its cancel is immediate
      const atExchange = kill.filter((x) => holdsQty(x) && x.status !== 'accepted' && !(x === c.order && c.noExt) && cancelHeld(x));
      if (closed && atExchange.length) {
        showOrdErr(`The market is closed, and Alpaca holds the cancel of ${atExchange.length === 1 ? 'an order' : 'orders'} already at the exchange (${atExchange.map((x) => legText(x)).join('; ')}) until the open, keeping ${atExchange.length === 1 ? 'its' : 'their'} ${reservedTxt(atExchange)} reserved, so it would refuse the new order. Try again once the market opens. Nothing was sent.`);
        return;
      }
    }
    // a closing order that would leave a short leg uncovered: Alpaca rejects it, so it is stopped here
    const unc = c.closing ? uncoveredBy(c.order) : c.qtyChanged && c.mult === 100 ? uncoveredBy({ ...c.order, qty: String(c.qty) }) : null;
    if (unc?.calls.length) {
      showOrdErr(`This order would leave ${unc.calls.map(occTxt).join(', ')} uncovered: a short call needs a long call on the same underlying expiring the same day or later, or 100 shares, and Alpaca would reject it. Nothing was sent.`);
      return;
    }
    // buying power: the old order's share is released when it is replaced or cancelled
    $('ordGo').disabled = true;
    let bpNote = '';
    try {
      const acct = await new Alpaca(lastCreds).account();
      if (unc?.puts.length) {
        const obp = +acct.options_buying_power;
        if (!(obp >= unc.putCash - 0.005)) {
          showOrdErr(`This order would leave ${unc.puts.map(occTxt).join(', ')} without a long put expiring the same day or later to cover it; securing it with cash needs ${money2(unc.putCash)} of options buying power, and ${Number.isFinite(obp) ? money2(obp) : 'an unknown amount'} is available, so Alpaca would reject it. Nothing was sent.`);
          $('ordGo').disabled = false;
          return;
        }
      }
      const stockBuy = c.mult === 1 && c.order.side === 'buy';
      const bp = +(stockBuy ? acct.buying_power : acct.options_buying_power);
      const need = bpNeed(c, nl), held = c.place ? 0 : c.swap ? (c.heldBp ?? 0) : (bpNeed({ ...c, qty: c.qty0 ?? c.qty }, c.lim) || 0);
      if (Number.isFinite(bp) && need !== null) {
        const avail = bp + held;
        if (need > avail + 0.005) {
          showOrdErr(`Not enough ${stockBuy ? '' : 'options '}buying power: at ${dc(nl, c.mleg)} this order needs about ${money2(need)}, ` +
            `and ${money2(avail)} is available` + (held ? ` (${money2(bp)} free + ${money2(held)} this order holds now)` : '') + '. Nothing was sent.');
          $('ordGo').disabled = false;
          return;
        }
        bpNote = ` Buying power: needs about ${money2(need)} of ${money2(avail)} available.`;
      } else if (need === null) {
        bpNote = ' Buying power for this undefined-risk order can\'t be checked here; Alpaca will decide.';
      }
    } catch (e) {
      if (unc?.puts.length) {
        showOrdErr(`This order would leave ${unc.puts.map(occTxt).join(', ')} without a long put to cover it, and the cash to secure it couldn't be checked (${e.message || e}). Nothing was sent.`);
        $('ordGo').disabled = false;
        return;
      }
      bpNote = ' (Could not check buying power: ' + (e.message || e) + ')';
    }
    $('ordGo').disabled = false;
    const tot = Math.abs(nl) * c.qty * c.mult;
    const sideTot = c.mleg ? (nl < 0 ? `receive ${money2(tot)}` : nl > 0 ? `pay ${money2(tot)}` : 'no premium') : `${money2(tot)}`;
    const what = `${dc(c.lim, c.mleg)} → ${dc(nl, c.mleg)} (${c.mult === 1 ? c.qty + ' sh' : c.qty + ' × 100'}: ${sideTot} if it fills, before fees)`;
    const slTxt = c.sl ? ` with a stop-loss at ${money2(c.sl.stop)}${c.sl.limit ? ` (stop-limit ${money2(c.sl.limit)})` : ''} (OCO: whichever fills first cancels the other)` : '';
    const T = c.tif.toUpperCase();
    const tifNote = T === 'DAY' ? ' DAY: cancelled at the end of the session (placed outside market hours, it waits for the next one).'
      : ' GTC: works until filled or cancelled (Alpaca ends it after 90 days).';
    const qtyChg = c.qtyChanged ? `; ${c.mult === 1 ? 'shares' : 'quantity'} ${c.qty0} → ${c.qty}` : '';
    const tifChg = (c.qtyChanged ? qtyChg : '') + (c.tifChanged ? `; time in force ${(c.order.time_in_force || '').toUpperCase()} → ${T}` : '');
    const units = c.mult === 1 ? c.qty + ' sh' : c.qty + ' × 100';
    $('ordConfirm').textContent = (c.buyNew
      ? `Buy ${c.qty} ${c.order.symbol} with a ${T} limit at ${money2(nl)} (about ${money2(nl * c.qty)} if it fills, before fees).` + tifNote
      : c.convert
      ? `Cancel this order, then place a ${T} OCO for ${c.qtyChanged ? '' : 'the same '}${c.qty} sh: take-profit ${money2(nl)}${slTxt}. ` +
        'Two separate steps: if Alpaca rejects the OCO, the original order is placed again.'
      : c.closing && c.conflicts?.length
      ? `Cancel your open ${c.conflicts.length === 1 ? 'order' : 'orders'} (${c.conflicts.map((x) => `${legText(x)}, quantity ${x.qty}, at ${dc(swapLim(x), true)}`).join('; ')}), ` +
        `then place a new ${T} closing order for these legs at ${dc(nl, c.mleg)} (${units}: ${sideTot} if it fills, before fees). ` +
        (leftOpen(c) ? `${leftOpen(c)} will be left with no closing order. ` : '') +
        `Two separate steps: if Alpaca rejects the new order, the cancelled ${c.conflicts.length === 1 ? 'order is' : 'orders are'} placed again at ${c.conflicts.length === 1 ? 'its' : 'their'} old ${c.conflicts.length === 1 ? 'price' : 'prices'}.` + tifNote
      : c.closing && c.sl
      ? `Place a new ${T} OCO closing order for ${c.qty} sh: take-profit ${money2(nl)}${slTxt}.` + tifNote
      : c.isOco && !c.recreate
      ? `Change the OCO: take-profit ${dc(c.lim, false)} → ${money2(nl)}` + (c.slChanged ? `; stop-loss → ${money2(c.sl.stop)}${c.sl.limit ? ` (limit ${money2(c.sl.limit)})` : ''}` : '') + tifChg + '.'
      : c.swap
      ? `Cancel your open order (${legText(c.swap)}, quantity ${c.swap.qty}, at ${dc(swapLim(c.swap), true)}), then place a ${T} order to open: ` +
        `${legText(c.order)}, quantity ${c.qty}, at ${dc(nl, c.mleg)}${c.mleg ? ' per spread' : ` per contract (${c.order.side})`} (${units}: ${sideTot} if it fills, before fees). ` +
        'Two separate steps: if Alpaca rejects the new order, the original order is placed again at its old price.'
      : c.roll && c.conflicts?.length
      ? `Cancel your open ${c.conflicts.length === 1 ? 'order' : 'orders'} closing this position (${c.conflicts.map((x) => `${legText(x)}, quantity ${x.qty}, at ${dc(swapLim(x), true)}`).join('; ')}), ` +
        `then place a ${T} roll order: ${legText(c.order)}, quantity ${c.qty}, at ${dc(nl, c.mleg)} per spread (${units}: ${sideTot} if it fills, before fees). ` +
        `Two separate steps: if Alpaca rejects the roll, the cancelled ${c.conflicts.length === 1 ? 'order is' : 'orders are'} placed again at ${c.conflicts.length === 1 ? 'its' : 'their'} old ${c.conflicts.length === 1 ? 'price' : 'prices'}.` + tifNote
      : c.roll
      ? `Place a ${T} roll order: ${legText(c.order)}, quantity ${c.qty}, at ${dc(nl, c.mleg)} per spread (${units}: ${sideTot} if it fills, before fees). ` +
        'One order: the closing and opening legs fill together or not at all.' + tifNote
      : c.opening
      ? `Place a new ${T} order to open: ${legText(c.order)}, quantity ${c.qty}, at ${dc(nl, c.mleg)}${c.mleg ? ' per spread' : ` per contract (${c.order.side})`} (${units}: ${sideTot} if it fills, before fees).` + tifNote
      : c.closing
      ? `Place a new ${T} closing order for these legs at ${dc(nl, c.mleg)} (${units}: ${sideTot} if it fills, before fees).` + tifNote
      : c.place
      ? `Place a new ${T} order with the same legs and quantity as the cancelled one, at ${dc(nl, c.mleg)} (${units}: ${sideTot} if it fills, before fees).` + tifNote
      : c.recreate
      ? `Cancel this order, then place the same legs ${c.qtyChanged ? `with quantity ${c.qty} (was ${c.qty0})` : 'and quantity'} as a ${T} order${c.noExt && !c.sl ? ' with extended hours' : ''} at the new limit: ${what}. ` +
        'Two separate steps: if Alpaca rejects the new order, the original order is placed again at its old price.'
      : `Replace the order's limit ${what}${tifChg}. Alpaca cancels the old order and places the new one at once.`) +
      (c.tp ? ` Take-profit: once it fills, this app places a GTC closing order for what filled at ${c.tp}% of the premium, while it is open on a device signed in to this account.` : c.tpChanged ? ' The take-profit is removed.' : '') + bpNote;
    $('ordConfirm').hidden = false;
    c.reviewed = true;
    $('ordGo').textContent = c.conflicts?.length ? 'Confirm cancel & re-place' : c.place ? 'Confirm: place order' : c.recreate ? 'Confirm cancel & re-place' : 'Confirm change';
    return;
  }
  if (c.tpOnly) {
    tpSet(c.id, c.tp);
    $('ordDlg').close();
    tpMark();
    $('refreshStatus').classList.remove('err');
    $('refreshStatus').textContent = `· ${c.und} take-profit ${c.tp ? `set at ${c.tp}% of the premium` : 'removed'}`;
    return;
  }
  // the take-profit moves to the order that takes this one's place (a new id)
  const tpMove = (res) => { if (!c.tpOk) return; if (!c.place) tpSet(c.id, 0); if (c.tp && res?.id) tpSet(res.id, c.tp); };
  $('ordGo').disabled = true; $('ordGo').textContent = 'Sending…';
  const api = new Alpaca(lastCreds);
  if (c.place && !c.conflicts?.length) {
    try {
      const body = c.sl ? ocoBody(c.order, nl, c.sl, c.tif) : orderBody(c.order, nl, c.tif);
      if (c.tpOk && c.tp) tpTagged(body, c.tp);
      const res = await api.placeOrder(body);
      tpMove(res);
      await afterOrderChange(`· ${c.und} ${c.buyNew ? `limit buy of ${c.qty} placed` : c.roll ? 'roll order placed' : c.opening ? 'new order placed' : c.closing ? (c.sl ? 'OCO closing order placed' : 'closing order placed') : 'order placed again'} at ${dc(nl, c.mleg)} (Alpaca status: ${res?.status || 'sent'})`);
    } catch (e) {
      showOrdErr(`Alpaca rejected the order (${e.message}). Nothing was placed.`);
      $('ordGo').disabled = false; $('ordGo').textContent = 'Confirm: place order';
    }
    return;
  }
  let inPlaceRefused = '';
  if (!c.recreate && !c.conflicts?.length) {
    let changed = false;
    try {
      let res = null;
      if (nl !== c.lim || c.tifChanged || c.qtyChanged) {
        const body = { limit_price: (nl < 0 ? '-' : '') + fmtPx(c, nl) };
        if (c.tifChanged) body.time_in_force = c.tif;
        if (c.qtyChanged) body.qty = String(c.qty);
        if (c.tpOk && c.tp) tpTagged(body, c.tp);
        try { res = await api.replaceOrder(c.id, body); } catch (e) {
          // refused for the take-profit tag alone: nothing changed, so it is sent again without it
          if (!body.client_order_id || !(e.status === 400 || e.status === 422) || !/client.?order/i.test(e.message)) throw e;
          delete body.client_order_id;
          res = await api.replaceOrder(c.id, body);
        }
        changed = true;
        tpMove(res);
      }
      if (c.isOco && c.slChanged && c.stopLeg?.id) {
        const body = { stop_price: fmtPx(c, c.sl.stop) };
        if (c.sl.limit) body.limit_price = fmtPx(c, c.sl.limit);
        await api.replaceOrder(c.stopLeg.id, body);
      }
      await afterOrderChange(`· ${c.und} order changed to ${dc(nl, c.mleg)} (Alpaca status: ${res?.status || 'sent'})`);
    } catch (e) {
      // Alpaca can't change it in place (time in force, or the order is "accepted"): the confirmed change is
      // made as a cancel & re-place instead, right away
      const tifRefused = c.tifChanged && (e.status === 400 || e.status === 422) && !/accepted/i.test(e.message);
      const acceptedRefused = e.status === 422 && /accepted/i.test(e.message);
      if (!changed && (tifRefused || acceptedRefused)) {
        c.recreate = c.recreate0 = true;
        inPlaceRefused = e.message;
      } else {
        showOrdErr(`Alpaca refused the change (${e.message}). The order is unchanged.`);
        $('ordGo').disabled = false; $('ordGo').textContent = 'Confirm change';
        return;
      }
    }
    if (!inPlaceRefused) return;
  }
  // cancel & re-place (a new closing order: cancel every open order closing the same contracts first)
  const killIds = c.conflicts?.length ? c.conflicts.map((x) => x.id) : [c.id];
  const killed = [];
  let killRefused = null;
  for (const id of killIds) {
    try {
      await api.cancelOrder(id);
      killed.push(id);
    } catch (e) {
      if (!killed.length) {
        showOrdErr(`${inPlaceRefused ? `Alpaca couldn't change it in place (${inPlaceRefused}) and refused to cancel it to place it again` : `Alpaca refused to cancel the ${c.conflicts?.length ? 'open closing ' : ''}order`} (${e.message}). Nothing was changed.`);
        $('ordGo').disabled = false; $('ordGo').textContent = 'Confirm cancel & re-place';
        return;
      }
      killRefused = e;
      break;
    }
  }
  $('ordGo').textContent = 'Cancelling…';
  // From here the old order is (being) cancelled: every outcome that leaves no order keeps the popup open
  // with the reason, and the cancelled order is listed under "Cancelled in the last day" for Re-place.
  const stuck = async (msg) => {
    console.warn('cancel & re-place:', msg);
    showOrdErr(msg);
    $('ordGo').disabled = true; $('ordGo').textContent = 'Not placed';
    $('refreshStatus').classList.add('err'); $('refreshStatus').textContent = `· ${c.und}: ${msg}`;
    try { lastCancelled = await recentCancels(api, (await api.openOrders()) || []); renderCancelled(); } catch (_) { /* best effort */ }
  };
  // Alpaca can briefly refuse a new order right after a cancel (e.g. buying power not yet released): an
  // explicit rejection means nothing was placed, so it is tried again a few times; a network error is not
  // retried (the order may have reached Alpaca)
  const placeRetry = async (body) => {
    let err;
    for (let i = 0; i < 4; i++) {
      try { return await api.placeOrder(body); } catch (e) {
        err = e;
        console.warn('cancel & re-place: place attempt', i + 1, 'refused:', e.message);
        if (e.network || !(e.status >= 400 && e.status < 500)) break;
        await new Promise((r) => setTimeout(r, 2000));
      }
    }
    throw err;
  };
  // wait for the cancel to be confirmed before placing the new order (an order at the exchange can take a
  // while to cancel, most of all outside market hours): up to two minutes, then report it
  // Outside market hours Alpaca holds the cancel ("pending_cancel") until the open: the order can't fill
  // meanwhile, so the new order is placed right away and queues for the open.
  let st = '', closedMkt = false;
  const killedOrders = c.conflicts?.length ? c.conflicts : [c.swap || c.order];
  try { closedMkt = (await api.clock())?.is_open === false && killedOrders.some(cancelHeld); } catch (_) { /* unknown: wait for the cancel */ }
  const sts = [];
  for (let k = 0, t0 = Date.now(); k < killed.length; k++) {
    for (let i = 0; Date.now() - t0 < 120e3; i++) {
      try { st = (await api.getOrder(killed[k]))?.status || ''; } catch (_) { st = ''; }
      if (['canceled', 'filled', 'expired', 'rejected'].includes(st)) break;
      if (st === 'pending_cancel' && closedMkt) break;      // held until the open: waiting won't change it
      if (i >= 6) $('ordGo').textContent = `Waiting for Alpaca to confirm the cancel (${st || '…'})…`;
      await new Promise((r) => setTimeout(r, i < 10 ? 500 : 2000));
    }
    sts.push(st);
  }
  // the worst outcome decides: a fill, then a cancel not yet confirmed, then pending until the open
  // a pending cancel of an order that closes a position keeps its contracts reserved: no new order can close them
  const holding = killedOrders.some(holdsQty);
  const okSt = (x) => x === 'canceled' || x === 'expired' || x === 'rejected' || (x === 'pending_cancel' && closedMkt && !holding);
  st = sts.find((x) => x === 'filled') ?? sts.find((x) => !okSt(x)) ?? sts.find((x) => x === 'pending_cancel') ?? sts[0] ?? '';
  if (killRefused && st !== 'filled' && okSt(st)) {     // one of several couldn't be cancelled: put the others back
    $('ordGo').textContent = 'Restoring…';
    try {
      for (const id of killed) { const x = c.conflicts.find((y) => y.id === id); await placeRetry(orderBody(x, +x.limit_price)); }
      await afterOrderChange(`· ${c.und}: Alpaca refused to cancel one of the open closing orders (${killRefused.message}), so the others were placed again and nothing new was placed`, true);
    } catch (e2) {
      await stuck(`Alpaca refused to cancel one of the open closing orders (${killRefused.message}), and placing the cancelled ones again failed (${e2.message}). They are listed under "Cancelled in the last day" below the report.`);
    }
    return;
  }
  if (st === 'filled') { await afterOrderChange(`· ${c.und} order filled before it could be cancelled; nothing new was placed`, true); return; }
  if (st === 'pending_cancel' && closedMkt && holding) {
    await stuck(`Alpaca accepted the cancel but holds it until the market opens, and keeps the ${reservedTxt(killedOrders)} reserved for the old order until then, so the new order couldn't be placed. The old order won't fill meanwhile; once the market opens it is cancelled, and you can place the new one then.`);
    return;
  }
  if (!okSt(st)) {
    await stuck(`Alpaca accepted the cancel but hasn't confirmed it after two minutes (status ${st || 'unknown'}), so the new order wasn't placed yet, to avoid two orders at once. Once it shows as cancelled, place it again from "Cancelled in the last day" below the report.`);
    return;
  }
  $('ordGo').textContent = 'Placing…';
  try {
    const nb = c.sl ? ocoBody(c.order, nl, c.sl, c.tif) : orderBody(c.order, nl, c.tif);
    if (c.qtyChanged) nb.qty = String(c.qty);
    if (c.tpOk && c.tp) tpTagged(nb, c.tp);
    const res = await placeRetry(nb);
    tpMove(res);
    if (c.conflicts?.length) {
      await afterOrderChange(`· ${c.und}: open closing ${c.conflicts.length === 1 ? 'order' : 'orders'} cancelled and the ${c.roll ? 'roll order' : 'new closing order'} placed at ${dc(nl, c.mleg)} (Alpaca status: ${res?.status || 'sent'}${st === 'pending_cancel' ? '; the old order\'s cancel is pending until the open' : ''})`);
      return;
    }
    await afterOrderChange(`· ${c.und} order ${c.swap ? 'replaced by the changed order' : `${inPlaceRefused ? 'couldn\'t be changed in place, so it was ' : ''}cancelled and placed again${c.convert ? ' as an OCO' : c.tifChanged ? ` as ${c.tif.toUpperCase()}` : ''}${c.noExt && !c.sl ? ' with extended hours' : ''}`} at ${dc(nl, c.mleg)} (Alpaca status: ${res?.status || 'sent'}${st === 'pending_cancel' ? '; the old order\'s cancel is pending until the open' : ''})`);
  } catch (e) {
    if (e.network) {
      await stuck(`The old order was cancelled, and the new one may or may not have reached Alpaca (${e.message}). Check the open orders before placing it again.`);
      return;
    }
    // put the original order back at its old price
    $('ordGo').textContent = 'Restoring…';
    try {
      const old = c.stopLeg ? { stop: +c.stopLeg.stop_price, limit: c.stopLeg.limit_price != null ? +c.stopLeg.limit_price : null } : null;
      if (c.conflicts?.length) {
        for (const x of c.conflicts) await placeRetry(orderBody(x, +x.limit_price));
        await afterOrderChange(`· ${c.und}: Alpaca rejected the ${c.roll ? 'roll order' : 'new closing order'} (${e.message}); the cancelled ${c.conflicts.length === 1 ? 'order was' : 'orders were'} placed again at the old ${c.conflicts.length === 1 ? 'price' : 'prices'}`, true);
        return;
      }
      if (c.swap) {
        const back = await placeRetry(c.tp0 ? tpTagged(orderBody(c.swap, +c.swap.limit_price), c.tp0) : orderBody(c.swap, +c.swap.limit_price));
        if (c.tp0 && back?.id) { tpSet(c.id, 0); tpSet(back.id, c.tp0); }
        await afterOrderChange(`· ${c.und}: Alpaca rejected the changed order (${e.message}); the original order was placed again at ${dc(swapLim(c.swap), true)}`, true);
        return;
      }
      const ob = c.isOco && old ? ocoBody(c.order, c.lim, old) : orderBody(c.order, c.lim);
      const back = await placeRetry(c.tp0 ? tpTagged(ob, c.tp0) : ob);
      if (c.tp0 && back?.id) { tpSet(c.id, 0); tpSet(back.id, c.tp0); }
      await afterOrderChange(`· ${c.und}: Alpaca rejected the new order (${e.message}); the original order was placed again at ${dc(c.lim, c.mleg)}`, true);
    } catch (e2) {
      await stuck(`The old order was cancelled, but Alpaca rejected the new one (${e.message}) and placing the original again failed too (${e2.message}). You have no order for it now: it is listed under "Cancelled in the last day" below the report.`);
    }
  }
});

// ------------------------------------------------------------------- take-profit on an opening option order
// Alpaca has no bracket, OTO or OCO for options, so the page does it: a take-profit set on an opening option
// order (saved in this browser, by order id) becomes a GTC closing order for everything that filled once the
// opening order is done. Its price comes from the actual fill: a profit of `pct` percent of the premium.
// It works only while the app is open: it listens to the trade stream's order events and checks again
// whenever the app downloads the open orders anyway (load, refresh), with no polling of its own.
// The take-profit also travels with the order, in its client_order_id ("tp30-<random>"), so every device
// signed in to the account acts on the fill; the closing order's own id ("tp-<order id>") is unique at Alpaca,
// so only the first device places it. A change made later (without replacing the order) stays in this browser.
const TP_KEY = 'alpaca-analyzer.takeprofit.v1';
const TP_KEEP_MS = 120 * 864e5;        // a GTC order lasts 90 days: an entry older than that is dropped
const TP_TAG = /^tp(\d{1,4}(?:\.\d{1,4})?)-/;
// the take-profit an order carries in its client_order_id, or null
const tpTagOf = (o) => { const m = TP_TAG.exec(o?.client_order_id || ''); const p = m ? +m[1] : NaN; return p > 0 ? p : null; };
// an order body that carries take-profit `pct` in its client_order_id (unchanged if `pct` can't be written there)
function tpTagged(body, pct) {
  const t = String(pct);
  if (pct > 0 && /^\d{1,4}(\.\d{1,4})?$/.test(t) && globalThis.crypto?.randomUUID) body.client_order_id = `tp${t}-${crypto.randomUUID()}`;
  return body;
}
function tpAll() {
  try { const v = JSON.parse(localStorage.getItem(TP_KEY) || '{}'); return v && typeof v === 'object' ? v : {}; } catch (_) { return {}; }
}
function tpWrite(all) { try { localStorage.setItem(TP_KEY, JSON.stringify(all)); } catch (_) { /* storage unavailable */ } }
const tpOf = (id) => { const t = tpAll()[id]; return t && Number.isFinite(t.pct) && t.pct > 0 ? t : null; };
function tpSet(id, pct) {
  if (typeof id !== 'string' || !id) return;
  const all = tpAll();
  // removed (or acted on): kept as "off", so a take-profit tagged on the order isn't taken up again here
  all[id] = pct ? { pct, at: Date.now() } : { off: true, at: Date.now() };
  tpWrite(all);
}
function tpPut(id, entry) { const all = tpAll(); all[id] = entry; tpWrite(all); }
// the take-profit this browser follows for order `o`: its own entry (set, changed or removed here), else the tag
function tpFor(o) {
  if (!o) return null;
  const e = tpAll()[o.id];
  if (e) return tpOf(o.id);
  const p = tpTagOf(o);
  return p ? { pct: p, tag: true } : null;
}
const tpLegs = (o) => (o.legs?.length ? o.legs : [o]);
// an order that only opens option contracts: the kind a take-profit can follow
const tpEligible = (o) => !!o && o.type === 'limit' && tpLegs(o).every((l) => OCC.test(l.symbol || '') && /_to_open$/.test(l.position_intent || ''));
// The part of a roll `o` that opens contracts, as an order of its own (legs at their ratios over `g`, their gcd, and
// `g` times the quantity; one leg: a single-leg order), so a take-profit follows what it opened; `o` itself otherwise
function tpOpenOf(o) {
  const legs = o?.legs || [];
  if (!legs.some((l) => /_to_close$/.test(l.position_intent || ''))) return o;
  const op = legs.filter((l) => /_to_open$/.test(l.position_intent || ''));
  if (!op.length) return { ...o, legs: [] };
  const g = op.reduce((a, l) => gcdN(a, Math.round(+l.ratio_qty || 1)), 0) || 1;
  const times = (v) => (v == null ? v : String(+v * g));
  if (op.length === 1) {
    const l = op[0], r = Math.round(+l.ratio_qty || 1);
    return { ...o, g: r, order_class: 'simple', legs: undefined, symbol: l.symbol, side: l.side, position_intent: l.position_intent,
      filled_avg_price: l.filled_avg_price, qty: o.qty == null ? o.qty : String(+o.qty * r), filled_qty: o.filled_qty == null ? o.filled_qty : String(+o.filled_qty * r) };
  }
  return { ...o, g, legs: op.map((l) => ({ ...l, ratio_qty: String(Math.round(+l.ratio_qty || 1) / g) })), qty: times(o.qty), filled_qty: times(o.filled_qty) };
}
const gcdN = (a, b) => (b ? gcdN(b, a % b) : Math.abs(a));
// The order a take-profit is priced on and its net price per unit (debit positive) at limit `nl`, with its quantity: a roll's
// opening part, its closing legs taken at their mid (closeNet, per roll unit)
const tpNetOf = (c, nl) => (c.roll ? { o: c.tpView, net: (nl - c.closeNet) / c.tpG, qty: c.qty * c.tpG } : { o: c.order, net: signedOf(c, nl), qty: c.qty });
// A roll that cancels a take-profit's closing order ("tp-<opening order id>"): its percent, from the opening order's tag or
// from its fill and the closing order's limit, starts the roll's own take-profit (when it is still unticked)
async function rollTpCarry(c) {
  const x = c.conflicts.find((y) => /^tp-/.test(y.client_order_id || ''));
  if (!x || !lastCreds) return;
  let pct = null;
  try {
    const o0 = await new Alpaca(lastCreds).getOrder(x.client_order_id.slice(3));
    pct = tpTagOf(o0);
    const net = o0 ? tpFillNet(o0) : null;
    if (pct === null && net !== null && Math.abs(net) > 0) pct = Math.round((-swapLim(x) - net) / Math.abs(net) * 100);
  } catch (_) { return; }
  if (!(pct > 0) || ordCur !== c || $('ordTpOn').checked) return;
  $('ordTpOn').checked = true; $('ordTp').value = String(pct);
  tpSync();
}
// The most profit at expiration, as a percent of the premium, for a net price `net` per order unit (debit
// positive): null when it can't be told (legs expiring on different days), Infinity when it is unlimited
function tpMaxPct(o, net) {
  const legs = tpLegs(o).map((l) => { const m = OCC.exec(l.symbol || ''); return m && { exp: m[2], t: m[3], strike: +m[4] / 1000, q: (l.side === 'sell' ? -1 : 1) * (o.legs?.length ? (+l.ratio_qty || 1) : 1), cost: 0 }; });
  if (legs.some((l) => !l) || new Set(legs.map((l) => l.exp)).size !== 1 || !(Math.abs(net) > 0)) return null;
  const a = analyzePayoff(legs);
  return a.maxP === null ? Infinity : (a.maxP - net * 100) / (Math.abs(net) * 100) * 100;
}
// The closing order's net price per unit (debit positive) that makes `pct` percent of the premium of an
// opening fill at `net` (debit positive): cash in at the open + cash at the close = pct × premium
const tpClosePx = (net, pct) => Math.round(-(net + pct / 100 * Math.abs(net)) * 100) / 100;
// The opening order's net fill price per unit (debit positive), from each leg's average fill price
function tpFillNet(o) {
  if (!o.legs?.length) return o.filled_avg_price == null ? null : (o.side === 'sell' ? -1 : 1) * +o.filled_avg_price;
  let v = 0;
  for (const l of o.legs) {
    if (l.filled_avg_price == null) return null;
    v += (l.side === 'sell' ? -1 : 1) * (+l.ratio_qty || 1) * +l.filled_avg_price;
  }
  return v;
}
// The closing order for what the opening order `o` filled: each leg's side flipped, to close
function tpCloseBody(o, close) {
  const flip = (s) => (s === 'sell' ? 'buy' : 'sell');
  const base = { type: 'limit', qty: String(+o.filled_qty), time_in_force: 'gtc', client_order_id: `tp-${o.id}` };
  if (o.legs?.length && o.order_class === 'mleg') {
    return { ...base, order_class: 'mleg', limit_price: (close < 0 ? '-' : '') + Math.abs(close).toFixed(2),
      legs: o.legs.map((l) => ({ symbol: l.symbol, ratio_qty: l.ratio_qty, side: flip(l.side), position_intent: `${flip(l.side)}_to_close` })) };
  }
  return { ...base, symbol: o.symbol, side: flip(o.side), position_intent: `${flip(o.side)}_to_close`, limit_price: Math.abs(close).toFixed(2) };
}
let tpBusy = false, tpAgain = false, tpScanAt = 0, tpScanKey = '';
// Look at each order with a take-profit that isn't open any more (`open`: the open orders just downloaded,
// or null to ask Alpaca about each one), and place its closing order once it is done with a fill.
async function tpCheck(open = null) {
  if (!lastCreds) return;
  if (tpBusy) { tpAgain = true; return; }
  tpBusy = true;
  try {
    const api = new Alpaca(lastCreds);
    // take-profits tagged on orders (placed on any device): an open one is followed from here on; a filled one
    // this browser never saw open (it was closed meanwhile) is acted on only while its contracts are still held
    const all = tpAll();
    let late = false, add = false;
    for (const o of open || []) {
      const p = tpTagOf(o);
      if (p && !all[o.id]) { all[o.id] = { pct: p, at: Date.parse(o.created_at) || Date.now() }; add = true; }
    }
    // the closed orders: the latest ones the first time (the report downloads them anyway), then only those
    // submitted since the last look (an order submitted before then was open or closed at that look)
    let closed = [];
    const scanAt = Date.now();
    if (tpScanKey !== api.dataKey) { tpScanKey = api.dataKey; tpScanAt = 0; }     // another account: from the start
    try {
      closed = (await api.closedOrders(tpScanAt ? new Date(tpScanAt - 10 * 6e4).toISOString() : undefined)) || [];
      tpScanAt = scanAt;
    } catch (_) { /* offline: next time */ }
    for (const o of closed) {
      const p = tpTagOf(o), at = Date.parse(o.created_at);
      if (!p || all[o.id] || !(Date.now() - at < TP_KEEP_MS)) continue;
      if (o.status !== 'filled' && !(+o.filled_qty > 0 && ['canceled', 'expired', 'done_for_day'].includes(o.status))) continue;
      all[o.id] = { pct: p, at, late: true }; add = late = true;
    }
    for (const [id, e] of Object.entries(all)) if (e.off && !(Date.now() - e.at < TP_KEEP_MS)) { delete all[id]; add = true; }
    if (add) tpWrite(all);
    let held = null;
    if (late) { try { held = (await api.positions()) || []; } catch (_) { held = null; } }
    const ids = Object.keys(all).filter((id) => !all[id].off);
    const openIds = new Set((open || []).filter((o) => o.status !== 'partially_filled').map((o) => o.id));
    for (const id of ids) {
      const t = tpOf(id);
      if (!t || Date.now() - t.at > TP_KEEP_MS) { tpSet(id, 0); continue; }
      if (openIds.has(id)) continue;
      let o;
      try { o = await api.getOrder(id); } catch (e) { continue; }       // another account's order, or offline: kept
      if (!o) continue;
      o = tpOpenOf(o);          // a roll: only the contracts it opened
      if (o.status === 'replaced') { if (o.replaced_by) tpSet(o.replaced_by, t.pct); tpSet(id, 0); continue; }
      const done = ['filled', 'canceled', 'expired', 'rejected', 'done_for_day'].includes(o.status);
      if (!done) continue;
      const filled = +o.filled_qty;
      if (!(filled > 0)) { tpSet(id, 0); continue; }               // ended without a fill: nothing to close
      if (o.status === 'done_for_day') continue;                   // may still fill on the next session
      if (t.late && held === null) continue;                       // the positions aren't known: next time
      tpSet(id, 0);           // from here it is placed at most once: a failure is reported, not retried
      const und = (OCC.exec(tpLegs(o)[0].symbol || '') || [])[1] || '';
      // its closing order was placed already (by another device; it may have filled or been cancelled since)
      try { await api.orderByClientId(`tp-${id}`); continue; } catch (e) { if (e.status !== 404) { tpPut(id, t); continue; } }
      // a fill this browser didn't see happen: only while the account still holds what it opened
      if (t.late) {
        const qty = new Map(held.map((p) => [p.symbol, +p.qty]));
        const ok = tpLegs(o).every((l) => { const q = qty.get(l.symbol) || 0, need = +o.filled_qty * (o.legs?.length ? (+l.ratio_qty || 1) : 1);
          return l.side === 'sell' ? -q >= need : q >= need; });
        if (!ok) { console.info('take-profit:', `${und}: the contracts that filled aren't held any more, so no closing order was placed`); continue; }
      }
      const net = tpFillNet(o);
      if (net === null || !(Math.abs(net) > 0)) { tpReport(`· ${und} take-profit: the fill price isn't known, so no closing order was placed`, true); continue; }
      const close = tpClosePx(net, t.pct);
      if (net < 0 ? !(close > 0) : false) { tpReport(`· ${und} take-profit: ${t.pct}% of the premium is the whole credit, so no closing order was placed`, true); continue; }
      // a closing order for these contracts already there (placed by this app in another tab, or by hand)
      const syms = new Set(tpLegs(o).map((l) => l.symbol));
      let others = [];
      try { others = (await api.openOrders()) || []; } catch (_) { /* Alpaca refuses a duplicate client_order_id anyway */ }
      if (others.some((x) => x.client_order_id === `tp-${id}`)) continue;          // another tab placed it
      if (others.some((x) => tpLegs(x).some((l) => syms.has(l.symbol) && /_to_close$/.test(l.position_intent || '')))) {
        tpReport(`· ${und} take-profit: an open order already closes these contracts, so no second closing order was placed`, true);
        continue;
      }
      try {
        const res = await api.placeOrder(tpCloseBody(o, close));
        tpReport(`· ${und} take-profit: GTC closing order placed at ${dc(o.order_class === 'mleg' ? close : Math.abs(close), o.order_class === 'mleg')} for ${filled}, ${t.pct}% of the premium (Alpaca status: ${res?.status || 'sent'})`, false);
      } catch (e) {
        if (/client.?order.?id/i.test(e.message || '')) continue;     // another tab placed it first
        tpReport(`· ${und} take-profit: Alpaca rejected the closing order (${e.message}); nothing was placed`, true);
      }
    }
  } finally {
    tpBusy = false;
    tpMark();
    if (tpAgain) { tpAgain = false; setTimeout(() => tpCheck(), 0); }
  }
}
function tpReport(msg, err) {
  console.info('take-profit:', msg);
  $('refreshStatus').textContent = msg;
  $('refreshStatus').classList.toggle('err', !!err);
  if (err || refreshing) return;
  setTimeout(async () => {          // show the new closing order, and keep the message once the refresh is done
    if (refreshing) return;
    await refresh();
    if (!$('refreshStatus').classList.contains('err')) $('refreshStatus').textContent = msg;
  }, 800);
}
// the take-profit badge next to an order's limit price on the report (Orders tab and its cards)
function tpMark() {
  const box = $('report');
  if (!box) return;
  box.querySelectorAll('.xbadge.tp').forEach((b) => b.remove());
  for (const b of box.querySelectorAll('button.ord-edit[data-oid]')) {
    const o = (lastOrders || []).find((x) => x.id === b.dataset.oid);
    const t = o ? tpFor(o) : tpOf(b.dataset.oid);
    if (!t) continue;
    let ref = {};
    try { ref = JSON.parse(b.dataset.ref || '{}'); } catch (_) { /* no reference prices */ }
    if (ref.prefill != null) continue;          // a reference price (natural, estimate), not the limit itself
    const s = document.createElement('span');
    s.className = 'xbadge dn tp';
    s.title = `Take-profit: once this order fills, a GTC closing order at ${t.pct}% of the premium is placed while this app is open ` +
      (o && tpTagOf(o) === t.pct ? 'on a device signed in to this account' : 'in this browser');
    s.textContent = `TP ${t.pct}%`;
    b.after(' ', s);
  }
}

// ------------------------------------------------------------------- recently cancelled orders: Re-place
const legSig = (o) => (o.legs?.length ? o.legs : [o]).map((l) => `${l.symbol}:${l.side}:${l.ratio_qty || 1}`).sort().join(',') + '×' + o.qty;
// Closed orders cancelled since `since`. Alpaca's "after" filters on when an order was submitted, so the first call
// of a page takes the latest 500 closed orders; later calls take only those submitted since shortly before the last
// call, plus the orders open at the last call that aren't open now, one by one (an order placed earlier and
// cancelled since was open then), and keep what the earlier calls found. Kept in this page only, never saved.
let cancelSeen = null;   // { at, open: [ids open at the last call], found: Map id -> cancelled order }
async function cancelledSince(api, open, since) {
  const now = Date.now(), prev = cancelSeen;
  const gone = prev ? prev.open.filter((id) => !open.some((o) => o.id === id)) : [];
  let list;
  if (!prev || gone.length > 20) list = (await api.closedOrders()) || [];
  else {
    list = (await api.closedOrders(new Date(prev.at - 5 * 6e4).toISOString())) || [];
    for (const id of gone) { try { list.push(await api.getOrder(id)); } catch (_) { /* best effort */ } }
  }
  const found = new Map(prev && !(gone.length > 20) ? prev.found : []);
  for (const o of list) if (o && o.id && o.canceled_at) found.set(o.id, o);
  for (const [id, o] of found) if (!(Date.parse(o.canceled_at || '') >= since) || open.some((x) => x.id === id)) found.delete(id);
  cancelSeen = { at: now, open: open.map((o) => o.id), found };
  return [...found.values()];
}
async function recentCancels(api, open) {
  try {
    // cancelled in the last day, whenever it was placed; newest cancel first
    const since = Date.now() - 24 * 3600e3;
    // an order whose cancel Alpaca holds until the market opens ("pending_cancel") is listed too: it can't
    // fill, and it isn't in the report's open orders
    const pending = open.filter((o) => o.status === 'pending_cancel');
    const closed = [...pending, ...(await cancelledSince(api, open, since))
      .sort((a, b) => Date.parse(b.canceled_at) - Date.parse(a.canceled_at))];
    const openSigs = new Set(open.filter((o) => o.status !== 'pending_cancel').map(legSig));
    const seen = new Set(), out = [];
    for (const o of closed) {
      const legs = o.legs?.length ? o.legs : [o];
      if ((o.status !== 'canceled' && o.status !== 'pending_cancel') || o.type !== 'limit' || o.limit_price == null || +o.filled_qty > 0) continue;
      if (!legs.every((l) => OCC.test(l.symbol || ''))) continue;      // option orders only
      const sig = legSig(o);
      if (openSigs.has(sig) || seen.has(sig)) continue;                 // already placed again (or newer copy)
      seen.add(sig);
      out.push(o);
    }
    return out;
  } catch (_) { return []; }
}
function renderCancelled() {
  const box = $('cancelled'), list = box.querySelector('ul');
  list.textContent = '';
  box.hidden = !lastCancelled.length;
  if (!lastCancelled.length) return;
  lastCancelled.forEach((o) => {
    const und = (OCC.exec((o.legs?.[0] || o).symbol) || [])[1];
    const mleg = o.order_class === 'mleg';
    const lim = +o.limit_price;
    const span = document.createElement('li');
    span.textContent = `${und} ${o.qty}× ${legText(o)} at ${dc(mleg ? lim : (o.side === 'sell' ? -lim : lim), true)} ${(o.time_in_force || '').toUpperCase()}${o.status === 'pending_cancel' ? ' (cancel pending until the open)' : ''} `;
    const b = document.createElement('button');
    b.type = 'button'; b.className = 'linkbtn'; b.textContent = 'Re-place…';
    b.onclick = () => openOrderDialog({ id: o.id, ref: {} }, true);
    span.append(b);
    list.append(span);
  });
}

// ------------------------------------------------------------------- charts and touch
// On a touch screen a swipe that starts on a chart scrolls the page: the chart's plot area and axes never see the
// touch, so they can't zoom, pan or hold the page still. A tap (the finger lifts where it landed) shows the tooltip
// at that point instead, and a touch anywhere else hides it. The legend, the toolbar and draggable lines (the
// explorer's limit line) keep their own touch handling. A mouse is untouched.
let chartTouch = null;            // { x, y, at, target } of a finger that landed on a chart's plot area
let tappedChart = null;           // the chart showing a tapped tooltip
document.addEventListener('touchstart', (e) => {
  const drag = e.target instanceof Element ? e.target.closest('.js-plotly-plot .draglayer') : null;
  const chart = drag ? e.target.closest('.js-plotly-plot') : null;
  if (tappedChart && tappedChart !== chart && e.target instanceof Element && !e.target.closest('.js-plotly-plot .modebar')) {
    window.Plotly?.Fx.unhover(tappedChart);
    tappedChart = null;
  }
  if (!drag) { chartTouch = null; return; }
  e.stopPropagation();
  const t = e.touches[0];
  chartTouch = e.touches.length === 1 ? { x: t.clientX, y: t.clientY, at: performance.now(), target: e.target } : null;
}, { capture: true, passive: true });
document.addEventListener('touchend', (e) => {
  const start = chartTouch;
  chartTouch = null;
  if (!start || !start.target.isConnected) return;
  e.preventDefault();                                 // no mouse events after it, which would start a zoom box
  const t = e.changedTouches[0];
  const tap = Math.hypot(t.clientX - start.x, t.clientY - start.y) < 10 && performance.now() - start.at < 600;
  const chart = start.target.closest('.js-plotly-plot');
  if (!tap || !start.target.classList.contains('nsewdrag') || !window.Plotly || !chart) return;
  const subplot = start.target.closest('.draglayer > g')?.getAttribute('class') || 'xy';
  window.Plotly.Fx.hover(chart, { clientX: t.clientX, clientY: t.clientY, target: start.target }, subplot);
  tappedChart = chart;
}, { capture: true, passive: false });

// ------------------------------------------------------------------- scrollable tables and the wheel
// While the wheel is scrolling the page, a scrollable table that comes under the pointer doesn't take the
// wheel straight away: the page keeps scrolling until the pointer has been over that table for half a second,
// or the wheel has paused for half a second. Once a table has the wheel, it keeps it only while the pointer is
// on it and it can still scroll that way: the moment the pointer leaves it (or it reaches its end), the page
// scrolls again. Applies to every scroll box holding a table, on every tab.
const WHEEL_HANDOVER_MS = 500;
let pageWheelAt = -Infinity;      // last wheel step that scrolled the page
let wheelAt = -Infinity;          // last wheel step of any kind
let wheelBox = null, wheelBoxSince = 0;   // the table scroll box under the pointer, and since when
let capturedBox = null;           // the table that has the wheel; let go when the pointer leaves it
let releasedBox = null;           // a table just let go, that the browser may still be sending this run of steps to
let pageGlide = null;             // { left, top, until }: where the page is gliding to for steps scrolled here
function canScroll(el, dx, dy) {
  const cs = getComputedStyle(el);
  if (dy) {
    if (!/(auto|scroll)/.test(cs.overflowY) || el.scrollHeight <= el.clientHeight + 1) return false;
    return dy < 0 ? el.scrollTop > 0 : el.scrollTop + el.clientHeight < el.scrollHeight - 1;
  }
  if (!/(auto|scroll)/.test(cs.overflowX) || el.scrollWidth <= el.clientWidth + 1) return false;
  return dx < 0 ? el.scrollLeft > 0 : el.scrollLeft + el.clientWidth < el.scrollWidth - 1;
}
function isTableBox(el) {
  const cs = getComputedStyle(el);
  return /(auto|scroll)/.test(cs.overflowY + cs.overflowX) && !!el.querySelector('table');
}
function releaseTable() {
  if (!capturedBox) return;
  capturedBox.removeEventListener('mouseleave', releaseTable);
  releasedBox = capturedBox;
  capturedBox = null;
}
// scroll the page by one wheel step here, instead of leaving the step to the browser
function scrollPageBy(e, dx, dy, now) {
  e.preventDefault();
  const se = document.scrollingElement || document.documentElement;
  const coarse = e.deltaMode !== 0 || Math.abs(dx + dy) >= 50;   // a mouse-wheel notch, not a touchpad's fine steps
  if (!coarse) { pageGlide = null; scrollBy(dx, dy); return; }
  const gliding = pageGlide && now < pageGlide.until;
  const left = Math.max(0, Math.min(se.scrollWidth - innerWidth, (gliding ? pageGlide.left : scrollX) + dx));
  const top = Math.max(0, Math.min(se.scrollHeight - innerHeight, (gliding ? pageGlide.top : scrollY) + dy));
  pageGlide = { left, top, until: now + 350 };
  scrollTo({ left, top, behavior: 'smooth' });
}
window.addEventListener('wheel', (e) => {
  if (e.ctrlKey || e.defaultPrevented) return;              // pinch / ctrl-zoom: leave alone
  const now = performance.now();
  const unit = e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? innerHeight : 1;
  let dx = e.deltaX * unit, dy = e.deltaY * unit;
  if (Math.abs(dy) >= Math.abs(dx)) dx = 0; else dy = 0;    // the axis the step is mostly along
  if (!dx && !dy) return;
  if (now - wheelAt >= WHEEL_HANDOVER_MS) releasedBox = null;   // a new run of steps: the browser starts afresh
  wheelAt = now;
  // the table box under the pointer (if any), and whether something inside the page would take this step
  let box = null, taker = null;
  for (let el = e.target instanceof Element ? e.target : null; el && el !== document.body && el !== document.documentElement; el = el.parentElement) {
    if (!box && isTableBox(el)) box = el;
    if (!taker && canScroll(el, dx, dy)) taker = el;
    if (box && taker) break;
  }
  if (box !== wheelBox) { wheelBox = box; wheelBoxSince = now; }
  if (capturedBox && capturedBox !== box) releaseTable();   // in case the leave went unseen
  const toTable = taker && box && box.contains(taker);
  if (toTable && (box === capturedBox || now - pageWheelAt >= WHEEL_HANDOVER_MS || now - wheelBoxSince >= WHEEL_HANDOVER_MS)) {
    if (box !== capturedBox) {                               // the table takes the wheel, until the pointer leaves it
      releaseTable();
      capturedBox = box;
      box.addEventListener('mouseleave', releaseTable);
    }
    releasedBox = null;
    return;
  }
  pageWheelAt = now;
  if (toTable || (box && box === capturedBox) || (releasedBox && !taker)) { scrollPageBy(e, dx, dy, now); return; }   // the page's step: make sure the table can't keep it
  pageGlide = null;                                          // the page (or a non-table box) scrolls as usual
}, { capture: true, passive: false });
// The same rule for a finger: a swipe that starts on a table while the page is still scrolling (or within half a
// second of it) scrolls the page, by taking the table's vertical scrolling away until the finger lifts. A swipe that
// starts once the page has been still for half a second scrolls the table. Sideways swipes always reach the table.
let pageScrollAt = -Infinity;     // last time the page itself scrolled (a finger, its glide, or the wheel)
addEventListener('scroll', (e) => { if (e.target === document) pageScrollAt = performance.now(); }, { passive: true, capture: true });
let heldBox = null;               // the table whose vertical scrolling is off for this swipe
function freeTable() {
  if (!heldBox) return;
  heldBox.style.overflowY = '';
  heldBox = null;
}
document.addEventListener('touchstart', (e) => {
  freeTable();
  if (e.touches.length !== 1 || performance.now() - pageScrollAt >= WHEEL_HANDOVER_MS) return;
  for (let el = e.target instanceof Element ? e.target : null; el && el !== document.body; el = el.parentElement) {
    if (isTableBox(el)) {
      if (el.scrollHeight > el.clientHeight + 1) { heldBox = el; el.style.overflowY = 'hidden'; }
      return;
    }
  }
}, { capture: true, passive: true });
for (const ev of ['touchend', 'touchcancel']) document.addEventListener(ev, (e) => { if (!e.touches.length) freeTable(); }, { capture: true, passive: true });
