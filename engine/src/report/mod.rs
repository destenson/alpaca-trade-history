//! Render an Analysis to one self-contained HTML file. Charts are Plotly JSON specs; colors are
//! ``var:<token>`` strings resolved in the browser from CSS custom properties.

mod options;
mod orders;
mod overview;
mod regt;
mod trades;

use chrono::{Datelike, NaiveDate};
use serde_json::{json, Map, Value};

use crate::analysis::Analysis;
use crate::glossary::tip;
use crate::occ::parse_occ;
use crate::reprice::{self as rp, Market};
use crate::util::{self, esc, money, py_float, Ts};

pub const PLOTLY_CDN: &str = "https://cdn.jsdelivr.net/npm/plotly.js-dist-min@2.35.2/plotly.min.js";
pub const PLOTLY_SRI: &str = "sha384-cCVCZkAjYNxaYKbM8lsArLznDF/SvMFr1jcZrvOpSTCa0W40ZAdLzHCEulnUa5i7";
const TEMPLATE: &str = include_str!("../../templates/report.html");
/// The payoff chart (web/payoff.js), shared with the web app's Strategy explorer: copied into the report's script.
const PAYOFF_JS: &str = include_str!("../../../web/payoff.js");

pub const S: [&str; 8] = ["var:series-1", "var:series-2", "var:series-3", "var:series-4", "var:series-5", "var:series-6", "var:series-7", "var:series-8"];
pub const GAIN: &str = "var:gain";
pub const LOSS: &str = "var:loss";
pub const NEUTRAL: &str = "var:muted";
/// The bands of a cloud (see ``Report::cloud``): a bell curve's standard deviations, outermost first.
pub const CLOUD_Z: [f64; 8] = [2.0, 1.75, 1.5, 1.25, 1.0, 0.75, 0.5, 0.25];

pub fn pn(v: f64) -> &'static str {
    if v >= 0.0 {
        GAIN
    } else {
        LOSS
    }
}

/// A float for JSON (NaN / inf -> null).
pub fn jf(x: f64) -> Value {
    if x.is_finite() {
        json!(x)
    } else {
        Value::Null
    }
}

pub fn jr(x: f64, d: i32) -> Value {
    jf(util::round_dp(x, d))
}

pub fn jvec(v: &[f64], d: i32) -> Value {
    Value::Array(v.iter().map(|x| jr(*x, d)).collect())
}

pub fn jraw(v: &[f64]) -> Value {
    Value::Array(v.iter().map(|x| jf(*x)).collect())
}

pub fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

// ------------------------------------------------------------------------------------- tables
#[derive(Clone, Debug)]
pub enum Cell {
    S(String),
    F(f64),
    I(i64),
    /// text shown, number sorted by
    T(String, f64),
    /// text with a hover note
    Tip(String, String),
    /// a number with a hover note and a small table under it: value, note, rows (JSON: header row first)
    FTip(f64, String, String),
    /// an order's limit price: text, order id, reference prices (JSON) for the change-price popup
    Order(String, String, String),
    /// a number that also opens the order popup (P&L if filled): value, order id, popup JSON
    OrderF(f64, String, String),
    N,
}

impl Cell {
    pub fn f(&self) -> f64 {
        match self {
            Cell::F(x) => *x,
            Cell::I(i) => *i as f64,
            Cell::T(_, x) => *x,
            Cell::FTip(x, _, _) => *x,
            Cell::OrderF(x, _, _) => *x,
            _ => f64::NAN,
        }
    }
    pub fn s(x: impl Into<String>) -> Cell {
        Cell::S(x.into())
    }
    pub fn of(x: Option<f64>) -> Cell {
        match x {
            Some(v) => Cell::F(v),
            None => Cell::N,
        }
    }
}

pub type FmtFn<'a> = Box<dyn Fn(&Cell) -> String + 'a>;

pub struct Tbl<'a> {
    pub cols: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    pub fmt: Vec<(String, FmtFn<'a>)>,
    /// Collapsible groups, parallel to ``rows`` (empty = none): (group key, is the group's summary row).
    /// The summary row shows with an expand button; the group's other rows stay hidden until expanded.
    pub groups: Vec<Option<(String, bool)>>,
    /// HTML shown after a cell's content: (row, column) -> badge (see `Tbl::badge`)
    pub badges: std::collections::HashMap<(usize, String), String>,
    /// What a cell sorts by when it isn't its shown value: (row, column) -> number (see `Tbl::sort_key`)
    pub sort_keys: std::collections::HashMap<(usize, String), f64>,
    /// Header hover tips for this table only, in place of the glossary's (see `Tbl::tip`)
    pub tips: std::collections::HashMap<String, String>,
    /// Columns whose values depend on the header's Pricing: their header tip says so (see `Tbl::priced`)
    pub priced: Vec<String>,
    /// a value's uncertainty, shown after it (``Tbl::pm``)
    pub pms: std::collections::HashMap<(usize, String), String>,
}

impl<'a> Tbl<'a> {
    pub fn new(cols: &[&str]) -> Tbl<'a> {
        Tbl { cols: cols.iter().map(|c| c.to_string()).collect(), rows: vec![], fmt: vec![], groups: vec![], badges: Default::default(), sort_keys: Default::default(), tips: Default::default(), priced: vec![], pms: Default::default() }
    }
    /// A badge (HTML, e.g. `exp_badge`) after column `col` of the last row pushed; empty = none.
    pub fn badge(&mut self, col: &str, html: String) {
        if !html.is_empty() && !self.rows.is_empty() {
            self.badges.insert((self.rows.len() - 1, col.to_string()), html);
        }
    }
    /// The uncertainty of column `col`'s value in the last row pushed, shown after it as in the Strategy explorer's
    /// Premium (e.g. `±$0.33`, see ``pm_usd`` and ``pm_pct``); None = none.
    pub fn pm(&mut self, col: &str, text: Option<String>) {
        if let (Some(t), false) = (text, self.rows.is_empty()) {
            self.pms.insert((self.rows.len() - 1, col.to_string()), t);
        }
    }
    /// Sort column `col` of the last row pushed by `v` instead of its value (which stays in `data-v`).
    pub fn sort_key(&mut self, col: &str, v: f64) {
        if !self.rows.is_empty() {
            self.sort_keys.insert((self.rows.len() - 1, col.to_string()), v);
        }
    }
    /// Column `col`'s header tip in this table, in place of the glossary's.
    pub fn tip(mut self, col: &str, text: &str) -> Self {
        self.tips.insert(col.to_string(), text.to_string());
        self
    }
    pub fn with_cols(cols: Vec<String>) -> Tbl<'a> {
        Tbl { cols, rows: vec![], fmt: vec![], groups: vec![], badges: Default::default(), sort_keys: Default::default(), tips: Default::default(), priced: vec![], pms: Default::default() }
    }
    /// Columns whose values depend on the header's Pricing (Mid or Model): their header tip ends saying so.
    pub fn priced(mut self, cols: &[&str]) -> Self {
        self.priced.extend(cols.iter().map(|c| c.to_string()));
        self
    }
    pub fn f(mut self, col: &str, f: impl Fn(&Cell) -> String + 'a) -> Self {
        self.fmt.push((col.to_string(), Box::new(f)));
        self
    }
    pub fn push(&mut self, row: Vec<Cell>) {
        self.rows.push(row);
        if !self.groups.is_empty() {
            self.groups.push(None);
        }
    }
    /// A row of a collapsible group; push the summary row first.
    pub fn push_grouped(&mut self, row: Vec<Cell>, key: &str, summary: bool) {
        self.groups.resize(self.rows.len(), None);
        self.rows.push(row);
        self.groups.push(Some((key.to_string(), summary)));
    }
    pub fn drop_cols(&mut self, drop: &[&str]) {
        let keep: Vec<usize> = (0..self.cols.len()).filter(|&i| !drop.contains(&self.cols[i].as_str())).collect();
        self.cols = keep.iter().map(|&i| self.cols[i].clone()).collect();
        for r in self.rows.iter_mut() {
            *r = keep.iter().map(|&i| r[i].clone()).collect();
        }
    }
}

/// Formatter shorthands for table columns.
pub fn fm(signed: bool, dp: usize) -> impl Fn(&Cell) -> String {
    move |c: &Cell| money(c.f(), signed, dp)
}
/// A dollar amount's uncertainty for ``Tbl::pm``: `±$0.33`; None when there is none or it rounds to 0 (as the
/// report's re-pricing does).
pub fn pm_usd(band: Option<f64>, dp: usize) -> Option<String> {
    band.filter(|b| b.is_finite() && *b >= 0.5 * 10f64.powi(-(dp as i32))).map(|b| format!("±${}", util::commas(b, dp)))
}
/// A percentage's uncertainty for ``Tbl::pm``, to ``dp`` places: `±4%` (`±<1%` when it rounds to 0); None when
/// there is none.
pub fn pm_pct(sd: Option<f64>, dp: usize) -> Option<String> {
    let tiny = 0.5 * 10f64.powi(-(dp as i32)) / 100.0;
    sd.filter(|b| b.is_finite() && *b > 0.0).map(|b| if b < tiny { format!("±<{}%", if dp == 0 { "1".to_string() } else { format!("{:.*}", dp, 10f64.powi(-(dp as i32))) }) } else { format!("±{:.*}%", dp, b * 100.0) })
}
pub fn fp(signed: bool, dp: usize) -> impl Fn(&Cell) -> String {
    move |c: &Cell| util::pct(c.f(), signed, dp)
}
pub fn fnum(dp: usize) -> impl Fn(&Cell) -> String {
    move |c: &Cell| util::num(c.f(), dp)
}
pub fn fg() -> impl Fn(&Cell) -> String {
    |c: &Cell| util::g(c.f())
}
pub fn flim() -> impl Fn(&Cell) -> String {
    |c: &Cell| lim(c.f())
}

const CASH_OUT_COLS: [&str; 2] = ["Cost", "Cost basis"];

/// '+$252.41' / '−12.5%' -> ('$252.41' / '12.5%', sign): the cell's color shows the sign.
pub fn unsign(txt: &str) -> (String, Option<char>) {
    let mut it = txt.chars();
    let Some(first) = it.next() else { return (txt.to_string(), None) };
    if !matches!(first, '+' | '−' | '-') {
        return (txt.to_string(), None);
    }
    let rest: String = it.collect();
    let num_ok = |s: &str| -> bool {
        // \d[\d,]*(?:\.\d+)?
        let b: Vec<char> = s.chars().collect();
        if b.is_empty() || !b[0].is_ascii_digit() {
            return false;
        }
        let mut i = 1;
        while i < b.len() && (b[i].is_ascii_digit() || b[i] == ',') {
            i += 1;
        }
        if i == b.len() {
            return true;
        }
        if b[i] != '.' || i + 1 >= b.len() {
            return false;
        }
        b[i + 1..].iter().all(|c| c.is_ascii_digit())
    };
    let ok = if let Some(r) = rest.strip_prefix('$') {
        let r2 = r.strip_prefix(|c: char| c.is_whitespace()).unwrap_or(r);
        num_ok(r2)
    } else if let Some(r) = rest.strip_suffix('%') {
        num_ok(r)
    } else {
        false
    };
    if !ok {
        return (txt.to_string(), None);
    }
    (rest.replace("$ ", "$"), Some(if first == '+' { '+' } else { '−' }))
}

// ------------------------------------------------------------------------------ ticker links
thread_local! {
    /// underlying -> TradingView exchange prefix, from the exchanges Alpaca reports for open positions
    static EXCHANGES: std::cell::RefCell<std::collections::HashMap<String, String>> = Default::default();
}

pub fn set_exchanges(positions: &[Value]) {
    EXCHANGES.with(|m| {
        let mut m = m.borrow_mut();
        m.clear();
        for p in positions {
            let sym = crate::jv::s(p, "symbol");
            let tv = match crate::jv::s(p, "exchange").to_uppercase().as_str() {
                "NASDAQ" => "NASDAQ",
                "NYSE" => "NYSE",
                "ARCA" | "NYSEARCA" | "AMEX" => "AMEX",
                "BATS" => "CBOE",
                "OTC" => "OTC",
                _ => continue,
            };
            if parse_occ(&sym).is_none() {
                m.insert(sym, tv.to_string());
            }
        }
    });
}

fn tv_symbol(und: &str) -> String {
    EXCHANGES.with(|m| m.borrow().get(und).map(|e| format!("{}:{}", e, und))).unwrap_or_else(|| und.to_string())
}

fn is_ticker(s: &str) -> bool {
    !s.is_empty() && s.len() <= 10 && s.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'.' || c == b'/')
        && s.bytes().next().map(|c| c.is_ascii_uppercase()).unwrap_or(false)
}

/// ``text`` (a ticker or an option symbol) linked to Alpaca's trade page for its underlying, followed by a
/// chart icon linking to TradingView (hovering it shows a mini chart). Plain escaped text if it isn't a ticker.
pub fn ticker(text: &str) -> String {
    let und = crate::occ::underlying_of(text);
    if !is_ticker(&und) {
        return esc(text);
    }
    let tv = tv_symbol(&und);
    ticker_markup(&esc(&und), &esc(text), &tv.replace(':', "%3A"), &esc(&tv))
}

/// The ticker links' markup from its already escaped parts: underlying, link text, TradingView symbol for the
/// URL and as written.
fn ticker_markup(u: &str, t: &str, q: &str, tv: &str) -> String {
    format!(
        "<a class=\"tk\" href=\"https://app.alpaca.markets/trade/{u}?asset_class=stocks\" target=\"_blank\" rel=\"noopener noreferrer\" title=\"Trade {u} on Alpaca\">{t}</a><a class=\"tv\" href=\"https://www.tradingview.com/chart/?symbol={q}\" target=\"_blank\" rel=\"noopener noreferrer\" data-tv=\"{tv}\" aria-label=\"{u} chart on TradingView\">📈</a>"
    )
}

/// For the web app's own symbols (the Strategy explorer): ticker()'s markup with placeholders ({U} the ticker,
/// {Q} and {TV} its TradingView symbol in the URL and as written) and the TradingView symbols with an exchange
/// prefix, as JSON, so the page writes the same links without its own copy of them.
pub fn ticker_template_json() -> String {
    let tv: Map<String, Value> =
        EXCHANGES.with(|m| m.borrow().iter().map(|(u, e)| (u.clone(), Value::String(format!("{}:{}", e, u)))).collect());
    json!({ "html": ticker_markup("{U}", "{U}", "{Q}", "{TV}"), "tv": tv }).to_string().replace("</", "<\\/")
}

/// A legs label ('+1 11/27 340C, −1 11/27 342.5C', '+100 sh'; the shared view drops quantities) as compact
/// HTML: each expiry written once, buys blue and sells red instead of +/−, a quantity only when it isn't 1:
/// '11/27 340C 342.5C'. Text that doesn't parse is shown as is.
pub fn legs_html(txt: &str) -> String {
    struct Leg {
        buy: bool,
        qty: Option<String>,
        date: Option<String>,
        what: String,
    }
    let mut legs = Vec::new();
    for part in txt.split(", ") {
        let mut ch = part.chars();
        let buy = match ch.next() {
            Some('+') => true,
            Some('−') | Some('-') => false,
            _ => return esc(txt),
        };
        let rest: &str = ch.as_str();
        let toks: Vec<&str> = rest.split(' ').filter(|t| !t.is_empty()).collect();
        let num_ok = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit() || c == '.');
        let (qty, toks) = match toks.first() {
            Some(t) if num_ok(t) && !rest.starts_with(' ') => (Some(t.to_string()), &toks[1..]),
            _ => (None, &toks[..]),
        };
        let leg = match toks {
            [d, w] if d.len() == 5 && d.as_bytes()[2] == b'/' => Leg { buy, qty, date: Some(d.to_string()), what: w.to_string() },
            ["sh"] => Leg { buy, qty, date: None, what: "sh".into() },
            _ => return esc(txt),
        };
        legs.push(leg);
    }
    // group by expiry (in order of first appearance), strikes ascending within a group
    let mut dates: Vec<Option<String>> = Vec::new();
    for l in &legs {
        if !dates.contains(&l.date) {
            dates.push(l.date.clone());
        }
    }
    let strike = |w: &str| w.trim_end_matches(['C', 'P']).parse::<f64>().unwrap_or(0.0);
    crate::util::sort_by(&mut legs, |a, b| {
        let (ia, ib) = (dates.iter().position(|d| *d == a.date), dates.iter().position(|d| *d == b.date));
        ia.cmp(&ib).then(strike(&a.what).total_cmp(&strike(&b.what)))
    });
    let mut out = String::from("<span class=\"legs\">");
    let mut last: Option<&Option<String>> = None;
    for (i, l) in legs.iter().enumerate() {
        if last != Some(&l.date) {
            if i > 0 {
                out.push_str("<span class=\"lsep\"> · </span>");
            }
            if let Some(d) = &l.date {
                out.push_str(&format!("<span class=\"lx\">{}</span> ", esc(d)));
            }
            last = Some(&l.date);
        } else {
            out.push(' ');
        }
        let q = l.qty.as_deref().filter(|q| *q != "1");
        let shown = match (q, l.what.as_str()) {
            (Some(q), "sh") => format!("{} sh", q),
            (None, "sh") => "shares".into(),
            (Some(q), w) => format!("{}×{}", q, w),
            (None, w) => w.to_string(),
        };
        let title = format!(
            "{} {}{}",
            if l.buy { "Buy" } else { "Sell" },
            l.qty.as_deref().map(|q| format!("{} ", q)).unwrap_or_default(),
            match (&l.date, l.what.as_str()) {
                (Some(d), w) => format!("{} {} {}", d, &w[..w.len() - 1], if w.ends_with('C') { "call" } else { "put" }),
                (None, _) => "shares".into(),
            }
        );
        out.push_str(&format!("<span class=\"lg {}\" title=\"{}\">{}</span>", if l.buy { "buy" } else { "sell" }, esc(&title), esc(&shown)));
    }
    out.push_str("</span>");
    out
}

const TICKER_COLS: [&str; 3] = ["Underlying", "Symbol", "symbol"];

/// Table cells: the $ is set in a lighter color with a small gap so it isn't misread as a 5.
pub fn cur(escaped: &str) -> String {
    escaped.replace('$', "<span class=\"cur\">$</span>")
}

/// The end of the header tip of a column whose values depend on the header's Pricing (see `Tbl::priced`).
pub const PRICED_TIP: &str = "Depends on the header's Pricing: switching Mid / Model changes it.";

pub fn tip_attr(label: &str) -> String {
    match tip(label) {
        Some(t) => format!(" data-tip=\"{}\" tabindex=\"0\"", esc(t)),
        None => String::new(),
    }
}

pub fn table(t: &Tbl, tid: &str, pnl_cols: &[&str]) -> String {
    if t.rows.is_empty() {
        return "<p class=\"empty\">No rows.</p>".into();
    }
    let th: String = t
        .cols
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let own = t.tips.get(c).map(|x| x.as_str()).or_else(|| tip(c));
            let tip = match (own, t.priced.contains(c)) {
                (Some(x), true) => Some(format!("{}{} {}", x.trim_end(), if x.trim_end().ends_with('.') { "" } else { "." }, PRICED_TIP)),
                (None, true) => Some(PRICED_TIP.to_string()),
                (x, false) => x.map(String::from),
            };
            format!("<th data-k=\"{}\"{}>{}</th>", i, tip.map(|x| format!(" data-tip=\"{}\" tabindex=\"0\"", esc(&x))).unwrap_or_default(), esc(c))
        })
        .collect();
    let mut body = String::new();
    let mut gid: Vec<String> = Vec::new();
    for (ri, r) in t.rows.iter().enumerate() {
        let grp = t.groups.get(ri).cloned().flatten();
        let mut toggle = String::new();
        match &grp {
            Some((key, summary)) => {
                let n = match gid.iter().position(|k| k == key) {
                    Some(n) => n,
                    None => {
                        gid.push(key.clone());
                        gid.len() - 1
                    }
                };
                if *summary {
                    body.push_str(&format!("<tr class=\"grp-sum\" data-grp=\"{}-{}\">", tid, n));
                    toggle = format!("<button type=\"button\" class=\"grp-tog\" aria-expanded=\"false\" aria-label=\"Show the rows of {}\" title=\"Show the rows behind this total\">▸</button>", esc(key));
                } else {
                    body.push_str(&format!("<tr class=\"grp-row\" data-grp=\"{}-{}\" hidden>", tid, n));
                }
            }
            None => body.push_str("<tr>"),
        }
        for (ci, (c, v)) in t.cols.iter().zip(r).enumerate() {
            let f = t.fmt.iter().find(|(k, _)| k == c).map(|(_, f)| f);
            let txt = match f {
                Some(f) => f(v),
                None => match v {
                    Cell::N => "–".into(),
                    Cell::F(x) if x.is_nan() => "–".into(),
                    Cell::F(x) => py_float(*x),
                    Cell::I(i) => i.to_string(),
                    Cell::S(s) => s.clone(),
                    Cell::T(s, _) => s.clone(),
                    Cell::Tip(s, _) => s.clone(),
                    Cell::FTip(x, _, _) if x.is_nan() => "–".into(),
                    Cell::FTip(x, _, _) => py_float(*x),
                    Cell::Order(s, _, _) => s.clone(),
                    Cell::OrderF(x, _, _) if x.is_nan() => "–".into(),
                    Cell::OrderF(x, _, _) => py_float(*x),
                },
            };
            let (txt, sign) = unsign(&txt);
            let raw = match v {
                Cell::F(x) if !x.is_nan() => py_float(*x),
                Cell::I(i) => i.to_string(),
                Cell::T(_, x) if !x.is_nan() => py_float(*x),
                Cell::FTip(x, _, _) if !x.is_nan() => py_float(*x),
                Cell::OrderF(x, _, _) if !x.is_nan() => py_float(*x),
                _ => txt.clone(),
            };
            let mut cls = "";
            if pnl_cols.contains(&c.as_str()) {
                let x = v.f();
                if !x.is_nan() {
                    cls = if x > 0.0 {
                        " class=\"pos\""
                    } else if x < 0.0 {
                        " class=\"neg\""
                    } else {
                        ""
                    };
                }
            }
            if let Some(sg) = sign {
                let neg = (sg == '−') != CASH_OUT_COLS.contains(&c.as_str());
                cls = if neg { " class=\"neg\"" } else { " class=\"pos\"" };
            }
            let html = if TICKER_COLS.contains(&c.as_str()) {
                ticker(&txt)
            } else if c == "Legs" {
                legs_html(&txt)
            } else {
                cur(&esc(&txt))
            };
            let html = match t.pms.get(&(ri, c.clone())) {
                Some(p) if !txt.is_empty() && txt != "–" => format!("{} {}", html, cur(&esc(p))),
                _ => html,
            };
            let html = match v {
                Cell::Tip(_, note) => format!("<span data-tip=\"{}\" tabindex=\"0\">{}</span>", esc(note), html),
                Cell::FTip(_, note, rows) => format!("<span data-tip=\"{}\" data-tip-rows=\"{}\" tabindex=\"0\">{}</span>", esc(note), esc(rows), html),
                Cell::Order(_, id, refs) | Cell::OrderF(_, id, refs) if !id.is_empty() => format!(
                    "<button type=\"button\" class=\"ord-edit\" data-oid=\"{}\" data-ref=\"{}\" title=\"Change this order's limit price\">{}</button>",
                    esc(id), esc(refs), html),
                _ => html,
            };
            let html = match t.badges.get(&(ri, c.clone())) {
                Some(b) => format!("{} {}", html, b),
                None => html,
            };
            let html = if ci == 0 { format!("{}{}", std::mem::take(&mut toggle), html) } else { html };
            let sk = match t.sort_keys.get(&(ri, c.clone())) {
                Some(k) => format!(" data-s=\"{}\"", py_float(*k)),
                None => String::new(),
            };
            body.push_str(&format!("<td data-v=\"{}\"{}{}>{}</td>", esc(&raw), sk, cls, html));
        }
        body.push_str("</tr>");
    }
    format!("<div class=\"tablewrap\"><table class=\"sortable\" id=\"{}\"><thead><tr>{}</tr></thead><tbody>{}</tbody></table></div>", tid, th, body)
}

// ------------------------------------------------------------------------------------ helpers
pub fn lim(v: f64) -> String {
    if v.is_nan() {
        "–".into()
    } else if v.is_infinite() {
        "unlimited".into()
    } else {
        money(v, true, 2)
    }
}

/// Max loss; a worst case that is still a gain (e.g. an inverted strangle bought at $0) shows as that
/// gain, which the table colors blue.
pub fn lim_loss(v: f64) -> String {
    lim(v)
}

pub fn flim_loss() -> impl Fn(&Cell) -> String {
    |c: &Cell| lim_loss(c.f())
}

pub fn iso(t: &Ts) -> String {
    util::iso_ts(t)
}

pub fn isod(d: NaiveDate) -> String {
    util::iso_date(d)
}

pub fn leg(sym: &str) -> String {
    match parse_occ(sym) {
        Some(c) => format!("{} {} {}{}", c.underlying, c.expiry.format("%m/%d"), util::g(c.strike), c.right),
        None => sym.to_string(),
    }
}

pub fn slug(parts: &[&str]) -> String {
    let raw = parts.join("|");
    let head: String = parts.first().map(|p| p.to_lowercase().chars().filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit()).take(8).collect()).unwrap_or_default();
    format!("{}_{}", head, &util::sha1_hex(&raw)[..8])
}

fn jv_keys(v: &serde_json::Value) -> Vec<String> {
    v.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default()
}

pub fn when(m: &Market) -> String {
    if m.is_open {
        return "now".into();
    }
    let v = util::to_ny(&m.valuation);
    format!("the next open ({} {}, {} ET)", v.format("%a %b"), chrono::Datelike::day(&v), util::clock(&v))
}

/// Profit zones as text: "<$47.00, >$50.00", "$35.60–$60.40", ">$85.42"; "always" / "never".
pub fn zones_text(z: &[(f64, f64)]) -> String {
    if z.is_empty() {
        return "never".into();
    }
    z.iter()
        .map(|&(lo, hi)| match (lo.is_infinite(), hi.is_infinite()) {
            (true, true) => "always".to_string(),
            (true, false) => format!("<${}", util::commas(hi, 2)),
            (false, true) => format!(">${}", util::commas(lo, 2)),
            _ => format!("${}–${}", util::commas(lo, 2), util::commas(hi, 2)),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Profit zone for a table cell, the exact breakevens in its tooltip; more than 3 zones are summarized.
pub fn zone_cell(z: &[(f64, f64)], be: &[f64]) -> Cell {
    let full = zones_text(z);
    let text = if z.len() > 3 { format!("{} zones · {} … {}", z.len(), zones_text(&z[..1]), zones_text(&z[z.len() - 1..])) } else { full.clone() };
    let tip = format!("{}Breakevens: {}", if z.len() > 3 { format!("Profit zones: {}. ", full) } else { String::new() }, if be.is_empty() { "none".to_string() } else { dollars_list(be) });
    Cell::Tip(text, tip)
}

pub fn dollars_list(v: &[f64]) -> String {
    v.iter().map(|b| format!("${}", util::commas(*b, 2))).collect::<Vec<_>>().join(", ")
}

pub fn spot_from(a: &Analysis, und: &str) -> Option<f64> {
    if let Some(p) = a.open_positions.iter().find(|p| p.symbol == und && !p.price.is_nan()) {
        return Some(p.price);
    }
    if let Some(p) = a.bundle.prices.get(und) {
        return Some(*p);
    }
    let bars = crate::jv::arr(a.bundle.bars.get(und));
    bars.last().and_then(|b| crate::jv::f(b, "c"))
}

/// `und`'s range over the last day, [low, high], when the app supplied one: a payoff chart shades it (payoff.js
/// widens it to take in the chart's current price, as an overnight print can be outside it).
pub fn day_range(a: &Analysis, und: &str) -> Value {
    let r = crate::jv::arr(a.bundle.day_range.get(und));
    match (r.first().and_then(crate::jv::float_of), r.get(1).and_then(crate::jv::float_of)) {
        (Some(lo), Some(hi)) if lo > 0.0 && hi >= lo => json!([lo, hi]),
        _ => Value::Null,
    }
}

/// Where `und` may be, for a payoff chart's price shading (payoff.js's ``xc``), at Model: Kalman filter: at the first
/// expiration `exp`, from its fat-tailed moves (as the chance of profit takes them); and with `next_open` (while the
/// market is closed), at the next open, from its moves over the first half hour of a session, which carries the gap
/// since the last close in its filter (see ``kalman::half_hours``). Both centered where the stock's drift takes it
/// (``Underlying::drift``), as quantiles of its log move from the current price.
pub fn price_shading(market: &Market, und: &str, exp: Option<NaiveDate>, next_open: bool) -> Value {
    let Some(u) = market.underlyings.get(und).filter(|_| market.kalman) else { return json!([]) };
    let Some(p) = u.pace.clone() else { return json!([]) };
    let drift = u.drift.unwrap_or(0.0);
    let qs = |days: f64, seed: u64| {
        let mv = crate::kalman::stock_moves(&p, Some(drift), days, crate::orders::POP_DRAWS, seed);
        jvec(&crate::kalman::quantiles(&mv, crate::kalman::MOVE_QS), 6)
    };
    let mut out = vec![];
    if let Some(e) = exp {
        let days = crate::pricing::years(&market.asof, e) * crate::pricing::TRADING_DAYS;
        out.push(json!({"qs": qs(days, 1), "when": "exp"}));
    }
    if next_open {
        out.push(json!({"qs": qs(1.0 / 13.0, 2), "when": "open"}));
    }
    Value::Array(out)
}

/// A payoff chart's legs (payoff.js's ``strikes``): each option contract's strike, signed quantity and right, from
/// (symbol, signed quantity); shares and unknown symbols are left out.
pub fn strikes_of(legs: &[(String, f64)]) -> Value {
    let mut by: Vec<(String, f64)> = Vec::new();
    for (s, q) in legs {
        match by.iter_mut().find(|x| &x.0 == s) {
            Some(x) => x.1 += q,
            None => by.push((s.clone(), *q)),
        }
    }
    Value::Array(
        by.iter()
            .filter(|(_, q)| q.abs() > 1e-9)
            .filter_map(|(s, q)| parse_occ(s).map(|c| json!({"k": c.strike, "r": util::round_dp(*q, 4), "t": c.right.to_string()})))
            .collect(),
    )
}

/// The P&L of `m` (``ModelPayload``) at each of `xs`, `dt` years from now, as the report's script values it
/// (payoff.js's ``pnl``)
pub fn pnl_at(m: &crate::orders::ModelPayload, xs: &[f64], dt: f64) -> Vec<f64> {
    xs.iter()
        .map(|&x| {
            let mut v = -m.cost + m.shares * x;
            for l in &m.legs {
                v += l[2] * rp::bs(x, l[0], (l[3] - dt).max(0.0), l[4].max(1e-3), if l[1] == 1.0 { 'C' } else { 'P' });
            }
            util::round_dp(v, 2)
        })
        .collect()
}

pub fn dur(days: f64) -> String {
    if days.is_nan() {
        return "–".into();
    }
    if days < 1.0 / 24.0 {
        return format!("{:.0} min", days * 1440.0);
    }
    if days < 1.0 {
        return format!("{:.1} h", days * 24.0);
    }
    format!("{:.1} d", days)
}

pub fn profit_factor(pnl: &[f64]) -> f64 {
    if pnl.is_empty() {
        return f64::NAN;
    }
    let loss: f64 = -pnl.iter().filter(|p| **p < 0.0).sum::<f64>();
    let gain: f64 = pnl.iter().filter(|p| **p > 0.0).sum();
    if loss > 0.0 {
        gain / loss
    } else {
        f64::INFINITY
    }
}

// ------------------------------------------------------------------------------------- report
pub struct Report<'a> {
    pub a: &'a Analysis,
    pub figs: Map<String, Value>,
    pub sections: Vec<(String, String, String)>,
    pub share: bool,
    pub notional: f64,
    pub market: Option<Market>,
    pub market_ready: bool,
    pub rp_views: Vec<Value>,
    pub now: Ts,
    pub generated: String,
    /// the web app's Pricing setting, for the market state (``Market::use_model``)
    pub pricing: rp::Pricing,
    /// the header's Model setting at Kalman filter (see ``rp::Market::kalman``)
    pub kalman: bool,
    /// the one-month forecasts (see ``forecast``), worked out once
    pub fc: Option<std::rc::Rc<crate::forecast::Forecast>>,
    pub fc_ready: bool,
}

impl<'a> Report<'a> {
    pub fn new(a: &'a Analysis, now: Ts, generated: String) -> Report<'a> {
        set_exchanges(&a.bundle.positions);
        Report {
            a,
            figs: Map::new(),
            sections: vec![],
            share: a.share,
            notional: a.notional,
            market: None,
            market_ready: false,
            rp_views: vec![],
            now,
            generated,
            pricing: rp::Pricing::Auto,
            kalman: false,
            fc: None,
            fc_ready: false,
        }
    }

    /// The one-month forecasts of the account and the benchmarks (see ``forecast``); None in the shared view.
    pub fn forecast(&mut self) -> Option<std::rc::Rc<crate::forecast::Forecast>> {
        if self.share {
            return None;
        }
        if !self.fc_ready {
            let now = self.now;
            self.market();
            self.fc = crate::forecast::run(self.a, self.market.as_ref(), &now).map(std::rc::Rc::new);
            self.fc_ready = true;
        }
        self.fc.clone()
    }

    pub fn today(&self) -> NaiveDate {
        util::ny_date(&self.now)
    }

    /// The trading day after today (weekends and NYSE holidays skipped).
    pub fn next_session(&self) -> NaiveDate {
        crate::hours::next_trading_day(self.today())
    }

    /// Trading sessions left to expiration `exp`: 0 on expiration day (or after), 1 when it expires at the
    /// next session's close (weekends and NYSE holidays skipped), and so on.
    pub fn dte_sessions(&self, exp: NaiveDate) -> i64 {
        let mut d = self.today();
        let mut n = 0;
        while d < exp {
            d += chrono::Duration::days(1);
            if crate::hours::is_trading_day(d) {
                n += 1;
            }
        }
        n
    }

    /// Trading sessions from today to `exp` as `dte_sessions` counts them, negative for an expiration
    /// already past (sessions since it).
    pub fn dte_signed(&self, exp: NaiveDate) -> i64 {
        let mut d = exp;
        let today = self.today();
        let mut n = 0;
        while d < today {
            d += chrono::Duration::days(1);
            if crate::hours::is_trading_day(d) {
                n += 1;
            }
        }
        if n > 0 { -n } else { self.dte_sessions(exp) }
    }

    /// A "DTE<n>" badge for an open option position or order expiring `exp`: red at DTE0, brown at DTE1,
    /// neutral after. "" without an expiration.
    pub fn exp_badge_on(&self, exp: Option<NaiveDate>) -> String {
        let Some(e) = exp else { return String::new() };
        let n = self.dte_sessions(e);
        let cls = match n { 0 => "d0", 1 => "d1", _ => "dn" };
        let when = match n { 0 => "expires at today's close".to_string(), 1 => "expires at the next trading session's close".to_string(), _ => format!("{} trading sessions to expiration", n) };
        format!("<span class=\"xbadge {}\" title=\"{} ({})\">DTE{}</span>", cls, when, e.format("%a %m/%d"), n)
    }

    /// The badge for the soonest expiration among option symbols (any, e.g. an order's legs).
    pub fn sym_badge(&self, syms: &[&str]) -> String {
        self.exp_badge_on(syms.iter().filter_map(|s| crate::occ::parse_occ(s).map(|c| c.expiry)).min())
    }

    /// An open order's badge: its soonest-expiring option leg.
    pub fn order_badge(&self, o: &crate::orders::PendingOrder) -> String {
        self.sym_badge(&o.legs.iter().map(|l| l.symbol.as_str()).collect::<Vec<_>>())
    }

    /// The badge for the soonest-expiring of these held option symbols (only those still open).
    pub fn exp_badge(&self, syms: &[&str]) -> String {
        let held: std::collections::HashSet<&str> = self.a.open_positions.iter().filter(|p| p.qty != 0.0).map(|p| p.symbol.as_str()).collect();
        let held: Vec<&str> = syms.iter().copied().filter(|s| held.contains(*s)).collect();
        self.sym_badge(&held)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fig(&mut self, fid: &str, data: Vec<Value>, layout: Value, height: i64, note: &str, title: &str, subtitle: &str, wide: bool) -> String {
        let shown = data.iter().filter(|d| d.get("showlegend") != Some(&Value::Bool(false))).count();
        let mut lay = obj(json!({"height": height, "margin": {"l": 56, "r": 16, "t": 12, "b": 40}, "hovermode": "closest", "showlegend": shown > 1}));
        for (k, v) in obj(layout) {
            lay.insert(k, v);
        }
        // Unified hover lists every trace at the hovered x; a trace whose nearest point is at a slightly
        // different x (curves on a grid vs. the spot marker) would otherwise show as an "(x, y)" pair.
        let mut data = data;
        if lay.get("hovermode").and_then(|v| v.as_str()) == Some("x unified") {
            let ya = lay.get("yaxis").cloned().unwrap_or(Value::Null);
            let fmt = if ya.get("tickprefix").and_then(|v| v.as_str()) == Some("$") {
                "%{y:$,.2f}"
            } else if ya.get("tickformat").and_then(|v| v.as_str()).map(|f| f.contains('%')).unwrap_or(false) {
                if ya.get("tickformat").and_then(|v| v.as_str()).map(|f| f.starts_with('+')).unwrap_or(false) { "%{y:+.1%}" } else { "%{y:.1%}" }
            } else {
                "%{y:,.2f}"
            };
            for t in data.iter_mut() {
                if t.get("hovertemplate").is_none() && t.get("type").and_then(|v| v.as_str()) == Some("scatter") {
                    t["hovertemplate"] = json!(fmt);
                }
            }
        }
        self.figs.insert(fid.to_string(), json!({"data": data, "layout": Value::Object(lay)}));
        let head = if title.is_empty() { String::new() } else { format!("<h3>{}</h3>", esc(title)) };
        let sub = if subtitle.is_empty() { String::new() } else { format!("<p class=\"sub\">{}</p>", subtitle) };
        let foot = if note.is_empty() { String::new() } else { format!("<p class=\"note\">{}</p>", note) };
        format!("<figure class=\"card{}\">{}{}<div class=\"plot\" id=\"{}\"></div>{}</figure>", if wide { " wide" } else { "" }, head, sub, fid, foot)
    }

    /// A line's uncertainty as a cloud behind it, as the web app's ``cloud()`` (strategies.js) draws it: one faint
    /// band for each of ``CLOUD_Z`` (outermost first), so the shading is densest at the line and fades out like a bell
    /// curve. ``bands``: each band's (low, high) at every ``x``; ``group``: the legend group it shows and hides with.
    pub fn cloud(x: &[Value], bands: &[(Vec<f64>, Vec<f64>)], color: &str, group: &str) -> Vec<Value> {
        bands
            .iter()
            .map(|(lo, hi)| {
                let xs: Vec<Value> = x.iter().chain(x.iter().rev()).cloned().collect();
                let ys: Vec<Value> = hi.iter().chain(lo.iter().rev()).map(|v| jr(*v, 4)).collect();
                json!({"type": "scatter", "mode": "lines", "x": xs, "y": ys, "fill": "toself", "fillcolor": color, "opacity": 0.06,
                    "line": {"width": 0}, "hoverinfo": "skip", "showlegend": false, "legendgroup": group})
            })
            .collect()
    }

    /// A payoff chart: its plot, which the report's script draws with payoff.js from `spec` (as payoff.js's
    /// ``figure`` takes it), like the Strategy explorer's.
    pub fn payoff(&mut self, fid: &str, spec: Value) -> String {
        self.figs.insert(fid.to_string(), json!({"payoff": spec}));
        format!("<figure class=\"card\"><div class=\"plot\" id=\"{}\"></div></figure>", fid)
    }

    /// Each later trading day's close until the first expiration `first` (years, as ``ModelPayload``'s legs): at
    /// most 12, thinned out evenly, keeping the last, as (label, years from the valuation).
    pub fn later_days(&mut self, first: f64) -> Vec<(String, f64)> {
        let Some(m) = self.market().cloned() else { return vec![] };
        let mut ds = Vec::new();
        let mut d = util::ny_date(&m.valuation);
        for _ in 0..400 {
            d += chrono::Duration::days(1);
            if !rp::is_trading_day(d) {
                continue;
            }
            let dt = rp::trading_days(&m.valuation, &crate::hours::regular_close(d)) / rp::TRADING_DAYS;
            if dt >= first - 0.5 / rp::TRADING_DAYS {     // expiration day: the expiration curve
                break;
            }
            ds.push((d.format("%a %m/%d").to_string(), dt));
        }
        let step = (ds.len() as f64 / 12.0).ceil().max(1.0) as usize;
        let n = ds.len();
        ds.into_iter().enumerate().filter(|(k, _)| (n - 1 - k) % step == 0).map(|x| x.1).collect()
    }

    /// A payoff chart's later-day curves (payoff.js's ``day`` lines) of `m` across `xs`
    pub fn day_lines(&mut self, m: &crate::orders::ModelPayload, xs: &[f64]) -> Vec<Value> {
        let first = m.legs.iter().map(|l| l[3]).fold(f64::INFINITY, f64::min);
        self.later_days(first)
            .into_iter()
            .map(|(label, dt)| json!({"kind": "day", "name": "Each later trading day's close (est.)", "y": jraw(&pnl_at(m, xs, dt)), "dt": jr(dt, 8), "tag": format!("{} close (est.)", label)}))
            .collect()
    }

    pub fn tiles(items: &[(String, String, String)]) -> String {
        let out: String = items
            .iter()
            .map(|(l, v, d)| format!("<div class=\"tile\"><div class=\"tl\"{}>{}</div><div class=\"tv\">{}</div><div class=\"td\">{}</div></div>", tip_attr(l), esc(l), v, d))
            .collect();
        format!("<div class=\"tiles\">{}</div>", out)
    }

    pub fn section(&mut self, sid: &str, title: &str, body: String) {
        self.sections.push((sid.into(), title.into(), body));
    }

    /// Market state for re-pricing (shared by the Options and Orders tabs); None in the shared view.
    pub fn market(&mut self) -> Option<&Market> {
        if self.share {
            return None;
        }
        if !self.market_ready {
            let a = self.a;
            let today = self.today();
            let mut unds: Vec<String> = crate::orders::parse_orders(&a.bundle.orders).into_iter().filter(|o| o.is_option).map(|o| o.underlying).collect();
            for p in &a.open_positions {
                if p.is_option && p.expiry.map(|e| e >= today).unwrap_or(false) {
                    unds.push(p.underlying.clone());
                }
            }
            unds.sort();
            unds.dedup();
            let qt = rp::quote_times(&a.bundle.option_snapshots);
            let fb: std::collections::HashMap<String, Option<f64>> = unds.iter().map(|u| (u.clone(), spot_from(a, u))).collect();
            let mut m = rp::market_state(a.bundle.clock.as_ref(), Some(&a.bundle.stock_snapshots), &unds, &qt, &fb, &self.now);
            m.pricing = self.pricing;
            for u in m.underlyings.values_mut() {
                u.realized_vol = a.bundle.intraday.get(&u.symbol).and_then(rp::realized_vol);
            }
            // the last trades of other strikes, and the open contracts' own (with their quotes), the newer one
            let lt = &a.bundle.last_trades;
            let mut trades = lt.get("trades").and_then(|v| v.as_object()).cloned().unwrap_or_default();
            if let Some(o) = a.bundle.option_snapshots.as_object() {
                for (sym, s) in o {
                    let Some(t) = s.get("latestTrade").filter(|t| crate::jv::fpos(t, "p").is_some()) else { continue };
                    let newer = match trades.get(sym).and_then(|x| rp::ts(&crate::jv::s(x, "t"))) {
                        Some(old) => rp::ts(&crate::jv::s(t, "t")).map(|n| n > old).unwrap_or(false),
                        None => true,
                    };
                    if newer {
                        trades.insert(sym.clone(), t.clone());
                    }
                }
            }
            let want: Vec<String> = jv_keys(&a.bundle.option_snapshots);
            let bars = lt.get("bars").unwrap_or(&serde_json::Value::Null);
            let trades = serde_json::Value::Object(trades);
            m.trade_iv = rp::trade_ivs(&m, bars, &trades, &want);
            m.trade_smile = rp::trade_smiles(&m, bars, &trades);
            m.kf = crate::kalman::run(&m, &a.bundle.option_snapshots, bars, &trades, &want, &self.now);
            m.kf_quote = crate::kalman::quoting(&want);
            m.kalman = self.kalman;
            for u in m.underlyings.values_mut() {
                u.pace = a.bundle.intraday.get(&u.symbol).and_then(|b| crate::kalman::pace_of(&u.symbol, b));
                // its drift (the 72-day moving average's trend), which the chance of profit carries at either Model
                let daily = a.bundle.bars.get(&u.symbol).filter(|b| b.as_array().map(|x| x.len()).unwrap_or(0) > crate::kalman::MA_DAYS).or_else(|| a.bundle.trend_bars.get(&u.symbol));
                // at the 3- and 5-factor models, its pace from its factors and its own moves (see ``factors``)
                if let (Some(k), Some(b)) = (crate::factors::active(), a.bundle.intraday.get(&u.symbol)) {
                    let volatile = u.pace.as_ref().and_then(|p| p.volatile);
                    if let Some(p) = crate::factors::read(b, daily, k).and_then(|r| r.pace(volatile)) {
                        u.pace = Some(std::rc::Rc::new(p));
                    }
                }
                u.kf_vol = u.pace.as_ref().map(|p| (p.vol, p.rel));
                u.drift = daily.and_then(crate::kalman::ma_drift);
                if self.kalman {
                    u.realized_vol = u.kf_vol.map(|v| v.0).or(u.realized_vol);
                }
            }
            if self.kalman {
                for (sym, (iv, _)) in &m.kf {
                    m.trade_iv.insert(sym.clone(), (*iv, "Kalman filter"));
                }
            }
            self.market = Some(m);
            self.market_ready = true;
            self.rp_views = vec![];
        }
        self.market.as_ref()
    }

    /// `cols` for `Tbl::priced`: none in the shareable report, which has no Pricing setting (it stays at mids).
    pub fn priced_cols<'c>(&self, cols: &'c [&'c str]) -> &'c [&'c str] {
        if self.share { &[] } else { cols }
    }

    /// How open option positions are valued in this report, for the notes that say so: at the header Pricing's
    /// model values (``position_values``, which the analysis was run with) or at quote mids.
    pub fn valued_at(&self) -> &'static str {
        if self.a.bundle.value_at.is_empty() { "at the quote mid" } else { "at the model value (the header's Pricing)" }
    }
    pub fn valued_at_short(&self) -> &'static str {
        if self.a.bundle.value_at.is_empty() { "at quote mids" } else { "at model values" }
    }

    /// What each open option position is valued at under the Pricing setting, when that is the model: its model
    /// value (``rp::model_value``), like the entry prices. Empty when pricing at the mid.
    /// The error band (per share) of each open option position's value when positions are valued at the model
    /// and the Model is the Kalman filter (``rp::model_band``); empty otherwise.
    pub fn position_bands(&mut self) -> std::collections::HashMap<String, f64> {
        let mut out = std::collections::HashMap::new();
        if self.a.bundle.value_at.is_empty() {
            return out;
        }
        let Some(m) = self.market().filter(|m| m.kalman).cloned() else { return out };
        for p in self.a.open_positions.iter().filter(|p| p.is_option) {
            if let Some(b) = rp::model_band(&m, &p.symbol) {
                out.insert(p.symbol.clone(), b);
            }
        }
        out
    }

    /// Model prices, whatever the Pricing setting: each option contract's model value under the header's Model
    /// (``rp::model_value``, never clamped to its quote), and each option underlying at its latest price.
    pub fn model_prices(&mut self) -> std::collections::HashMap<String, f64> {
        let mut out = std::collections::HashMap::new();
        let Some(m) = self.market().cloned() else { return out };
        for sym in m.trade_iv.keys() {
            if let Some(v) = rp::model_value(&m, sym) {
                out.insert(sym.clone(), v);
            }
        }
        for (u, x) in &m.underlyings {
            if let Some(s) = x.spot.filter(|s| *s > 0.0) {
                out.insert(u.clone(), s);
            }
        }
        out
    }

    pub fn position_values(&mut self) -> std::collections::HashMap<String, f64> {
        let mut out = std::collections::HashMap::new();
        let Some(m) = self.market().filter(|m| m.use_model()).cloned() else { return out };
        for p in self.a.open_positions.iter().filter(|p| p.is_option) {
            let Some(v) = rp::model_value(&m, &p.symbol) else { continue };
            out.insert(p.symbol.clone(), v);
        }
        out
    }

    pub fn build(&mut self) {
        self.overview();
        self.performance();
        self.drawdown();
        self.trades();
        self.options();
        if !self.share {
            self.orders();
        }
        self.positions();
        if !self.share {
            self.regt();
        }
        self.notes();
    }

    pub fn to_html(mut self) -> String {
        self.build();
        if !self.rp_views.is_empty() {
            let m = self.market.as_ref().unwrap();
            let payload = json!({"r": rp::R, "when": when(m), "is_open": m.is_open, "views": self.rp_views,
                                 "est_col": if m.is_open { "Est. now" } else { "Est. at open" }});
            let js = serde_json::to_string(&payload).unwrap().replace("</", "<\\/");
            if let Some(last) = self.sections.last_mut() {
                last.2.push_str(&format!("<script type=\"application/json\" id=\"rp-data\">{}</script>", js));
            }
        }
        // today, the next trading day and market holidays (NY), for the web app's DTE badges and order warnings
        let hol: Vec<String> = (0..800)
            .map(|k| self.today() + chrono::Duration::days(k))
            .filter(|d| d.weekday().number_from_monday() <= 5 && !crate::hours::is_trading_day(*d))
            .map(|d| format!("\"{}\"", d))
            .collect();
        let days = format!("<script type=\"application/json\" id=\"exp-days\">{{\"today\":\"{}\",\"next\":\"{}\",\"holidays\":[{}]}}</script>", self.today(), self.next_session(), hol.join(","));
        let days = format!("{}<script type=\"application/json\" id=\"tk-tpl\">{}</script>", days, ticker_template_json());
        if let Some(last) = self.sections.last_mut() {
            last.2.push_str(&days);
        }
        let nav: String = self.sections.iter().map(|(sid, t, _)| format!("<a href=\"#{}\" data-tab=\"{}\">{}</a>", sid, sid, esc(t))).collect();
        let body: String = self.sections.iter().map(|(sid, t, b)| format!("<section id=\"{}\" class=\"tab\"><h2>{}</h2>{}</section>", sid, esc(t), b)).collect();
        let mut span = String::new();
        if let Some(e) = &self.a.equity {
            span = format!("{} – {}", e.dates[0].format("%b %d, %Y"), e.dates.last().unwrap().format("%b %d, %Y"));
        }
        if self.share {
            span.push_str(&format!(" · shared view: $ normalized to a {} account", money(self.notional, false, 0)));
        }
        let script = format!("<script src=\"{}\" integrity=\"{}\" crossorigin=\"anonymous\"></script>", PLOTLY_CDN, PLOTLY_SRI);
        let figs = serde_json::to_string(&self.figs).unwrap().replace("</", "<\\/");
        let generated = if self.share { self.generated.chars().take(10).collect() } else { self.generated.clone() };
        TEMPLATE
            .replace("{{NAV}}", &nav)
            .replace("{{BODY}}", &body)
            .replace("{{SPAN}}", &esc(&span))
            .replace("{{GENERATED}}", &generated)
            .replace("{{PLOTLY}}", &script)
            .replace("{{FIGS}}", &figs)
            .replace("{{PAYOFF}}", PAYOFF_JS)
    }
}
