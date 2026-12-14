# Decision: the Kalman stock model is pulled toward a hidden fair value instead of carrying the moving average's drift

Status: implemented

## Problem

At Model: Kalman filter the stock's forecast was centered where the velocity of its 72-day moving average took it (a log move per trading day, times the days ahead). Replayed on the Backtesting tab's Daily timeframe, 6 bars ahead, that center was further from the outcome than assuming no move on every one of 30 stocks and ETFs tried (about 4% worse in RMS error over the last 250 trading days, and over the last 1,000), and right about the direction half the time. Dennis asked for a pull back toward the average instead, perhaps as a hidden state that resists the trend.

## Decision

`kalman::fair_gap_of` runs a two-state Kalman filter over the stock's daily closes (the last one may be the price now): each log close is a hidden fair value, a random walk, plus a gap from it that closes by `FAIR_REVERT` (5%) a trading day. A day's move goes `FAIR_PERMANENT` (80%) into the fair value and the rest into the gap, so a one-off move is mostly kept and partly expected back, and a move that holds is taken up within a few weeks. The forecast's center over `days` trading days is the gap times 1 − 0.95^days (`kalman::pull`), with no trend term. Every figure that took the drift takes the pull instead: the Backtesting tab, the explorer's moves and chance of profit, the payoff charts' shading, the Orders tab's chance of profit and of filling.

Dennis picked this design from four offered. The two parameters are fixed, at the values that measured best on the 30 symbols (rho 0.95 against 0.8 and 0.9, permanent share 0.8 against 0.5 and 0.95); they are not fitted per stock.

## Alternatives considered

Dropping the drift and centering on the price (no move): as accurate as this on the measurements, and simpler; Dennis preferred a model that can pull back. A pull toward the 72-day moving average itself with no drift: a half-life short enough to change the forecast line (20 or 40 days) was 1% to 7% worse than no move on daily bars; 80 days or more was about neutral. The drift damped to a quarter: 0.2% to 0.5% worse than no move. Pulling toward the moving average projected along its trend: worse than the drift alone.

## Consequences

The forecast line still follows the price with the forecast's delay: a forecast that is about no move is, by its nature, the price when it was made. On the Backtesting tab the center's error is now about that of no move (a little better on some symbols, a little worse on others), and the band and bias tiles are unchanged in kind. Fixed parameters may suit some stocks worse than others; fitting them per stock (by the filter's likelihood over its history) is the next step if a symbol shows a clear bias.
