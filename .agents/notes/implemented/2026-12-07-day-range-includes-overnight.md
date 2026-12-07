# Decision: the shaded day range counts a trading day from 20:00 the evening before, overnight session included

Status: implemented

## Problem

The P&L charts shade the underlying's range over the last day. It covered 4:00 to 20:00 New York, so after 23/5 trading began (December 6, 2026) the overnight session's prints never showed in it until the pre-market opened.

## Decision

A trading day's range runs from the overnight session's start at 20:00 the evening before to the end of after hours at 20:00 (`sessionHiLo` and `dayRange` in `web/strategies.js`, with `tradingDayOf` in `web/hours.js`), as Alpaca counts the overnight session toward the next trading day. Both the default and the overnight feed's latest prints count toward the current day. The report saves these per-day ranges as `session_days`, leaving the older `session_hilo` (4:00 to 20:00 days) to the live app, which reads the same saved history.

## Alternatives considered

Keeping 4:00 to 20:00 left the shading blind to overnight moves for eight hours a day; Dennis chose to include the overnight session.

## Consequences

The shading can be wider than before on days with overnight moves. Bars from 20:00 on a Friday or before a holiday count toward no day, because no session trades then.
