# Decision: every market-data request goes through one in-memory cache, and nothing new is saved to IndexedDB

Status: implemented

## Problem

The report, its live updates and the Strategy explorer each downloaded their own stock bars, snapshots, option chains and clock. One symbol's daily bars could be downloaded five times in one page, and every Refresh downloaded two weeks of 5-minute bars again although only the last few minutes could have changed.

## Decision

`web/data.js` keeps every stock bar (per symbol, timeframe, feed and adjustment), stock and option snapshot, option chain and the clock for the page's lifetime. The Alpaca client's methods in `web/app.js` call into it, so every caller shares it. A request it covers is answered from it while fresh (30 seconds for bars, 4 for quotes), or for as long as the market data can't have changed: stock data while no stock session has traded since it was downloaded (`stockLive` in `web/hours.js`), option data while the options market has stayed closed (from 15 minutes after a close to the next open). Otherwise only the bars that could still change are asked for: from the bar that was still open 20 minutes before the last download (the full feed's last 15 minutes can't be queried on free plans), in one download for every symbol kept at that timeframe, feed and adjustment; earlier bars than kept are downloaded on their own. Overlapping the last few final bars to catch a split or dividend rewriting adjusted history was dropped: it re-downloaded unchanged bars on every refresh, and the report already catches splits from its split activities and its weekly full download.

## Alternatives considered

Persisting the cache in IndexedDB would also speed up the first load of a page, but `/dev/` shares the origin, and so the saved data, with the live app: a new store or format written by one version and read by the other is a risk for a gain the saved report history already mostly gives (it keeps daily bars, activities and equity history between visits). A cache per feature, as before, is what caused the duplicate downloads.

## Consequences

Refreshes and the explorer reuse what the report downloaded. The first load of a page downloads as much as before where the saved history doesn't cover it. Bars served from the cache can be up to 30 seconds old, where each caller used to download its own.
