# Decision: the Backtesting tab replays any stock model through one interface, a trading day at a time

Status: implemented

## Problem

Every chart showed the models at one moment, so there was no way to see how well a model's forecasts and bands had matched what the price then did. More models are coming, so the tab can't be written around one model's insides.

## Decision

The stock models behind the header's Model are one interface (`StockModel` in `engine/src/stockmodel.rs`): from what a model has seen at a moment (its timeframe's bars in the app's download window, and the daily closes before that day plus the price then), it gives draws of the stock's log move over any number of trading days. Model: Kalman filter is the first implementation and takes its forecast from `kalman::stock_moves`, the same function the explorer's moves and the payoff charts' price shading now use. `engine/src/backtest.rs` replays whatever model the request names, at every regular-hours bar, and scores the forecasts. A model lists the timeframes it reads; the tab's Timeframe chips are where its forecasts are made, whose bars are made from those (see [the timeframes' note](2026-12-14-backtesting-timeframes.md)). The download window is the app's own `INTRADAY_DAYS`, sent with the request.

The replay is split into two engine calls: `forecast` (slow: the model runs again at every bar, about 1.7 s per trading day of 5-minute bars in the browser) and `score` (milliseconds). The page asks for one trading day at a time in a worker of its own, keeps each finished day for the page's life, and scores and draws after each day. Changing Forecast ahead only scores again.

## Alternatives considered

One continuous run of the filter over the whole stretch: much faster, but not what the app does live (it reruns the filter over its window at each refresh), so it would test a different model. Replaying Model: Last trade from historical option bars: it takes the options' history, which Dennis put off with the options backtest; the tab says so instead.

## Consequences

A 20-day replay takes about half a minute the first time. Forecasts are made and aimed at regular-hours bars, and their time ahead is counted in regular-hours bars over a session's worth (as trading days), whatever sessions a model reads.
