# Notes for agents: the engine

`engine/` turns raw Alpaca account data into every number and every chart the app shows. It builds two ways: a Rust library for the tests and for `bin/aa-report`, and a WebAssembly module the page loads in a worker. The rules that apply everywhere are in [`../AGENTS.md`](../AGENTS.md).

## Modules

- `lib.rs` — `build_reports`, the one entry point: bundle JSON and options JSON in, the report HTML, the shareable copy and the page's numbers out. Also the hand-written WebAssembly interface (`aa_alloc`, `aa_free`, `aa_run`, `aa_kf`, `aa_factors`): strings in, one JSON string back, no bindgen and no glue file.
- `ledger.rs` — activities to events to FIFO lots, closed trades and option combos.
- `analysis.rs` — assembles every table the report needs from a bundle.
- `report/` — renders an analysis to self-contained HTML, one module per tab. Charts are Plotly JSON specs whose colours are `var:<token>` strings the browser resolves from CSS custom properties.
- `hours.rs` — market hours: the NYSE calendar (holidays, early closes) and every session time, the 23/5 overnight session included. A session time anywhere else in the engine is a bug; `web/hours.js` holds the same rules for the page.
- `reprice.rs` — option prices after the underlying moved but the quotes did not.
- `orders.rs` — open orders and what each would do if it filled.
- `fillodds.rs` — Monte Carlo chance an order's limit is reached.
- `forecast.rs` — one-month forecast paths for the account's curves.
- `fairvalue.rs` — daily equity rebuilt from the ledger at fair value rather than Alpaca's marks.
- `fullypaid.rs` — what a day's purchases require under Reg T.
- `interpret.rs` — other readings of an open multi-leg position.
- `metrics.rs` — equity curve, cash-flow-adjusted returns, drawdowns, risk ratios, benchmarks.
- `reinvest.rs` — option profits reinvested in the underlying.
- `kalman.rs` — the Kalman filters behind the header's Model setting.
- `factors.rs` — the 3- and 5-factor models: intraday factor returns from ETFs fitted to the published daily factors, and each stock's betas through a Kalman filter.
- `stockmodel.rs` — the stock price models behind the header's Model, as one interface (what a model forecasts from what it has seen). A new model goes here; the Backtesting tab replays any model through it.
- `backtest.rs` — the Backtesting tab: a model replayed bar by bar, and how its forecasts did.
- `share.rs` — the analysis with dollars normalized and account details removed.
- `optmath.rs`, `occ.rs` — Black-Scholes and payoff curves; option symbol parsing.
- `glossary.rs` — tooltip text, keyed by the label the report shows.
- `util.rs` — number formats, rounding, New York time. It mirrors the behaviour the report was written against on purpose; route formatting through it rather than formatting at a call site.
- `jv.rs` — lenient accessors for the raw Alpaca JSON.

## Tests

`cargo test --manifest-path engine/Cargo.toml` runs two suites.

- `tests/engine.rs` — ledger and accounting behaviour at the level of a few fills, plus `fixtures_build`, which builds every fixture bundle.
- `tests/features.rs` — one test per feature: orders, repricing, fill odds, reinvestment, readings of open positions, the shared view, the Trades tab.

A fixture is a pair in `tests/fixtures/`. `NN_topic.json` holds the bundle, in the shape `bundle_from_json` reads and the same shape as an on-disk bundle. `NN_topic.opts` holds the options passed to the run (`benchmarks`, `combo_window`, `start`); a missing file reads as `{}`, but the fixtures spell their options out. `NN` orders the fixtures and `topic` names the behaviour.

Add a fixture when an input shape is not covered, and assert the expected numbers in `features.rs` rather than in the fixture. A fixture with no test reading it only proves the engine did not crash on it.

## Rules

- **Stay WebAssembly-safe.** The library runs on `wasm32-unknown-unknown`: no filesystem, threads, clock, or machine randomness, and `libm` for math. Time arrives as `now` or `now_ms` from the caller, and every Kalman filter is seeded.
- **`bin/aa-report.rs` is the only file with an operating system.** It reads a bundle from disk and reads the clock; nothing it calls may.
- **Return `Err` for anything a user can cause.** The error becomes the page's message. A panic aborts the call and only the panic text reaches the page.
- **JSON order and float form are part of the output.** `serde_json` is built with `preserve_order` and `float_roundtrip`, so an object keeps the order you inserted it in and a float round-trips exactly. Build ordered output from `IndexMap` or `BTreeMap`: the same analysis through a `HashMap` would order its keys differently on every run.
- **The engine is pure.** The same bundle, options and `now` produce the same HTML and the same numbers. Do not cache an answer keyed on anything the caller did not pass in; the one cache in `lib.rs` lives for a single page and is keyed on the bundle and options it was given.
