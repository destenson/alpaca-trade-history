# Decision: Kalman forecasts weight their trading time by the stock's time-of-day pace

Status: implemented

## Problem

The stock pace filter already measured each half hour's pace, but only to read the bars fairly; every forecast then spread its variance evenly over the trading time it covered. Across 22 liquid stocks and ETFs (5-minute bars, late 2026), a 5-minute bar moves about 6 times the session's average variance right after the open, about 4 times over the first half hour, about 0.4 times from 1:00 to 3:30 PM, and about 1.3 to 1.5 times in the last 10 minutes. Replayed on the Backtesting tab 6 bars ahead, forecasts made before 11:00 held 57% (5m) and 63% (15m) of outcomes inside ±1σ and those made from 11:00 to 3:00 held 81% and 82%, against 68%.

## Decision

`hours::span` splits a span's trading time by part of the session (`hours::tod_edges`: 5 minutes at a time over the first half hour and the last 10 minutes, half hours between, the last half hour shortened on an early close), and the stock's pace keeps each part's mean squared 5-minute return against its half hours' average (`Pace::tod`, shrunk toward 1 as the filter's half hours are, scaled so a whole session averages 1). `Pace::moves` runs over the trading time weighted by those factors (`Pace::busy_days`). The open's first 5 minutes have no returns of their own (they are in the gap from the last close to the first bar's close) and take the next 5 minutes' pace. Dennis picked the finer steps at the open and close over half hours alone.

## Measurements

Replays of the 22 symbols, 6 bars ahead (5m over 10 trading days, 15m over 20, 1h over 40), share inside ±1σ by when the forecast was made (before 11:00, 11:00 to 3:00, after 3:00), medians over symbols:

- 5m: even 57%, 81%, 76%; half hours 67%, 71%, 72%; finer 67%, 71%, 71%. Likelihood better than even on 19 of 22.
- 15m: even 63%, 82%, 69%; half hours 67%, 73%, 72%; finer 67%, 72%, 72%. Better on 19 of 22.
- 1h: even 76%, 68%, 67%; finer 71%, 68%, 67%. Better on 11 of 21: 6 hours ahead covers most of a session, so the parts average out.

The finer steps beat half hours alone on 14 of 22 symbols at 5m, 9 of 22 at 15m and 5 of 21 at 1h, by small margins either way.

## Consequences

Every Kalman forecast takes it: the Backtesting tab, the explorer's moves and chance of profit, the payoff shading, the chance of filling. A forecast over whole sessions is unchanged. The 5-minute parts rest on about 14 days of bars each, shrunk toward the stock's average; a stock with an unusual day in its window can show a noisy part.
