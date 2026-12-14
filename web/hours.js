// US market hours, in one place: the NYSE calendar (holidays and early closes), the regular session, and the stock
// sessions around it, including the 23/5 overnight session (since Sunday, December 6, 2026: see AGENTS.md). Every
// session time the web app uses comes from here; the engine has the same rules in engine/src/hours.rs.
//
//   Overnight    20:00 to 4:00   the evening before a trading day (Sunday to Thursday); counts as the next day
//   Pre-market   4:00 to 9:30
//   Regular      9:30 to 16:00   13:00 on early-close days
//   After hours  16:00 to 20:00
//
// Options trade in the regular session (to 16:15 for the late-close ETFs), and, for Alpaca's designated underliers,
// in two extended sessions (since December 2026: see AGENTS.md):
//
//   Early Morning  7:30 to 9:25    then nothing trades until 9:30
//   After Hours    16:00 to 16:15  13:00 to 13:15 on early-close days; the designated ETFs already trade then
//
// Times are minutes after midnight New York (`min`), New York days are 'YYYY-MM-DD' (`day`), instants are ms.

export const PRE_OPEN = 4 * 60, REGULAR_OPEN = 9 * 60 + 30, REGULAR_CLOSE = 16 * 60, EARLY_CLOSE = 13 * 60, AFTER_CLOSE = 20 * 60;
/** Minutes after a close that option quotes can still change: the indicative feed runs 15 minutes late, and some
 *  index and ETF options trade to 16:15. */
export const OPTIONS_SETTLE = 15;
/** The options Early Morning session (7:30 to 9:25), and how long the options After Hours session (and the late-close
 *  ETFs' regular session) runs past the close, in minutes. */
export const OPTIONS_EARLY_OPEN = 7 * 60 + 30, OPTIONS_EARLY_CLOSE = 9 * 60 + 25, OPTIONS_LATE = 15;
/** How late the full (SIP) feed is on free plans: its last 15 minutes can't be queried. */
export const SIP_DELAY_MS = 16 * 60e3;

const dayFmt = new Intl.DateTimeFormat('en-CA', { timeZone: 'America/New_York', year: 'numeric', month: '2-digit', day: '2-digit' });
const hmFmt = new Intl.DateTimeFormat('en-GB', { timeZone: 'America/New_York', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' });
/** The New York day of an instant, 'YYYY-MM-DD'. */
export const nyDay = (ms) => dayFmt.format(new Date(ms));
/** Minutes after midnight New York of an instant. */
export const nyMin = (ms) => { const [h, m] = hmFmt.format(new Date(ms)).split(':').map(Number); return (h % 24) * 60 + m; };
/** The instant of New York wall-clock time `hm` ('HH:MM', or minutes after midnight) on New York day `day`. */
export function nyAt(day, hm) {
  const mins = typeof hm === 'number' ? hm : hm.split(':').map(Number).reduce((h, m) => h * 60 + m);
  const t = Date.parse(`${day}T00:00:00Z`) + mins * 6e4 + 5 * 36e5;     // as if EST
  let diff = mins - nyMin(t);
  if (diff > 720) diff -= 1440; else if (diff < -720) diff += 1440;
  return t + diff * 6e4;
}
const addDays = (day, n) => { const d = new Date(day + 'T12:00:00Z'); d.setUTCDate(d.getUTCDate() + n); return d.toISOString().slice(0, 10); };
const ymd = (y, m, d) => `${y}-${String(m).padStart(2, '0')}-${String(d).padStart(2, '0')}`;
const wdOf = (day) => new Date(day + 'T12:00:00Z').getUTCDay();       // 0 Sunday .. 6 Saturday

// ---------------------------------------------------------------------------------------- NYSE calendar
function easter(y) {
  const a = y % 19, b = Math.floor(y / 100), c = y % 100, d = Math.floor(b / 4), e = b % 4, g = Math.floor((8 * b + 13) / 25);
  const h = (19 * a + b - d - g + 15) % 30, i = Math.floor(c / 4), k = c % 4, l = (32 + 2 * e + 2 * i - h - k) % 7;
  const m = Math.floor((a + 11 * h + 22 * l) / 451);
  return ymd(y, Math.floor((h + l - 7 * m + 114) / 31), ((h + l - 7 * m + 114) % 31) + 1);
}
// the n-th weekday `wd` (0 Monday .. 6 Sunday) of a month, and the month's last one
const nthWeekday = (y, mo, wd, n) => { const first = ymd(y, mo, 1), off = (wd + 7 - ((wdOf(first) + 6) % 7)) % 7; return addDays(first, off + 7 * (n - 1)); };
const lastWeekday = (y, mo, wd) => { const last = addDays(mo === 12 ? ymd(y + 1, 1, 1) : ymd(y, mo + 1, 1), -1); return addDays(last, -(((wdOf(last) + 6) % 7) + 7 - wd) % 7); };
const observed = (day) => { const w = wdOf(day); return w === 6 ? addDays(day, -1) : w === 0 ? addDays(day, 1) : day; };
const holCache = new Map();
/** NYSE full-day holidays of a year ('YYYY-MM-DD'), as engine/src/hours.rs counts them. */
export function holidays(y) {
  if (!holCache.has(y)) {
    const hs = [nthWeekday(y, 1, 0, 3), nthWeekday(y, 2, 0, 3), addDays(easter(y), -2), lastWeekday(y, 5, 0), observed(ymd(y, 7, 4)),
      nthWeekday(y, 9, 0, 1), nthWeekday(y, 11, 3, 4), observed(ymd(y, 12, 25))];
    if (wdOf(ymd(y, 1, 1)) !== 6) hs.push(observed(ymd(y, 1, 1)));
    if (y >= 2022) hs.push(observed(ymd(y, 6, 19)));
    holCache.set(y, new Set(hs));
  }
  return holCache.get(y);
}
/** Whether the market trades on New York day `day` (a weekday that isn't an NYSE holiday). */
export function isTradingDay(day) {
  const w = wdOf(day);
  return w !== 0 && w !== 6 && !holidays(+day.slice(0, 4)).has(day);
}
/** NYSE early-close days (13:00): the day after Thanksgiving, and Christmas Eve and July 3 when they trade. */
export function isEarlyClose(day) {
  if (!isTradingDay(day)) return false;
  const y = +day.slice(0, 4);
  return day === addDays(nthWeekday(y, 11, 3, 4), 1) || day.slice(5) === '12-24' || day.slice(5) === '07-03';
}
/** The trading day after `day`. */
export function nextTradingDay(day) {
  let d = addDays(day, 1);
  while (!isTradingDay(d)) d = addDays(d, 1);
  return d;
}
/** The trading day before `day`. */
export function prevTradingDay(day) {
  let d = addDays(day, -1);
  while (!isTradingDay(d)) d = addDays(d, -1);
  return d;
}
/** Trading days after `from` up to and including `to` (0 when `to` <= `from`). */
export function tradingDaysBetween(from, to) {
  let n = 0;
  for (let d = addDays(from, 1); d <= to; d = addDays(d, 1)) if (isTradingDay(d)) n++;
  return n;
}
/** The regular session's open (9:30) and usual close (16:00) on `day`, as instants. */
export const regularOpen = (day) => nyAt(day, REGULAR_OPEN);
export const regularClose = (day) => nyAt(day, REGULAR_CLOSE);
/** The regular session's actual close on `day`: 13:00 on early-close days. */
export const sessionClose = (day) => nyAt(day, isEarlyClose(day) ? EARLY_CLOSE : REGULAR_CLOSE);
/** The open (9:30) of the latest regular session whose first minutes can be had on any feed at `ms` (the full feed's
 *  come 16 minutes late, plus a few minutes' margin): where that session's 1-minute bars start. */
export function latestSessionOpen(ms = Date.now()) {
  let day = nyDay(ms);
  while (!isTradingDay(day) || ms < regularOpen(day) + SIP_DELAY_MS + 5 * 6e4) day = prevTradingDay(day);
  return regularOpen(day);
}
/** The next regular session's open after `ms` (the engine's hours::next_open). */
export function nextRegularOpen(ms = Date.now()) {
  let day = nyDay(ms);
  if (ms >= regularOpen(day)) day = addDays(day, 1);
  while (!isTradingDay(day)) day = addDays(day, 1);
  return regularOpen(day);
}
/** When an option expiring on `exp` stops trading: the regular close, 16:00 New York (early closes aren't applied,
 *  so every price stays as it was). */
export const expClose = (exp) => regularClose(exp);

// ---------------------------------------------------------------------------------------- sessions
/** Whether an instant's time of day is in the regular session's hours (9:30 to 16:00), any day. */
export const inRegularHours = (ms) => { const m = nyMin(ms); return m >= REGULAR_OPEN && m < REGULAR_CLOSE; };
/** Whether an instant's time of day is in the 4:00 to 20:00 span (pre-market, regular and after hours), any day. */
export const inExtendedHours = (ms) => { const m = nyMin(ms); return m >= PRE_OPEN && m < AFTER_CLOSE; };
/** The stock session trading at `ms`: 'overnight' | 'pre' | 'regular' | 'after', or null when nothing trades
 *  (Friday 20:00 to Sunday 20:00, and around holidays). */
export function stockSession(ms = Date.now()) {
  const day = nyDay(ms), m = nyMin(ms);
  if (m >= AFTER_CLOSE) return isTradingDay(addDays(day, 1)) ? 'overnight' : null;
  if (!isTradingDay(day)) return null;
  if (m < PRE_OPEN) return 'overnight';
  if (m < REGULAR_OPEN) return 'pre';
  return m < (isEarlyClose(day) ? EARLY_CLOSE : REGULAR_CLOSE) ? 'regular' : 'after';
}
/** Whether any stock session trades at `ms`. */
export const stockLive = (ms = Date.now()) => stockSession(ms) !== null;
/** Whether options trade at `ms`: with an underlying, in any session its options trade in (optionsSession);
 *  without one, in the regular session. */
export const optionsOpen = (ms = Date.now(), und = null) => (und ? optionsSession(ms, und) !== null : stockSession(ms) === 'regular');
/** The trading day a stock print at `ms` counts toward: the overnight session's evening prints count as the next day. */
export const tradingDayOf = (ms) => (nyMin(ms) >= AFTER_CLOSE ? nextTradingDayOrSelf(addDays(nyDay(ms), 1)) : nyDay(ms));
const nextTradingDayOrSelf = (day) => (isTradingDay(day) ? day : nextTradingDay(day));
/** Whether `ms` is within `settle` minutes after a regular-session close (16:00, or 13:00 on early-close days); with
 *  an underlying, after the last session its options trade in that day (15 minutes later when they trade after the
 *  close). */
export function justClosed(ms = Date.now(), settle = OPTIONS_SETTLE, und = null) {
  const day = nyDay(ms), m = nyMin(ms);
  if (!isTradingDay(day)) return false;
  const close = (isEarlyClose(day) ? EARLY_CLOSE : REGULAR_CLOSE) + (und && (optionsLateClose(und) || optionsExtended(und)) ? OPTIONS_LATE : 0);
  return m >= close && m < close + settle;
}
/** The next instant after `ms` at which a stock session starts trading (now, when one is trading). */
export function nextStockOpen(ms = Date.now()) {
  if (stockLive(ms)) return ms;
  // nothing trades: the next session is the overnight one at 20:00 before the next trading day
  let day = nyDay(ms);
  if (nyMin(ms) >= AFTER_CLOSE) day = addDays(day, 1);
  while (!isTradingDay(day)) day = addDays(day, 1);
  return nyAt(addDays(day, -1), AFTER_CLOSE);
}
/** The next instant at or after `ms` at which the overnight session trades (`ms` itself while it does): 20:00 the
 *  evening before a trading day. */
export function nextOvernightOpen(ms = Date.now()) {
  if (stockSession(ms) === 'overnight') return ms;
  let day = nyDay(ms);
  while (!(nyAt(day, AFTER_CLOSE) > ms && isTradingDay(addDays(day, 1)))) day = addDays(day, 1);
  return nyAt(day, AFTER_CLOSE);
}
/** Whether no stock traded at any time from `from` to `to` (ms): bars and prices downloaded at `from` (complete to
 *  `from`) are still complete at `to`. */
export const stocksQuietBetween = (from, to) => !stockLive(from) && nextStockOpen(from) > to;

// ---------------------------------------------------------------------------------------- options sessions
// Which underliers' options trade outside the regular session. Alpaca marks them on its asset records: the
// attribute has_options_extended_hours (the Early Morning and After Hours sessions) and options_late_close (the
// regular session runs to 16:15). These lists are what Alpaca listed when the sessions launched, in December 2026;
// once the page has Alpaca's own list of optionable assets, setOptionsHours replaces them with it. To change the
// built-in lists, edit the symbols here.
const EXTENDED_DEFAULT = 'AAPL AMD AMZN AVGO BABA BAC F GLD GOOG GOOGL HOOD INTC IWM META MRVL MSFT MU NFLX NOK NVDA ORCL PFE PLTR QQQ SNDK SPY TSLA TSM XLF';
const LATE_CLOSE_DEFAULT = 'DBA DBB DBC DBO DIA DRAM EEM EFA EWY EWZ FXI GLD HYG IBIT IEF IVV IWM IWN IWO IYR KBE KRE KWEB LQD MDY MOO OEF QQQ ' +
  'RSP SLV SMH SOXL SOXX SPY SVIX SVXY TIP TLT UNG UUP UVIX UVXY VIXM VIXY VOO VXX VXZ XHB XLB XLC XLE XLF XLI XLK XLP XLRE XLU XLV XLY XME XOP XRT';
let extendedSet = new Set(EXTENDED_DEFAULT.split(' ')), lateSet = new Set(LATE_CLOSE_DEFAULT.split(' '));
/** Takes Alpaca's asset records of every optionable symbol (GET /v2/assets with attributes=has_options) as the lists
 *  of underliers whose options trade outside the regular session. An empty or failed download changes nothing. */
export function setOptionsHours(assets) {
  const list = [...(assets || [])].filter((a) => a?.symbol && Array.isArray(a.attributes));
  if (!list.length) return;
  extendedSet = new Set(list.filter((a) => a.attributes.includes('has_options_extended_hours')).map((a) => a.symbol));
  lateSet = new Set(list.filter((a) => a.attributes.includes('options_late_close')).map((a) => a.symbol));
}
/** The underliers whose options trade in the Early Morning and After Hours sessions, sorted. */
export const optionsExtendedList = () => [...extendedSet].sort();
/** Whether `und`'s options trade in the Early Morning and After Hours sessions. */
export const optionsExtended = (und) => extendedSet.has(und);
/** Whether `und`'s options trade in the regular session until 16:15 (13:15 on early-close days). */
export const optionsLateClose = (und) => lateSet.has(und);
/** The session `und`'s options trade in at `ms`: 'early' (7:30 to 9:25), 'regular' (9:30 to the close, 15 minutes
 *  later for the late-close ETFs), 'after' (15 minutes after the close, for the designated stocks), or null. */
export function optionsSession(ms, und) {
  const day = nyDay(ms), m = nyMin(ms);
  if (!isTradingDay(day)) return null;
  const close = isEarlyClose(day) ? EARLY_CLOSE : REGULAR_CLOSE, late = optionsLateClose(und), ext = optionsExtended(und);
  if (m >= REGULAR_OPEN && m < close + (late ? OPTIONS_LATE : 0)) return 'regular';
  if (!ext) return null;
  if (m >= OPTIONS_EARLY_OPEN && m < OPTIONS_EARLY_CLOSE) return 'early';
  return m >= close && m < close + OPTIONS_LATE ? 'after' : null;
}
/** The next instant at or after `ms` at which `und`'s options trade (`ms` itself while they do). */
export function nextOptionsOpen(ms, und) {
  if (optionsSession(ms, und) !== null) return ms;
  const first = optionsExtended(und) ? OPTIONS_EARLY_OPEN : REGULAR_OPEN;
  let day = nyDay(ms);
  // later today: the regular open after the Early Morning session's 9:25 to 9:30 pause, or the first session
  if (isTradingDay(day) && nyMin(ms) < REGULAR_OPEN) return nyAt(day, nyMin(ms) < first ? first : REGULAR_OPEN);
  do day = addDays(day, 1); while (!isTradingDay(day));
  return nyAt(day, first);
}
