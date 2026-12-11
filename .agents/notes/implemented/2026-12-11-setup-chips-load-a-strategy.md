# Decision: a setup chip loads a vertical spread aimed at the setup's levels

Status: implemented

## Problem

The Strategy explorer's "72-day MA and Bollinger setups" list grouped symbols by setup, but a chip only loaded the symbol. The user wanted a click to also load a strategy, expiration and strikes that take advantage of the move the setup implies.

## Decision

A chip in a setup's group loads that setup's strategy, read from the MA and bands of the chip's longest timeframe (`setupStrikes` and `SETUP_PICK` in `web/strategies.js`). Each strike is the nearest listed one:

- With the trend, near the MA: a debit vertical (bull call or bear put spread) from the price toward the band in the trend's direction, 60 to 80% of the way as below (`moveTarget`).
- Back to the MA from a band: a debit vertical from the price toward the MA: 80% of the way when the MA is flat or moving away, down to 60% as its slope over the expiration's bars would cover the whole gap, since the price and the MA tend to meet as both move (`moveTarget`).
- Bouncing off a band: a credit vertical (bull put or bear call spread) sold just beyond the band, bought one default strike width further out.
- Rejected (the MA moved at least 0.5σ against the setup over the last 18 bars, with 12 of their closes on the far side of the MA; a one-bar tick against it counts as flat): the breakout the other way, a debit vertical from the price to 2σ beyond it, because the user trades rejected setups as breakouts.

The expiration is the first one at least a third of the MA's 72 bars away, in trading sessions (about 24 for Daily, 3 for 1h, 1 for 15m, 0 for 5m and 1m), and never less than 4 trading sessions out, to limit theta decay. "No setup" chips and the "Breaking from their group" chips still load only the symbol, since they imply no target.

## Alternatives considered

Credit spreads for every setup (the other idea in each group's tooltip) sell premium rather than buy the expected move; the user asked to take advantage of the move, so debit spreads aim at the target except where narrow bands leave too small a move to buy. Loading a rejected setup's own strategy was the first proposal; the user chose the breakout.

## Consequences

The strategy follows the timeframes turned on: the same symbol can load a different trade after a timeframe is toggled. The bouncing setups' long leg uses the builder's default width, which needs the expiration's quotes, so the strikes are placed when the quotes arrive, not when the chip is clicked.
