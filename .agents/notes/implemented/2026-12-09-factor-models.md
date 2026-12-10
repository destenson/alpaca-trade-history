# Decision: the 3- and 5-factor models build intraday factors from ETFs fitted to the published daily factors

Status: implemented

## Problem

Fama and French's factors (Kenneth French's data library) come only as daily, weekly and monthly series, published weeks late. The header's Model works on 5-minute bars during the session, so the published factors alone can't say what a stock's factors did in the last bar.

## Decision

Both. `scripts/build_site.py` downloads the daily 3- and 5-factor files with each deployment into `factors.json` (keeping the deployed copy when the library can't be reached, as `active.json` does; the page can't fetch it itself, since the Content-Security-Policy allows Alpaca and this site only). The engine (`engine/src/factors.rs`) fits each factor as a ridge regression on six ETFs' daily excess returns (SPY, IWM, IWD, IWF, QUAL, USMV) over the days both have, then applies those weights to the ETFs' 5-minute returns. A stock's betas start from a regression of its daily excess returns on the published factors (about 500 calendar days of daily bars) and are followed through its 5-minute bars by a linear Kalman filter whose state is [alpha, the betas], each a random walk. The noise is scaled by time of day (each half hour and the closing bar), fitted from the stock's own innovations in a few passes: without it the closing auction's bar read as a 3σ to 8σ move for most stocks. The stock's pace is the pace particle filter run on its factors' part and on its own part, added.

## Alternatives considered

Fixed ETF spreads per factor (IWM minus SPY for size, IWD minus IWF for value, QUAL minus SPY for profitability) need no published data, but there is no ETF for investment and the spreads don't match the published factors' scale, so daily betas couldn't anchor intraday ones. The published daily factors alone would only work on daily bars. Hidden factors estimated across many stocks (an information filter) need many stocks' bars at every request and give factors without names.

## Consequences

The investment and profitability factors' ETF mixes follow the published ones loosely (about 0.55 to 0.65 of their daily variance in late 2026; the market about 1.0, size about 0.8). The Backtesting tab can't replay these Models yet, since it downloads only the stock's bars. The factor ETFs' bars (two weeks of 5-minute bars, 500 days of daily bars) are downloaded once an hour at these Models and sent with each report run.
