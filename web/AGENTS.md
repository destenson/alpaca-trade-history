# Notes for agents: the page

`web/` is the page itself. There is no build step: `scripts/build_site.py` copies this directory into the site, adds the compiled engine, and stamps every file with a build hash so a browser never serves a stale copy. The rules that apply everywhere are in [`../AGENTS.md`](../AGENTS.md).

## Files

- `index.html` — markup, the Content-Security-Policy, and the theme applied before first paint. `engine/templates/report.html` is the *report's* template, compiled into the engine, and is not this file.
- `app.js` — credentials, the Alpaca client, the saved report history (IndexedDB), the run, and the report's tabs. Its sections are marked with `// ---- name` headers; put new code under the section it belongs to rather than at the end of the file.
- `strategies.js` — the Strategy explorer, the prices it asks for, the feed choice, the Kalman request.
- `backtest.js` — the Backtesting tab: downloads the bars, asks the engine for the replay a trading day at a time, each day split over its workers (one per CPU core but one), and draws the answer.
- `hours.js` — market hours: the NYSE calendar and every session time, the 23/5 overnight session included (the engine's twin is `engine/src/hours.rs`). Never write a session time anywhere else.
- `data.js` — the shared market-data cache every bar, snapshot, option chain and clock request goes through (via the Alpaca client), so the report and the explorer never download the same data twice. Add a new market-data request as an Alpaca method that calls into it.
- `stream.js` — Alpaca's websocket streams (order events, stock prints, option quotes), held by one tab per account and shared with the others; what it receives goes into `data.js`'s cache.
- `benchmarks.js` — the default benchmarks (the only place they are written; the engine compiles it in, so keep it one array of quoted symbols).
- `qr.js` — QR codes drawn in the page (Overview's "Open on another device" card), so a code carrying the keys is never sent to a QR service.
- `bugreport.js` — the bug report popup (Ctrl+click or Ctrl+B): names the spot picked and writes the report's text. It leaves numbers out, because a GitHub issue is public.
- `payoff.js` — the payoff chart drawing, shared with the report because the engine compiles this file in.
- `style.css` — theme tokens and layout.
- `engine-worker.js` — starts the engine in a worker, so a run never blocks scrolling.

## Rules

- **No build step and no dependencies.** The page is plain ES modules served as files. The one third-party script is Plotly from a CDN, named in the Content-Security-Policy. Do not add a bundler, a package manager, or a framework.
- **Credentials reach Alpaca and nowhere else.** They sit in `localStorage` under `alpaca-analyzer.credentials.v1`, encrypted with a passphrase when the user sets one (PBKDF2-SHA256, 310,000 iterations, AES-GCM), and optionally sealed under a non-extractable device key in IndexedDB for "keep unlocked". The policy in `index.html` is what makes the guarantee true: a new `connect-src`, `script-src`, or `frame-src` entry is a security change.
- **One payoff renderer.** `payoff.js` is compiled into the engine, so the report and the explorer must not grow two ways to draw the same chart.
- **Colours come from CSS.** The report's chart specs name colours as `var:<token>`, and the page's charts read the same custom properties, so a colour change is a change to `style.css`.
- **The theme is set before first paint.** `data-theme` on `<html>` comes from the saved choice (`alpaca-analyzer.theme`) inside a blocking script in `index.html`; do not paint first and correct afterwards.
- **No automated tests.** A visible change is checked in a browser. `node scripts/real-account.js --url http://localhost:8000` opens the page in headless Chromium, presses Analyze, and aborts every write request to Alpaca; it needs Playwright on the machine, since there is no `package.json` here. Its screenshots show a real account: post them in the private project, never commit them.
