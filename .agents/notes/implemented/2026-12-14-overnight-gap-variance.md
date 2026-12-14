# Decision: stock forecasts add a gap's variance at each break between sessions instead of spreading it over the session

Status: implemented

## Problem

The Kalman filter's stock pace reads regular-hours 5-minute bars only, and it counted the move from one session's last bar to the next one's first inside the next session's first half hour. The filter's pace therefore carried the gaps spread evenly over the 78 bars of a session, and every forecast scaled that pace by trading time alone. A forecast that crossed a close took a few bars' share of the gap instead of the whole of it.

Replaying the model over 38 trading days (October 20 to December 11, 2026) on 12 liquid stocks showed it: forecasts 6 five-minute bars ahead that crossed a weeknight caught the outcome inside ±1σ 25% of the time, across a weekend 16%, against 85% within a session (ideal 68%). The gap from the close to the open carried 40 to 70% of a day's variance in those stocks.

## Decision

The pace filter leaves the moves across a break out of its half hours (`kalman::half_hours_of`), so `Pace::intra` is the pace within sessions, and the gaps it sees go into `Pace::gap`, the variance of an overnight gap (`kalman::gap_var`): the gaps' mean square, a weekend's or holiday's counted as `WEEKEND_GAP` (1.2) overnight ones, shrunk toward `GAP_PRIOR` (0.8) of a session at the stock's usual pace as if `GAP_PRIOR_N` (10) gaps showed that. `Pace::vol` stays the close-to-close volatility, sessions and gaps together.

Every forecast names the instants it runs between, and `hours::span` turns them into the sessions' trading time and the breaks crossed (overnight ones and longer ones apart; a break under way at the start counts as the share of its clock time still ahead, linear in clock time). `Pace::moves` draws the fat-tailed moves over the sessions' time as before and adds one normal draw for the gaps. The Backtesting tab, the explorer's moves (the page sends instants, `until`, instead of trading days), the chance of profit, the payoff charts' price shading (the next open's shading is now the gap still ahead) and the chance of filling (a gap step at each break, and before the first session while the market is closed) all take it.

With it, the same replay put 69% of the weeknight-crossing outcomes 6 bars ahead inside ±1σ and 90% inside ±2σ, 63% and 90% across a weekend, and 76% and 95% within a session.

## Alternatives considered

A year of daily opens and closes as the prior for each stock's gap: about as well calibrated in the replay (68% against 69% for the fixed ratio), but the app's daily bars carry closes only, and adding opens would change the bars saved on the device, which the live app shares with /dev/. The window's gaps alone, with no prior: as calibrated on average, but nine or ten gaps swing with a single earnings gap.

Reading the extended-hours and overnight bars in the filter: the model would see part of the gap as it happens, but those sessions trade thinly and at their own pace, and the overnight session only started on December 6, 2026, so there is no history to fit it on.

Scaling the gap with the filter's current pace (a busy week's gaps larger): not tested; the fixed estimate was already calibrated.

## Consequences

Forecasts within a session are narrower (in the replay, 76% inside ±1σ instead of 85%: still wider than the ideal, from the fat tails and the time of day's shape, which this doesn't touch), forecasts across a break are wider, and forecasts over several days keep about the same total spread. A 0DTE's chance of profit is computed from a narrower spread than before. Weekend crossings still came out somewhat narrow in the replay (63% inside ±1σ); `WEEKEND_GAP` is a judgment between a year of daily bars (0.95) and the late 2026 bars (about 1.5). Earnings gaps sit inside the mean: a forecast across an ordinary night is a little too wide while one lands in the window, and one across an earnings night too narrow.
