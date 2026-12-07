// US market hours, in one place: the NYSE calendar (holidays and early closes), the regular session, and the stock
// sessions around it, including the 23/5 overnight session (since Sunday, December 6, 2026: see AGENTS.md). Every
// session time the web app uses comes from here; the engine has the same rules in engine/src/hours.rs.
//
//   Overnight    20:00 to 4:00   the evening before a trading day (Sunday to Thursday); counts as the next day
//   Pre-market   4:00 to 9:30
//   Regular      9:30 to 16:00   13:00 on early-close days; the only session options trade in
//   After hours  16:00 to 20:00
//
// Times are minutes after midnight New York (`min`), New York days are 'YYYY-MM-DD' (`day`), instants are ms.

export const PRE_OPEN = 4 * 60, REGULAR_OPEN = 9 * 60 + 30, REGULAR_CLOSE = 16 * 60, EARLY_CLOSE = 13 * 60, AFTER_CLOSE = 20 * 60;
/** Minutes after a close that option quotes can still change: the indicative feed runs 15 minutes late, and some
 *  index and ETF options trade to 16:15. */
export const OPTIONS_SETTLE = 15;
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
/** Whether options trade at `ms` (the regular session). */
export const optionsOpen = (ms = Date.now()) => stockSession(ms) === 'regular';
/** The trading day a stock print at `ms` counts toward: the overnight session's evening prints count as the next day. */
export const tradingDayOf = (ms) => (nyMin(ms) >= AFTER_CLOSE ? nextTradingDayOrSelf(addDays(nyDay(ms), 1)) : nyDay(ms));
const nextTradingDayOrSelf = (day) => (isTradingDay(day) ? day : nextTradingDay(day));
/** Whether `ms` is within `settle` minutes after a regular-session close (16:00, or 13:00 on early-close days). */
export function justClosed(ms = Date.now(), settle = OPTIONS_SETTLE) {
  const day = nyDay(ms), m = nyMin(ms);
  if (!isTradingDay(day)) return false;
  const close = isEarlyClose(day) ? EARLY_CLOSE : REGULAR_CLOSE;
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
