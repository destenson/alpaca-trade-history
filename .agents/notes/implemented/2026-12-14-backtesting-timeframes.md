# Decision: the Backtesting tab's longer timeframes are made from the bars the model reads

Status: implemented

## Problem

The Backtesting tab ([the tab's note](2026-12-09-backtesting-tab.md)) replayed a model only on the timeframes it reads, which for Model: Kalman filter is 5-minute bars, so it could only test forecasts a few minutes to a session ahead over at most 20 trading days. Dennis asked for 15m, 1h, 2h, 4h and daily backtests, each with a reasonable lookback.

## Decision

A backtest timeframe is where the forecasts are made and what "bars ahead" counts in, not what the model reads. `engine/src/backtest.rs` makes each timeframe's bars from the bars the model reads (`bars_of`): regular hours only, starting at each session's open, the last bar of a session shorter when the timeframe doesn't fit it (1h: 9:30 to 15:30 then a half hour; 2h: three of two hours then a half hour; 4h: four hours then two and a half; early-close days shorter still), and a daily bar for each whole session. A forecast's time ahead is the trading time those bars actually span (`next_lengths`), in sessions of 390 minutes. The model is replayed exactly as before, on its own bars in the app's download window, so a 4h backtest tests the same model the app runs live.

The Period choices, picked by Dennis from three sets offered, keep the longest run of each timeframe at or under about as many forecasts as the 20-day 5-minute run: 5m 1/5/10/20, 15m 5/10/20/40, 1h 10/20/40/60, 2h 20/40/60/120, 4h 40/60/120/250, Daily 60/120/250 trading days. Each timeframe remembers its own period. The rolling coverage chart takes whole sessions making at least 20 forecasts, since one session of daily or 4h forecasts is one or two points. While a long replay comes in, the charts are scored and drawn at most every 1.5 s rather than after every day.

## Alternatives considered

Feeding the model the timeframe's own bars (Alpaca's 1Hour, 2Hour, 4Hour or 1Day): the Kalman filter's pace is built from 5-minute bars in half-hour slots, so this would test a different model from the one the app runs, and Alpaca's multi-hour bars are aligned to the clock rather than the session. A shorter or a longer set of periods: shorter gives too few daily forecasts to judge; longer needs up to two years of 5-minute bars and runs of a minute or more.

## Consequences

The longest choices download up to a year of 5-minute bars for the symbol (about seven requests the first time; the device keeps only the last 120 days of them). On SPY a 250-day 4h replay takes about 19 s and a 250-day daily one about 9 s the first time. A session's short last bar is counted as a bar, so "6 bars ahead" on 4h spans three sessions rather than 24 hours.
