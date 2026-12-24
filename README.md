# alpaca-trade-history

Portfolio and trade analytics for an **Alpaca** brokerage account, as a web app that runs entirely in your
browser: **[open it here](https://destenson.github.io/alpaca-trade-history/)**. It pulls your full activity
history, rebuilds every position with FIFO lot matching, groups option legs into strategies, and shows an
interactive report you can also download as one self-contained HTML file. From the report you can also
change, cancel and place limit orders (see [Placing and changing orders](#placing-and-changing-orders));
nothing is sent to Alpaca until you confirm it. When what a new order requires at its limit (bought option legs in full, each at the price it would fill at when the order fills at the limit; stock at 50%), plus what today's purchases and your other open orders require, would exceed the Special Memorandum Account (SMA: the Reg T excess that can cover new purchases) Alpaca reported at the last close, the popup shows a red Reg T call warning.

## What's in the report

| Tab | Contents |
|---|---|
| **Overview** | Equity vs. net deposits vs. SPY/QQQ bought with the *same deposits on the same days* · KPI tiles, including **Reg T due at today's close** and **Reg T for open orders** (long options have no loan value, so Reg T requires every one bought in a session to be paid in full at its close, even if sold again the same day; stock bought, including shares delivered by an assignment or exercise, needs its 50% initial margin) · P&L attribution waterfall (stocks, options, unrealized, dividends, interest) reconciled to the account's P&L |
| **Performance** | Account equity is rebuilt from your activity for every account chart: cash, shares at each day's close, and option contracts at their closing trade on days they traded, otherwise at a Black-Scholes estimate from their last trade (never Alpaca's marks, which can sit at the closing side of wide quotes); the latest day uses live quote mids · Time-weighted return vs. benchmarks · cumulative $ P&L vs. buy & hold · daily realized P&L (lots closed each day) · monthly returns · daily-return scatter with β/α, correlation, up/down capture · rolling 21-day volatility, Sharpe and beta · risk/return table (time- and money-weighted returns, Sharpe, Sortino, Calmar, max DD) |
| **Drawdown** | Underwater curve vs. benchmarks · dollar drawdown · worst drawdown episodes |
| **Trades** | *Closed positions only.* Cumulative realized P&L (stocks/options) · P&L distribution · holding period vs. P&L · realized P&L by underlying · **your trading vs. just holding the underlying** (every name with closed lots, first trade → last closed lot) · P&L by entry weekday and hour · trade timeline · sortable table of every closed lot |
| **Options** | P&L and win rate by strategy · cumulative P&L by strategy · P&L by DTE at entry and by time in trade · calls vs. puts, debit vs. credit · how positions ended (closed, expired, assigned, exercised) · P&L by underlying · return-on-risk distribution · moneyness at entry · **roll chains** · **payoff diagrams for open positions** (at expiration + estimated value at the next open, re-priced like open orders with the same editable price/IV inputs; shares count in 100-share lots, odd lots are left out) · position Greeks · **option profits reinvested in the underlying** (whole shares each name's winning positions would have bought at the closing day's price, vs. what you hold; a with-losses variant for comparison) · strategy table |
| **Orders** | Unfilled option strategy orders projected **at your limit price**: risk/reward bars with IV-implied probability of profit for every order · table with mid, natural, edge vs mid, max profit/loss, reward/risk, breakevens · payoff explorer per order and for all orders on one underlying, overlaid on what you already hold there · **a card per underlying**, alphabetical, with the same order picker (all its orders together, or one order); clicking an order's row in the order, payoff or fill tables picks it there and scrolls to it · **live**: quotes, positions and open orders are re-checked every 15 seconds, on every tab and at any hour, and the report redraws in place when they move; with keys entered, order events, stock prints (IEX, up to 30 symbols) and option quotes (up to 200 contracts) stream over Alpaca's websockets instead, so those are only downloaded when an order changes or when a stream isn't connected · **chance of filling** per order within 1/2/3/5/8 trading sessions and, for GTC, before it expires (Monte Carlo on the underlying at implied vol, re-pricing the spread every half hour) · **re-pricing when the stock moved after the close**: each leg's IV is calibrated to its own last quote, then re-priced (Black-Scholes) at the latest after-hours/overnight print and the time left at the next open (counted in trading days: weekends and NYSE holidays don't decay), with editable prices and IV changes per underlying that update estimates, table and charts live in the page. Closing and stock orders (take-profits) are counted, not projected. Never in the shareable view. |
| **Positions** | Unrealized P&L by position · concentration · holdings table (each stock's weight in account equity, P&L at natural and if its closing order fills; click a row for its transactions) · **stock transactions** (one stock's entries and exits since the position was opened, with realized P&L, running shares and cost, and what is left of each entry adding up to the unrealized P&L) · **dividends reinvested in the stock** (whole shares each stock's dividends would have bought at each pay day's close, cash left, value now, dividend return on cost with and without reinvesting, vs. the shares bought since; Vs. plan and Price now place a limit buy) |
| *Every ticker* | Links to Alpaca's trade page for it (new tab); the 📈 next to it opens the TradingView chart, and hovering it previews TradingView's mini chart |
| *Every chart* | A **Log** button switches the value axis to a signed log scale: log for large values, −log(−x) for large negatives, linear within a small band around zero so it passes through 0; ticks and hover show real values; the choice is remembered per chart |
| **Reg T** | What the close requires under Reg T (long options bought today in full, stock bought today including assigned or exercised shares at 50% initial margin, purchases sold again the same day included) against the Special Memorandum Account (SMA) Alpaca reported at the last close · today's purchases · open orders that buy, each at its limit, with the price each bought leg would fill at and the margin it requires · what each past close required. Never in the shareable view. |
| **Method & data checks** | Ledger vs. broker position reconciliation, fee treatment, warnings |

Strategies detected: long/short calls and puts, covered calls (shares held at entry), cash-secured/short
puts, bull/bear call and put verticals, calendars, diagonals, straddles, strangles, risk reversals,
butterflies, iron condors/butterflies, reverse condors, double verticals, ratio spreads, and a
"custom N-leg" fallback.

## Options strategy explorer

The full report has a **Strategy explorer** tab that builds option strategies on the real chain in your
account and places them. Pick a symbol (the names you hold are one click away, or type any ticker) and a
strategy (single calls and puts, verticals, straddles, strangles, iron condor and butterfly, call and put
butterflies, and the share-based covered call, protective put and collar; ratio spreads and the risk reversal
are left out, since their naked short legs aren't allowed at Alpaca),
and choose **Buy** or **Sell** for the whole strategy. Expirations and strikes are dropdowns of the
contracts Alpaca lists as tradable, priced from Alpaca's live option quotes; the strike handles on the
P/L-at-expiration chart can be dragged and snap to listed strikes. Max profit and loss, breakevens and
reward/risk are shown both at the mid and at the natural price (pay the ask, take the bid). A checkbox adds
your open position in that name to the chart, kept separate from the new trade.

The **Extended-hours and index options** list shows, besides those held, the underliers whose options Alpaca trades in the Early Morning and After Hours sessions (its `has_options_extended_hours` list) and the indexes whose options it trades (regular session only). Their symbols join the most active ones in the screener lists below.

The **Put/call premium skew** list sorts the held, open order, typed and most active, extended-hours and index symbols by how the market prices their calls against their puts on the first expiration at least a week out: the implied volatility of the 25-delta call minus that of the 25-delta put (each the out-of-the-money strike whose Black-Scholes delta is nearest 25), as a share of the at-the-money implied volatility. Symbols go under **Calls richer (bullish)** or **Puts richer (bearish)**, largest skew first; a chip's tooltip shows its numbers, and clicking it loads a debit vertical the way the skew points: it buys the strike nearest the price and sells the 25-delta strike of the richer side (a bull call spread or a bear put spread).

The **Put/call tail odds** list reads the same symbols and expiration from the shape of the prices instead. Through up to 15 out-of-the-money puts below the price, and up to 15 calls above it, each with a quote no wider than half its mid, it fits the log of the mid as a parabola in the strike. A price curve's slope at a strike is the market's discounted chance of finishing beyond it, so the two fits give the odds of a move beyond 2σ down and 2σ up (the same percentage move either way, σ from the at-the-money implied volatility; nearer when a fit doesn't reach that far). Near the price a put skew puts *more* weight just above the price, so the odds are read in the tails, where it shows the intuitive way. Symbols go under **Upside odds higher (bullish)** or **Downside odds higher (bearish)**, largest gap first, and a chip loads the debit vertical toward the higher odds, buying the strike nearest the price and selling the strike nearest the reading point.

Index options (VIX, SPX, XSP, DJX) load like any symbol; their weekly roots (VIXW, SPXW, SPXO, DJXW) load and count as their index. Alpaca has no price for an index, so each expiration's price is implied by its own quotes (put-call parity at the strikes where the call and put mids are closest; for VIX, the future that expiration settles against), and the model values solve each contract's last trade at that price. The status line marks it **(implied)** and shows the index's latest daily close beside it, which the chart marks with a dotted line; the closes come from Yahoo Finance with each deployment (`indices.json`).

Under the chart, the live price panel downloads the chosen contracts' quotes every 15 seconds while the tab
is open and the market is open (it stays still while the market is closed) and plots the strategy's natural, mid and far-side price over time, with the bid/ask spread and how
much the mid has moved in the last minute. Your limit price follows the mid until you type one or drag the
limit line; **Place order…** opens the same review-and-confirm popup as the order editor, with that limit
filled in, and sends one multi-leg order for the option legs (shares are not part of the order).

**Include my open positions** (off by default) brings your positions into the whole tab: badges on the
symbols, a list of your option positions in the loaded name (one per expiration, with the shares when they
make it a covered call, protective put or collar), your position and the combined P/L on the chart, and a
"+ your position" column in the figures. Each position can be loaded into the builder at its cost, closed
through the usual closing-order popup, or rolled: set up the new strategy in the builder and **Roll…**
sends one order that closes the old legs and opens the new ones (two orders when it needs more than 4 legs).

Your open orders that open option positions are badged on the symbol chips and listed under the symbol.
**Load** copies one into the builder (as the named strategy it matches, or as a custom strategy) with its
limit and quantity, to place as a new order; **Edit** does the same and changes that order itself. **Update order…** changes its limit in place when only the price
changed; with other strikes, legs or quantity it cancels the order and places the new one, and puts the
original back if Alpaca rejects the new one.

**Scan the chain for strategies** ranks every defined-risk strategy (each sold call or put covered by a bought
one) across every listed expiration, priced at the mid, with the natural price, spread and spread %, max profit and
loss, reward/risk, breakeven move, chance of profit and expected P/L. The last two assume a lognormal price at expiration at
that expiration's at-the-money implied volatility, with no drift. Filter any column by typing under its header:
`>=40`, `<=10`, `100..400` (between), `..30` or `5..` (one end open), a number on its own, or text the Strategy,
Expiration or Strikes column contains. Filters apply at once, without a new scan, except DTE, which also limits which
expirations the scan downloads. Sort by any column, and click a row to load it into the
builder. Candidates are flagged when they trade a contract you hold or have an open order on, or one a
higher-ranked candidate also trades ("overlaps #3"); a checkbox hides each kind. Candidates whose whole profit zone lies outside the model's ±2σ range of the price at expiration are left out unless a checkbox lets them through.

## Backtesting

The header's **Model** also offers **3-factor** and **5-factor**: Fama and French's factors (the market, size and value; the 5-factor model adds profitability and investment). Options are valued as at Kalman filter; the stock is split into what its factors explain and its own moves. The published factors (Kenneth French's data library, downloaded with each deployment into `factors.json`) are daily and weeks old, so each factor's 5-minute returns come from ETF bars (SPY, IWM, IWD, IWF, QUAL, USMV), weighted to follow the published factors on the days both have. A stock's betas start from a regression of its daily returns on the published factors and are followed through its 5-minute bars by a Kalman filter; the chance of filling and of profit simulate its factors' part and its own part, each at the pace its bars show. At these Models the Strategy explorer shows a **Factors** line under the loaded symbol's moving averages (its betas, how much of its moves they explain, its own move today in σ), and a **Breaking from their group** list that sorts the held and most active symbols into above, below or in line with their factors (an own move of at least 2σ over the last bar of a timeframe turned on; Daily: the session so far).

At Model: Kalman filter the stock's forecasts (the explorer's moves, the chance of profit and of filling, the payoff charts' shading, the Backtesting tab) are centered where a pull toward its hidden fair value takes it: a Kalman filter over its daily closes splits each move into a part that moves the fair value (80%) and a gap that closes by 5% a trading day, so a one-off move is partly expected back and a move that holds is taken up within a few weeks.

The full report's **Backtesting** tab replays the stock model the header's **Model** picks over a symbol's recent trading days and shows how its forecasts did. Pick a symbol (typed, held, from Cboe's most active options, or any you have traded), a timeframe, how far ahead to forecast (6 or 12 bars, or to the session's close; daily bars, made at the close, can't look to it) and the period, whose choices depend on the timeframe: 5m 1, 5, 10 or 20 trading days; 15m 5, 10, 20 or 40; 1h 10, 20, 40 or 60; 2h 20, 40, 60 or 120; 4h 40, 60, 120 or 250; Daily 60, 120 or 250. The timeframe is where the forecasts are made and what they look ahead in; the model still reads the bars it reads live (Kalman filter: 5-minute bars), and the longer timeframes' bars are made from those, starting at each session's open (a session's last 1h, 2h or 4h bar is shorter when the bar doesn't fit it), so they download nothing else. At the end of every regular-hours bar of the timeframe the model forecasts from what the app would have had then: the bars in its download window up to that moment, and the daily closes before that day. The rolling band coverage takes one session, or as many whole sessions as make at least 20 forecasts (1h: 3, 2h: 5, 4h: 10, Daily: 20). The tab shows the share of outcomes inside the ±1σ and ±2σ bands (ideal 68% and 95%), the band size (the errors' spread in σ, ideal 1), the bias, the center's error against assuming no move, and how often a called move had the right direction; and charts of the price against the forecasts and their bands (forecasts some bars ahead as one shaded cloud of every bar's forecast from the price it was made at, each a normal curve in log price at every bar ahead, summed where they overlap, the latest bars' running past the last close; forecasts of the session's close as bands at the time each was made; no center lines), the errors over time, the bands' rolling coverage, the error 1 to 12 bars ahead against no move, and the errors' distribution against a normal curve. The replay runs a trading day at a time, so the charts fill in as the days come in; finished days are kept until the page is reloaded. Model: Last trade takes the stock's spread from option trades and can't be replayed from the stock's bars yet. Neither can 3-factor and 5-factor, which also read the factor ETFs' bars and the published daily factors.

Every forecast of a stock's move at Model: Kalman filter (the Backtesting tab's, the explorer's moves and chance of profit, the payoff charts' price shading, the chance of filling) counts two things apart: the trading time of the regular sessions it spans, at the pace the stock's 5-minute bars show within sessions, and each break between sessions it crosses, at the variance of the stock's gaps from a close to the next open. The gaps' variance comes from the gaps in the bars (a weekend's or holiday's counted as 1.2 overnight ones), shrunk toward 0.8 of a session at the stock's usual pace as if ten gaps showed that; a break under way when the forecast is made counts as the share of its clock time still ahead. So a forecast made near the close and aiming past the next open is far wider than one within a session, and the price shading at the next open is the gap alone. The trading time is also weighted by the time of day: each stock's own pace in each part of the session (5 minutes at a time over the first half hour and the last 10 minutes, half hours between), from its 5-minute bars, against its session average, so the same half hour of trading counts for more at the open and near the close than in a quiet afternoon (the open's first 5 minutes, inside the gap from the last close, take the next 5 minutes' pace). The volatility the explorer shows is the one from close to close, sessions and gaps together.

## Using it

Open the [web app](https://destenson.github.io/alpaca-trade-history/), paste an Alpaca API key and secret
and press the button. Building the report only reads from Alpaca; the key is used to send orders only when
you confirm one in the order popup, so use a paper-account key if you want to try that safely. Options on
the form: live or paper account, benchmarks, an analysis start date (default: the start of the funded equity history), and
whether to remember the keys on this device.

## Placing and changing orders

The web app is not read-only: clickable prices in the report open an order popup that can **change,
cancel or place limit orders** on the account the key belongs to (`PATCH`, `DELETE` and `POST /v2/orders`).
Every action takes two clicks: the first shows exactly what will be sent (price, quantity, time in force,
cash paid or received if it fills, and a buying-power check where the risk is defined), the second sends it.
After a change the report refreshes. Order controls exist only in the web app: a downloaded report
(full or shareable) can't send anything.

| Opened from | What it can do |
|---|---|
| **Orders** tab: an open order's limit price | Change the limit price; for a stock limit order also the share count; switch time in force between **DAY** and **GTC**. Alpaca replaces the order in place; where it can't (an order in `accepted` state, or a time-in-force change on a multi-leg order), confirming the change cancels the order and places it again with the change instead, in the same step, and puts the original back if the new one is rejected. New option orders default to **DAY**. **Cancel order…** cancels it outright. On an order's payoff card, **Explore** opens an opening option order in the Strategy explorer to change it there. |
| **Options** tab: an open position's unrealized P&L | Place a new limit order closing that position (all legs reversed, up to 4 legs), priced either directly or from a target profit against the position's cost basis. When other open orders already close any of its contracts (e.g. legging out of a position that has a closing order for all of it), confirming cancels them and places the new order in the same step, and places them again at their old prices if Alpaca rejects the new one (outside market hours Alpaca holds the cancel of an order already at the exchange until the open and keeps its contracts reserved, so the popup says to try again once the market opens and cancels nothing); contracts they closed that the new order doesn't are left with no closing order. A closing order that would leave a short call without a long call (same underlying, same or later expiration) or 100 shares, or a short put without a long put or the options buying power to secure it, is stopped before anything is sent. |
| *In the popup*, for a new stock closing order | Add a **stop-loss** (stop or stop-limit): the order becomes an OCO, take-profit limit plus stop, whichever fills first cancels the other. Changing an open plain order doesn't offer it; changing an open OCO can change its stop. Alpaca has no OCO for options, so this is stocks only. |
| *In the popup*, for an option order that opens a position | Tick **Take-profit when filled** and enter a profit as a % of the premium (at most the strategy's max profit at the limit). Alpaca has no bracket or OTO for options, so the app does it: once the order is done with a fill (filled, or cancelled or expired after a partial fill), it places a GTC closing order for what filled, every leg reversed, priced from the actual fill. It listens to the trade stream's order events and checks again whenever it downloads the open orders (load, refresh), so it works only while the app is open; one missed while closed is placed on the next load. The take-profit is saved with the order at Alpaca (in its client order id), so **any device signed in to the account** acts on the fill, and only the first one places the closing order; a fill none of them saw is acted on only while the account still holds what filled. Changing or removing the take-profit without changing the order is saved in this browser only, and other devices keep following the one saved with the order. The order's limit shows a **TP n%** badge. A closing order already open for those contracts is never doubled. |
| **Options** tab: option profits reinvested in the underlying | **Vs. plan**: place a new limit buy of the whole shares that name's option profits would have bought beyond what you hold (or change the open limit buy for it, if there is one); the quantity stays editable. **Price now**: always place a new limit buy at the current price, even next to an open one, prefilled with those shares minus the ones still to fill on open limit buys (at least 1); quantity and price stay editable. |
| **Positions** tab: dividends reinvested in the stock | **Vs. plan**: place a new limit buy of the shares that stock's dividends would have bought beyond the ones you bought since the plan's first buy (or change the open limit buy for it, if there is one); the quantity stays editable. **Price now**: always place a new limit buy at the current price, prefilled with those shares minus the ones still to fill on open limit buys (at least 1); quantity and price stay editable. |
| *Cancelled in the last day* (list below the report) | Option limit orders cancelled in the last day and not placed again: **Re-place…** places the same legs and quantity again at a price you choose. |

All orders are limit orders (the only market order possible is a triggered stop-loss without a stop limit).
Closing orders only ever close (part of) a position Alpaca lists. The page never reloads itself for a new deployment while the popup is open.

## Sharing a report publicly

The normal report is a full record of your account. To publish one, switch to the **Shareable** view and
download that instead:

| Kept as-is | Normalized | Removed |
|---|---|---|
| Returns, drawdowns, Sharpe/Sortino, β, win rates, return on risk, benchmark comparisons, strategy/DTE/outcome breakdowns, symbols traded, trade dates | Account curves become the growth of $10,000; aggregate dollar charts are per $10,000 of average equity | Deposits/withdrawals, account size, open positions, payoff diagrams & Greeks, unrealized P&L by name, quantities, intraday times (and the entry-hour chart), per-trade prices, fees and dollar P&L |

Per-trade rows show percentages only. That's deliberate: a dollar amount next to a known contract price
and a 1-lot trade would let someone back out the normalization factor, and from it your account size.
Name, email, account number and API keys are never written to any report.

## Web app (GitHub Pages)

`web/` is a static page that runs the same analysis for anyone with Alpaca keys, entirely in their
browser: it calls Alpaca's API directly (Alpaca allows browser access; reads for the report, and the order
requests you confirm, see [Placing and changing orders](#placing-and-changing-orders)) and runs the
analysis engine in `engine/`, written in Rust and compiled to WebAssembly (about 0.5 MB compressed). Nothing is sent to any other server. A full report builds in under a second.

* **Engine**: `engine/` (Rust) does the whole analysis and renders the report. The page talks to it
  through a small C ABI (`aa_alloc`, `aa_run`, `aa_out_ptr/len`, `aa_panic_ptr/len`), so no generated
  glue code is needed.

* **Keys**: held in memory by default (**Refresh** re-runs with them, no re-entry). "Remember keys on this
  device" stores them in `localStorage`; add a passphrase and they're stored AES-GCM-encrypted
  (PBKDF2-SHA256). Without one they're plain text, readable by any page on the same origin (all of a
  user's `*.github.io` project sites share one).
* **Keep unlocked (30 days)**: after one passphrase entry, the keys are also encrypted under a random,
  **non-extractable** WebCrypto key kept in IndexedDB, so the page opens straight into the report. The
  window slides with each visit; **Lock** or "Forget saved keys" ends it. While unlocked, same-origin
  scripts could ask the browser to decrypt, but the key bytes can't be read or copied out of the profile.
* **Open on another device**: a card at the bottom of Overview (in the page only, never in a downloaded file)
  has a QR code of this page's address. In the full report it also carries the keys this tab holds, after the
  `#`, which browsers never send to the server; it's framed in red and stays hidden until **Show QR code** is
  pressed. The page that opens removes them from its address and history and keeps them as **Keep unlocked**
  does, sealed under the non-extractable device key with no passphrase, so it opens straight into the report until
  **Lock**, Forget, or 30 days without a visit (on a device that already has keys saved, it fills the form and waits
  for Analyze).
  The code is drawn in the page (`web/qr.js`), so the keys never reach a QR service. In the shareable view the
  code holds only the address, so the other device starts at the sign-in form.
* **Data cache**: past activities, daily bars and equity history are kept in IndexedDB (encrypted under their
  own non-extractable key), so a refresh downloads only what's new. While the market is closed since the last
  download, a refresh checks just positions and open orders (2 requests), plus stock prices while an
  after-hours/overnight session trades; anything else comes from the saved copy. Option quotes downloaded after the close (from 15 minutes after it) are kept until the next open, by the report's refreshes and live updates and by the strategy explorer: only contracts and chains not loaded yet are downloaded. They're saved on the device too (with stock quotes taken while no stock session trades, the market clock, and the explorer's lists of listed contracts for the day), so reloading the page or opening a screener after a reload downloads them again only once their market has opened. Bars are re-downloaded in
  full weekly and after splits. **Re-download everything** bypasses it; Lock and Forget delete it.
* **Isolation**: a Content-Security-Policy limits network access to Alpaca's hosts and this site; the
  report's charting library comes from a pinned CDN with an SRI hash. The report is drawn straight into the
  page (its styles scoped to the report box), so it runs with the page's access. Both the full and the
  shareable report can be downloaded; a downloaded file has no keys and can't send orders.
* **Updates**: every build gets new file names (`app.js?v=<build>`, `engine-<build>.wasm`), so a
  browser reload never runs a stale cached copy. On opening, the page checks for a newer deployment (bypassing the browser's and GitHub's
  caches, which keep `index.html` for up to 10 minutes) and moves to it by itself, so a plain reload
  is always enough. It also checks on **Refresh** and when you return to the tab, and reloads into it (back to the same report tab when kept
  unlocked; otherwise it offers a reload button).
* **Deploy**: `.github/workflows/pages.yml` runs the engine's tests, builds the site with
  `python3 scripts/build_site.py site` (needs `rustup target add wasm32-unknown-unknown`), and publishes it. One-time setup: repo **Settings → Pages →
  Source: GitHub Actions**.
* **Local preview**: `python3 scripts/build_site.py site && python3 -m http.server -d site 8000`.

## How the numbers are computed

* **Effective prices (cost ÷ quantity, fees included).** Every fee is folded into the fill it belongs
  to before lots are matched. Fees carrying an `order_id` (OCC clearing) go to that order's fills;
  daily regulatory fees go to that trade date's fills: TAF/REG to sells, ORF/OCC per option contract,
  CAT to every execution. Entry/exit prices, realized P&L, and open cost basis are all net of fees. The
  broker's gross price and average cost are kept for comparison.
* **FIFO lots** per symbol, long and short, with options at a ×100 multiplier.
* **Expirations / assignments / exercises** close the option at $0; the delivered stock (`OPTRD`) is
  booked at the strike, matching how Alpaca records it.
* **Splits** rescale open lots preserving basis; **spin-offs** are booked at Alpaca's reference price
  (flagged in the notes).
* **Returns** are time-weighted (Modified Dietz, daily, flows at the start of the day), so deposits never
  count as performance. Benchmarks are simulated with your exact deposits. The risk/return table also shows the
  money-weighted return (the internal rate of return of your deposits and withdrawals), over the whole period and
  annualized, where money that was in the account longer counts for more.
* **Buy & hold per symbol** (Trades tab): your peak capital committed to that name up to your last
  closed lot, invested in the underlying on your first trade date and sold on that last close. Capital is the
  net cash paid for everything open in that name at once (a spread counts its net debit, a net credit counts as
  nothing), measured after all fills that share a timestamp, such as an assignment and an exercise.
* **Ignore** (the button beside Refresh): the symbols and fills you tick are left out of every tab, as if they
  never happened. A symbol takes every activity, position and order in it, and an underlying takes its option
  contracts. The fills list has every activity that changed a position: order fills, and the assignments,
  exercises, expirations and share deliveries they brought. A fill is taken out on its own, and when the ticked
  fills would leave a symbol's net position different from what the account holds, a red warning names it with
  its position before and after. Search and From/To dates narrow the fills list. The list is saved in this
  browser.
* **Bug reports and feature requests**: Ctrl+click anything on the page, or point at it and press Ctrl+B, for a
  popup that names it, takes a note, and shows the report's text to edit. Copy report puts it on the clipboard;
  Open GitHub issue opens it as a new issue on this repository, which is public, for you to submit. Table and
  tile values are left out.
* **Reconciliation**: the ledger's open quantities are compared to Alpaca's positions; any mismatch
  (e.g. history that starts mid-position) is listed on the notes tab.

## Development

The analysis lives in `engine/` (Rust); the page is `web/`. With a Rust toolchain:

```bash
cargo test --release --manifest-path engine/Cargo.toml
```

```bash
rustup target add wasm32-unknown-unknown
```

```bash
python3 scripts/build_site.py site && python3 -m http.server -d site 8000
```

`engine/src/bin/aa-report.rs` renders a saved data bundle without the browser:
`cargo run --release --manifest-path engine/Cargo.toml --bin aa-report -- <bundle-dir|bundle.json> > out.json`
prints `{full, share, summary, warnings, alerts}` (the HTML of both views and the summary). A bundle
directory holds `activities.json` (raw Alpaca activities) and/or `activities.csv`, `portfolio_history.json`,
`positions.json`, `account.json`, `bars.json` (`{symbol: [{t, c}]}`), and optionally `prices.json`,
`option_snapshots.json`, `orders.json` (raw `/v2/orders?status=open&nested=true`), `stock_snapshots.json`
(`{feed: {symbol: snapshot}}`) and `clock.json` (raw `/v2/clock`). The CSV form:

```csv
activity_type,time,symbol,side,qty,price,net_amount,sub_type,order_id
FILL,2026-08-05T13:39:23Z,INTC260821C00102000,buy,2,6,,,
CSD,2026-08-21,,,,,1000,,
OPEXP,2026-08-21,PLTR260821C00185000,,-1,,0,,
FEE,2026-08-05,,,,,-0.05,OCC,<order id>
```

If no FEE rows are present, daily fee totals from `portfolio_history.json` are allocated instead.
