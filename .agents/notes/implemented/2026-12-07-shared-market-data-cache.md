# Decision: every market-data request goes through one cache, and stock bars are kept on the device in their own database

Status: implemented

## Problem

The report, its live updates and the Strategy explorer each downloaded their own stock bars, snapshots, option chains and clock. One symbol's daily bars could be downloaded five times in one page, every Refresh downloaded two weeks of 5-minute bars again although only the last few minutes could have changed, and every new page downloaded the same history again.

## Decision

`web/data.js` keeps every stock bar (per symbol, timeframe, feed and adjustment), stock and option snapshot, option chain and the clock. The Alpaca client's methods in `web/app.js` call into it, so every caller shares it. A request it covers is answered from it while fresh (30 seconds for bars, 4 for quotes), or for as long as the market data can't have changed: stock data while no stock session has traded since it was downloaded (`stockLive` in `web/hours.js`), option data while the options market has stayed closed (from 15 minutes after a close to the next open). Otherwise only the bars that could still change are asked for: from the bar that was still open 20 minutes before the last download (the full feed's last 15 minutes can't be queried on free plans), in one download for the symbols asked for (other kept symbols' latest bars no longer ride along: nobody had asked for them, so they were mostly downloaded for nothing); earlier bars than kept are downloaded on their own. Adjusted daily history is downloaded again in full every 7 days, since dividends rewrite it.

Stock bars other than 1-minute ones are also saved in their own IndexedDB database, `alpaca-analyzer-bars`, one record per symbol, timeframe, feed and adjustment under a hashed id, encrypted with the report cache's non-extractable key, and loaded by the next page. Intraday bars older than 120 days are dropped from it. Lock, "Forget saved keys" and entering new keys delete it. Since December 14, stock and option snapshots, option chains, the market clock (while closed) and the explorer's daily lists of listed contracts go into the same database when they're downloaded while their market is closed, and are read from it until it opens: a reload after hours downloaded every option quote, chain and contract list again (130 requests for the screeners alone). Those records are listed with a drop time (5 days) in `localStorage`, and deleted after it when a page loads, so the database isn't read through to find them.

## Alternatives considered

Storing the bars in the report's own saved history (the `alpaca-analyzer` database's cache record) would mix a new format into data the live app reads: `/dev/` shares the origin, and so the storage, with the live app. A separate database is never opened by the live app's older code. Overlapping the last few final bars on each download to catch a split or dividend was dropped: it re-downloaded unchanged bars every refresh, and the report catches splits from its split activities and the weekly full download. A cache per feature, as before, is what caused the duplicate downloads.

## Consequences

Refreshes, new pages and the explorer download only bars that are new since the last download. Bars served from the cache can be up to 30 seconds old, where each caller used to download its own. 1-minute bars are downloaded again by each page (six days for the latest session's model prices), to keep the saved data small.
