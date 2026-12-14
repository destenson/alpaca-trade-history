//! The stock price models behind the header's Model dropdown, as one interface: what a model forecasts for the
//! stock from what it has seen up to a moment. The Backtesting tab (``backtest``) replays any model through it
//! without knowing how the model works; a new model is a new ``StockModel`` and an entry in ``model``.

use crate::hours::Span;
use crate::kalman;
use crate::util::Ts;

/// What a model has seen at a moment: the stock's closes on the timeframe it reads, in every session (oldest first,
/// over the window the app downloads), and its daily closes before that day followed by the price at that moment.
pub struct Seen<'a> {
    pub tf: &'a str,
    pub closes: &'a [(Ts, f64)],
    pub daily: &'a [f64],
}

/// A model's forecast at one moment.
pub trait Outlook {
    /// ``n`` draws of the stock's log move over the span ``s`` (``hours::span``) from the price then, sorted.
    fn moves(&self, s: &Span, n: usize) -> Vec<f64>;
}

pub trait StockModel {
    /// The timeframes whose bars it reads (``backtest::TIMEFRAMES`` ids), the first one its usual.
    fn timeframes(&self) -> &'static [&'static str];
    /// Why it can't be replayed from the stock's own bars, if it can't (it needs other history).
    fn not_replayable(&self) -> Option<&'static str> {
        None
    }
    /// Its forecast from what it has seen; None when that's too little.
    fn outlook(&self, seen: &Seen) -> Option<Box<dyn Outlook>>;
}

/// The model behind the header's Model dropdown value ``id``.
pub fn model(id: &str) -> Option<&'static dyn StockModel> {
    match id {
        "kalman" => Some(&KalmanFilter),
        "trade" => Some(&LastTrade),
        "ff3" => Some(&FactorModel(3)),
        "ff5" => Some(&FactorModel(5)),
        _ => None,
    }
}

// ------------------------------------------------------------------------------------- Kalman filter
/// Model: Kalman filter: the stock's pace from its 5-minute bars (``kalman::Pace``) and the pull toward its hidden
/// fair value from its daily closes (``kalman::fair_gap``), as every other figure at that Model takes them
/// (``kalman::stock_moves``).
pub struct KalmanFilter;

struct KalmanOutlook {
    pace: kalman::Pace,
    gap: Option<f64>,
}

impl Outlook for KalmanOutlook {
    fn moves(&self, s: &Span, n: usize) -> Vec<f64> {
        kalman::stock_moves(&self.pace, self.gap, s, n, 1)
    }
}

impl StockModel for KalmanFilter {
    fn timeframes(&self) -> &'static [&'static str] {
        &["5m"]
    }
    fn outlook(&self, seen: &Seen) -> Option<Box<dyn Outlook>> {
        if seen.tf != "5m" {
            return None;
        }
        let reg: Vec<(Ts, f64)> = seen.closes.iter().copied().filter(|p| crate::hours::in_regular_hours(&p.0)).collect();
        let pace = kalman::pace_of_closes(&reg, false)?;
        Some(Box::new(KalmanOutlook { pace, gap: kalman::fair_gap_of(seen.daily) }))
    }
}

// ------------------------------------------------------------------------------------- Last trade
/// Model: Last trade: the stock's spread comes from its options' implied volatility, so replaying it takes their
/// trades' history, which the app doesn't download yet.
pub struct LastTrade;

impl StockModel for LastTrade {
    fn timeframes(&self) -> &'static [&'static str] {
        &[]
    }
    fn not_replayable(&self) -> Option<&'static str> {
        Some("Last trade takes the stock's spread from its options' trades, so replaying it needs their history, which comes with the options backtest. Pick Kalman filter in the header's Model to replay that model.")
    }
    fn outlook(&self, _: &Seen) -> Option<Box<dyn Outlook>> {
        None
    }
}

// ------------------------------------------------------------------------------------- 3- and 5-factor models
/// Model: 3-factor and 5-factor (``factors``): the stock's pace from its factors and its own moves, which takes the
/// factor ETFs' bars and the published factors at each moment, which the Backtesting tab doesn't download yet.
pub struct FactorModel(pub usize);

impl StockModel for FactorModel {
    fn timeframes(&self) -> &'static [&'static str] {
        &[]
    }
    fn not_replayable(&self) -> Option<&'static str> {
        Some("The factor models read the factor ETFs' bars and the published daily factors as well as the stock's, which the Backtesting tab doesn't download yet. Pick Kalman filter in the header's Model to replay that model.")
    }
    fn outlook(&self, _: &Seen) -> Option<Box<dyn Outlook>> {
        None
    }
}
