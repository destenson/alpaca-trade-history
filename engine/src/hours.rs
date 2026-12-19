//! US market hours, in one place: the NYSE calendar (holidays and early closes), the regular session, and the
//! stock sessions around it, including the 23/5 overnight session (since Sunday, December 6, 2026: see AGENTS.md).
//! Every session time the engine uses comes from here. All times are New York wall-clock times.
//!
//! | Session     | Hours (ET)          | Notes                                                                       |
//! |-------------|---------------------|-----------------------------------------------------------------------------|
//! | Overnight   | 20:00 to 4:00       | Sunday to Thursday evenings (before a trading day); counts as the next day   |
//! | Pre-market  | 4:00 to 9:30        |                                                                             |
//! | Regular     | 9:30 to 16:00       | 13:00 on early-close days                                                   |
//! | After hours | 16:00 to 20:00      |                                                                             |
//!
//! Options trade in the regular session (to 16:15 for the late-close ETFs) and, for Alpaca's designated underliers
//! (since December 2026: see AGENTS.md), in two extended sessions; the web app's `hours.js` keeps the lists of
//! which underliers these are.
//!
//! | Options session | Hours (ET)     | Notes                                                                    |
//! |-----------------|----------------|--------------------------------------------------------------------------|
//! | Early Morning   | 7:30 to 9:25   | nothing trades 9:25 to 9:30                                              |
//! | After Hours     | 16:00 to 16:15 | 13:00 to 13:15 on early-close days; the designated ETFs' regular session |

use std::collections::HashMap;

use chrono::{Datelike, Duration, NaiveDate, NaiveTime, Timelike, Weekday};

use crate::util::{from_ny, from_ny_naive, ny_date, to_ny, Ts};

/// Regular session (stocks and options): 9:30 to 16:00 New York.
pub const REGULAR_OPEN: (u32, u32) = (9, 30);
pub const REGULAR_CLOSE: (u32, u32) = (16, 0);
/// Early-close days end the regular session at 13:00.
pub const EARLY_CLOSE: (u32, u32) = (13, 0);
/// Stocks' extended hours: pre-market from 4:00, after hours to 20:00; the overnight session runs 20:00 to 4:00.
pub const PRE_OPEN: (u32, u32) = (4, 0);
pub const AFTER_CLOSE: (u32, u32) = (20, 0);

pub fn open_time() -> NaiveTime {
    NaiveTime::from_hms_opt(REGULAR_OPEN.0, REGULAR_OPEN.1, 0).unwrap()
}
pub fn close_time() -> NaiveTime {
    NaiveTime::from_hms_opt(REGULAR_CLOSE.0, REGULAR_CLOSE.1, 0).unwrap()
}
/// The regular session's open on day `d` (a time, whether or not `d` trades).
pub fn regular_open(d: NaiveDate) -> Ts {
    from_ny(d, REGULAR_OPEN.0, REGULAR_OPEN.1, 0)
}
/// The regular session's usual close (16:00) on day `d`.
pub fn regular_close(d: NaiveDate) -> Ts {
    from_ny(d, REGULAR_CLOSE.0, REGULAR_CLOSE.1, 0)
}
/// Whether the time of day of `t` falls in the regular session's hours (9:30 to 16:00 New York), any day.
pub fn in_regular_hours(t: &Ts) -> bool {
    let n = to_ny(t).time();
    n >= open_time() && n < close_time()
}
/// Length of a full regular session in hours.
pub const REGULAR_HOURS: f64 = 6.5;

/// NYSE early-close days (13:00): the day after Thanksgiving, and Christmas Eve and July 3 when they're trading
/// days.
pub fn is_early_close(d: NaiveDate) -> bool {
    if !is_trading_day(d) {
        return false;
    }
    let y = d.year();
    d == nth_weekday(y, 11, 3, 4) + Duration::days(1)
        || (d.month() == 12 && d.day() == 24)
        || (d.month() == 7 && d.day() == 3)
}
/// The regular session's actual close on trading day `d`: 13:00 on early-close days, else 16:00.
pub fn session_close(d: NaiveDate) -> Ts {
    if is_early_close(d) { from_ny(d, EARLY_CLOSE.0, EARLY_CLOSE.1, 0) } else { regular_close(d) }
}
/// The trading day after `d`.
pub fn next_trading_day(d: NaiveDate) -> NaiveDate {
    let mut x = d + Duration::days(1);
    while !is_trading_day(x) {
        x += Duration::days(1);
    }
    x
}

/// The time between two instants as a stock forecast counts it (``kalman::Pace::moves``): the trading time of the
/// regular sessions in it (``days``, in full sessions of 6.5 hours) and the breaks between sessions it crosses, an
/// overnight break between consecutive weekdays (``nights``) and a longer one over a weekend or holiday
/// (``weekends``) counted apart. A break under way at the start counts as the share of its clock time still ahead,
/// and a break counts once the next session opens, so a span ending at an open takes in the whole gap.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Span {
    pub days: f64,
    pub nights: f64,
    pub weekends: f64,
    /// ``days`` split by the part of the session it falls in (``tod_edges``), in full sessions
    pub slots: [f64; TOD_SLOTS],
}

/// How many parts of the session the stock's time-of-day pace is kept for (``tod_edges``).
pub const TOD_SLOTS: usize = 20;

/// The parts of a session the stock's pace is told apart by, as minutes from its open, for a session of ``len``
/// minutes: 5 minutes at a time over the first half hour and the last 10 minutes, where the pace changes fastest
/// (the open's first minutes and the closing auction), and half hours in between (the last one up to 10 minutes
/// before the close, shorter on an early close).
pub fn tod_edges(len: i64) -> [i64; TOD_SLOTS + 1] {
    const FROM_OPEN: [i64; TOD_SLOTS - 2] = [0, 5, 10, 15, 20, 25, 30, 60, 90, 120, 150, 180, 210, 240, 270, 300, 330, 360];
    let mut e = [0; TOD_SLOTS + 1];
    for (k, m) in FROM_OPEN.iter().enumerate() {
        e[k] = (*m).min(len - 10).max(0);
    }
    e[TOD_SLOTS - 2] = (len - 10).max(0);
    e[TOD_SLOTS - 1] = (len - 5).max(0);
    e[TOD_SLOTS] = len.max(0);
    e
}

/// The part of a session of ``len`` minutes (``tod_edges``) that the minute ``mins`` after its open falls in.
pub fn tod_slot(mins: i64, len: i64) -> usize {
    let e = tod_edges(len);
    (0..TOD_SLOTS).rev().find(|&k| mins >= e[k] && e[k + 1] > e[k]).unwrap_or(0)
}

/// The ``Span`` from ``from`` to ``to`` (empty when ``to`` isn't later).
pub fn span(from: &Ts, to: &Ts) -> Span {
    let mut s = Span::default();
    if to <= from {
        return s;
    }
    // from the last trading day before ``from``'s, so a break under way at ``from`` is counted
    let mut d = ny_date(from) - Duration::days(1);
    while !is_trading_day(d) {
        d -= Duration::days(1);
    }
    loop {
        let (open, close) = (regular_open(d), session_close(d));
        if open >= *to {
            break;
        }
        let (a, b) = (open.max(*from), close.min(*to));
        if b > a {
            s.days += (b - a).num_seconds() as f64 / (REGULAR_HOURS * 3600.0);
            // the same time by part of the session
            let (x0, x1) = ((a - open).num_seconds() as f64, (b - open).num_seconds() as f64);
            let e = tod_edges((close - open).num_minutes());
            for (k, slot) in s.slots.iter_mut().enumerate() {
                let (s0, s1) = (e[k] as f64 * 60.0, e[k + 1] as f64 * 60.0);
                let o = x1.min(s1) - x0.max(s0);
                if o > 0.0 {
                    *slot += o / (REGULAR_HOURS * 3600.0);
                }
            }
        }
        let n = next_trading_day(d);
        let next = regular_open(n);
        if next > *to {
            break;
        }
        if next > *from {
            let share = ((next - close.max(*from)).num_seconds() as f64 / (next - close).num_seconds() as f64).min(1.0);
            if (n - d).num_days() > 1 { s.weekends += share } else { s.nights += share }
        }
        d = n;
    }
    s
}

/// Which stock session is trading at `t`, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session {
    Overnight,
    Pre,
    Regular,
    After,
}
/// The stock session trading at `t`: the overnight session runs from 20:00 the evening before a trading day to
/// 4:00 on it (so Sunday to Thursday evenings, and not into a holiday); pre-market, regular and after hours on
/// trading days (the regular session ends at 13:00 on early-close days, then after hours run to 20:00).
pub fn stock_session(t: &Ts) -> Option<Session> {
    let l = to_ny(t);
    let (d, m) = (l.date(), l.hour() * 60 + l.minute());
    let hm = |x: (u32, u32)| x.0 * 60 + x.1;
    if m >= hm(AFTER_CLOSE) {
        // the overnight session into the next trading day starts at 20:00 the evening before it (Sunday evenings
        // and holiday evenings included); none runs into a weekend or a holiday
        return if is_trading_day(d + Duration::days(1)) { Some(Session::Overnight) } else { None };
    }
    if !is_trading_day(d) {
        return None;
    }
    if m < hm(PRE_OPEN) {
        return Some(Session::Overnight);
    }
    if m < hm(REGULAR_OPEN) {
        return Some(Session::Pre);
    }
    let close = if is_early_close(d) { hm(EARLY_CLOSE) } else { hm(REGULAR_CLOSE) };
    if m < close { Some(Session::Regular) } else { Some(Session::After) }
}
/// Whether any stock session trades at `t` (regular, extended or overnight).
pub fn stock_live(t: &Ts) -> bool {
    stock_session(t).is_some()
}
/// Whether options trade at `t`: the regular session of a trading day.
pub fn options_open(t: &Ts) -> bool {
    stock_session(t) == Some(Session::Regular)
}
/// The options Early Morning session (designated underliers): 7:30 to 9:25 New York.
pub const OPTIONS_EARLY_OPEN: (u32, u32) = (7, 30);
pub const OPTIONS_EARLY_CLOSE: (u32, u32) = (9, 25);
/// Minutes past the close that the options After Hours session (and the late-close ETFs' regular session) runs.
pub const OPTIONS_LATE: u32 = 15;
/// Which options session is trading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionsSession {
    Early,
    Regular,
    After,
}
/// The session an underlying's options trade in at `t`: `extended` when they trade in the Early Morning and After
/// Hours sessions (Alpaca's has_options_extended_hours), `late_close` when their regular session runs 15 minutes
/// past the close (options_late_close).
pub fn options_session(t: &Ts, extended: bool, late_close: bool) -> Option<OptionsSession> {
    let l = to_ny(t);
    let (d, m) = (l.date(), l.hour() * 60 + l.minute());
    if !is_trading_day(d) {
        return None;
    }
    let hm = |x: (u32, u32)| x.0 * 60 + x.1;
    let close = if is_early_close(d) { hm(EARLY_CLOSE) } else { hm(REGULAR_CLOSE) };
    if m >= hm(REGULAR_OPEN) && m < close + if late_close { OPTIONS_LATE } else { 0 } {
        return Some(OptionsSession::Regular);
    }
    if !extended {
        return None;
    }
    if m >= hm(OPTIONS_EARLY_OPEN) && m < hm(OPTIONS_EARLY_CLOSE) {
        return Some(OptionsSession::Early);
    }
    if m >= close && m < close + OPTIONS_LATE { Some(OptionsSession::After) } else { None }
}
/// The New York date `t` falls on.
pub fn day_of(t: &Ts) -> NaiveDate {
    ny_date(t)
}

/// When an option expiring on `d` stops trading: the regular close (16:00 New York; early closes aren't applied here,
/// so every price stays as it was).
pub fn expiry_time(d: NaiveDate) -> Ts {
    regular_close(d)
}

// ---------------------------------------------------------------------------------- calendar
fn easter(y: i32) -> NaiveDate {
    let (a, b, c) = (y % 19, y / 100, y % 100);
    let (d, e) = (b / 4, b % 4);
    let g = (8 * b + 13) / 25;
    let h = (19 * a + b - d - g + 15) % 30;
    let (i, k) = (c / 4, c % 4);
    let l = (32 + 2 * e + 2 * i - h - k) % 7;
    let m = (a + 11 * h + 22 * l) / 451;
    let month = (h + l - 7 * m + 114) / 31;
    NaiveDate::from_ymd_opt(y, month as u32, ((h + l - 7 * m + 114) % 31 + 1) as u32).unwrap()
}

fn nth_weekday(y: i32, month: u32, wd: u32, n: u32) -> NaiveDate {
    let d = NaiveDate::from_ymd_opt(y, month, 1).unwrap();
    let off = (wd + 7 - d.weekday().num_days_from_monday()) % 7;
    d + Duration::days((off + 7 * (n - 1)) as i64)
}

fn last_weekday(y: i32, month: u32, wd: u32) -> NaiveDate {
    let next = if month == 12 { NaiveDate::from_ymd_opt(y + 1, 1, 1) } else { NaiveDate::from_ymd_opt(y, month + 1, 1) }.unwrap();
    let d = next - Duration::days(1);
    d - Duration::days(((d.weekday().num_days_from_monday() + 7 - wd) % 7) as i64)
}

fn observed(d: NaiveDate) -> NaiveDate {
    match d.weekday() {
        Weekday::Sat => d - Duration::days(1),
        Weekday::Sun => d + Duration::days(1),
        _ => d,
    }
}

pub fn nyse_holidays(y: i32) -> Vec<NaiveDate> {
    let ymd = |m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
    let mut hs = vec![
        nth_weekday(y, 1, 0, 3),
        nth_weekday(y, 2, 0, 3),
        easter(y) - Duration::days(2),
        last_weekday(y, 5, 0),
        observed(ymd(7, 4)),
        nth_weekday(y, 9, 0, 1),
        nth_weekday(y, 11, 3, 4),
        observed(ymd(12, 25)),
    ];
    if ymd(1, 1).weekday() != Weekday::Sat {
        hs.push(observed(ymd(1, 1)));
    }
    if y >= 2022 {
        hs.push(observed(ymd(6, 19)));
    }
    hs
}

thread_local! {
    static HOL: std::cell::RefCell<HashMap<i32, Vec<NaiveDate>>> = std::cell::RefCell::new(HashMap::new());
}

pub fn is_trading_day(d: NaiveDate) -> bool {
    if d.weekday().num_days_from_monday() >= 5 {
        return false;
    }
    HOL.with(|h| {
        let mut h = h.borrow_mut();
        let v = h.entry(d.year()).or_insert_with(|| nyse_holidays(d.year()));
        !v.contains(&d)
    })
}


pub fn next_open(now: &Ts) -> Ts {
    let d = to_ny(now);
    let mut cand = d.date().and_time(open_time());
    if d >= cand {
        cand += Duration::days(1);
    }
    while !is_trading_day(cand.date()) {
        cand += Duration::days(1);
    }
    from_ny_naive(cand)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{date_ymd, from_ny};

    fn at(y: i32, m: u32, d: u32, h: u32, mi: u32) -> Ts {
        from_ny(date_ymd(y, m, d), h, mi, 0)
    }

    #[test]
    fn sessions_23_5() {
        // Sunday Dec 6, 2026: the overnight session into Monday opens at 20:00
        assert_eq!(stock_session(&at(2026, 12, 6, 19, 59)), None);
        assert_eq!(stock_session(&at(2026, 12, 6, 20, 0)), Some(Session::Overnight));
        assert_eq!(stock_session(&at(2026, 12, 7, 1, 10)), Some(Session::Overnight));
        assert_eq!(stock_session(&at(2026, 12, 7, 4, 0)), Some(Session::Pre));
        assert_eq!(stock_session(&at(2026, 12, 7, 9, 30)), Some(Session::Regular));
        assert_eq!(stock_session(&at(2026, 12, 7, 16, 0)), Some(Session::After));
        assert_eq!(stock_session(&at(2026, 12, 7, 20, 0)), Some(Session::Overnight));
        // Friday evening to Sunday evening nothing trades
        assert_eq!(stock_session(&at(2026, 12, 11, 20, 0)), None);
        assert_eq!(stock_session(&at(2026, 12, 12, 2, 0)), None);
        // Christmas (Friday Dec 25, 2026): no overnight session into it; Christmas Eve closes at 13:00
        assert!(is_early_close(date_ymd(2026, 12, 24)));
        assert_eq!(stock_session(&at(2026, 12, 24, 13, 0)), Some(Session::After));
        assert_eq!(stock_session(&at(2026, 12, 24, 20, 0)), None);
        // the day after Thanksgiving closes early
        assert!(is_early_close(date_ymd(2026, 11, 27)));
        assert!(options_open(&at(2026, 12, 7, 15, 59)));
        assert!(!options_open(&at(2026, 12, 7, 16, 0)));
        assert!(!options_open(&at(2026, 12, 7, 20, 30)));
        assert_eq!(next_trading_day(date_ymd(2026, 12, 24)), date_ymd(2026, 12, 28));
    }

    #[test]
    fn spans_count_sessions_and_breaks() {
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        // within a session: trading time only
        let s = span(&at(2026, 12, 8, 10, 0), &at(2026, 12, 8, 13, 15));
        assert!(near(s.days, 0.5) && s.nights == 0.0 && s.weekends == 0.0);
        // across a weeknight: the session's last half hour, the gap, the next one's first half hour
        let s = span(&at(2026, 12, 8, 15, 30), &at(2026, 12, 9, 10, 0));
        assert!(near(s.days, 1.0 / 6.5) && near(s.nights, 1.0) && s.weekends == 0.0);
        // to the open exactly takes the whole gap; from the middle of the break, the share still ahead
        assert!(near(span(&at(2026, 12, 8, 16, 0), &at(2026, 12, 9, 9, 30)).nights, 1.0));
        let s = span(&at(2026, 12, 9, 3, 0), &at(2026, 12, 9, 9, 30));
        assert!(near(s.nights, 6.5 / 17.5) && s.days == 0.0);
        // Friday to Monday is a weekend; Christmas Eve's early close to the Monday after is one long break
        let s = span(&at(2026, 12, 11, 15, 0), &at(2026, 12, 14, 16, 0));
        assert!(near(s.days, 1.0 + 1.0 / 6.5) && s.nights == 0.0 && near(s.weekends, 1.0));
        let s = span(&at(2026, 12, 24, 12, 0), &at(2026, 12, 28, 9, 30));
        assert!(near(s.days, 1.0 / 6.5) && near(s.weekends, 1.0));
        // a week: four nights and the weekend
        let s = span(&at(2026, 12, 7, 16, 0), &at(2026, 12, 14, 16, 0));
        assert!(near(s.days, 5.0) && near(s.nights, 4.0) && near(s.weekends, 1.0));
    }

    #[test]
    fn spans_split_their_trading_time_by_part_of_the_session() {
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        // 5-minute parts over the first half hour and the last 10 minutes, half hours between
        let e = tod_edges(390);
        assert_eq!((e[0], e[6], e[7], e[17], e[18], e[19], e[20]), (0, 30, 60, 360, 380, 385, 390));
        assert_eq!((tod_slot(0, 390), tod_slot(7, 390), tod_slot(45, 390), tod_slot(379, 390), tod_slot(388, 390)), (0, 1, 6, 17, 19));
        // an early close (210 minutes): the half hours stop 10 minutes before it, and the last 10 still split in two
        let e = tod_edges(210);
        assert_eq!((e[12], e[13], e[17], e[18], e[19], e[20]), (200, 200, 200, 200, 205, 210));
        assert_eq!(tod_slot(207, 210), 19);
        // a whole week's slots add up to its trading time; the first 10 minutes of a session are two parts
        let s = span(&at(2026, 12, 7, 16, 0), &at(2026, 12, 14, 16, 0));
        assert!(near(s.slots.iter().sum::<f64>(), s.days));
        let s = span(&at(2026, 12, 8, 9, 30), &at(2026, 12, 8, 9, 40));
        assert!(near(s.slots[0], 5.0 / 390.0) && near(s.slots[1], 5.0 / 390.0) && near(s.slots.iter().sum::<f64>(), s.days));
        // the session's last 10 minutes on Christmas Eve's early close
        let s = span(&at(2026, 12, 24, 12, 50), &at(2026, 12, 24, 13, 0));
        assert!(near(s.slots[18], 5.0 / 390.0) && near(s.slots[19], 5.0 / 390.0));
    }

    #[test]
    fn options_extended_sessions() {
        use OptionsSession::*;
        // a designated stock, a designated ETF (late close) and an ordinary underlying, Monday Dec 7, 2026
        assert_eq!(options_session(&at(2026, 12, 7, 7, 29), true, false), None);
        assert_eq!(options_session(&at(2026, 12, 7, 7, 30), true, false), Some(Early));
        assert_eq!(options_session(&at(2026, 12, 7, 9, 25), true, false), None);
        assert_eq!(options_session(&at(2026, 12, 7, 9, 30), true, false), Some(Regular));
        assert_eq!(options_session(&at(2026, 12, 7, 16, 10), true, false), Some(After));
        assert_eq!(options_session(&at(2026, 12, 7, 16, 15), true, false), None);
        assert_eq!(options_session(&at(2026, 12, 7, 16, 10), true, true), Some(Regular));
        assert_eq!(options_session(&at(2026, 12, 7, 8, 0), false, false), None);
        assert_eq!(options_session(&at(2026, 12, 7, 16, 0), false, false), None);
        // early close: After Hours runs 13:00 to 13:15; holidays have no sessions
        assert_eq!(options_session(&at(2026, 12, 24, 13, 10), true, false), Some(After));
        assert_eq!(options_session(&at(2026, 12, 25, 8, 0), true, false), None);
    }
}
