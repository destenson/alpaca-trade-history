# Notes for agents

The app reads an Alpaca account's trade history and renders it as one self-contained HTML report plus an options strategy explorer. `README.md` says what it shows and how the numbers are computed; this file says what an agent must know before touching it, one rule or fact per entry, each pointing at the file that owns its detail.

Your own global instructions already cover plain writing, staging, commit messages, and how to report progress. Nothing here repeats them.

## Layout

```
engine/           the analysis engine, in Rust, also compiled to WebAssembly for the page
  src/            the ledger, orders, repricing and the report's HTML; see engine/AGENTS.md
  templates/      the report's HTML template, compiled into the engine
  tests/          behaviour tests and their fixture bundles; see engine/AGENTS.md
web/              the page: fetching, credentials, charts, the strategy explorer; see web/AGENTS.md
scripts/          build_site.py assembles the site; real-account.js drives the page headlessly
.agents/notes/    decisions and the rules for writing them; see .agents/notes/README.md
data/  reports/   your own account data and generated reports; never committed
```

## Commands

```sh
cargo test --manifest-path engine/Cargo.toml    # the engine tests; CI runs this same command
rustup target add wasm32-unknown-unknown        # once, so the engine can build for the page
python3 scripts/build_site.py site              # build the site into ./site
python3 -m http.server -d site 8000             # serve it at http://localhost:8000
cargo run --release --manifest-path engine/Cargo.toml --bin aa-report -- <bundle-dir|bundle.json>
```

Leave `--release` off the test command: release builds turn on link-time optimization and take about a minute per test build. The deployed engine is optimized by `scripts/build_site.py` in any case.

`main` deploys to the site root and `dev` deploys under `/dev/`, both built by `.github/workflows/pages.yml`; a push to `dev` starts that workflow on `main`. Nothing here deploys from your machine.

## Standing orders

- **The page asks the engine one question.** `build_reports` in `engine/src/lib.rs` takes the account bundle and returns the report HTML, the shareable copy, and the numbers the page displays. Analysis belongs in `engine/`; `web/app.js` fetches Alpaca data, hands it over, and shows the answer.
- **Three page files are compiled into the engine.** `web/payoff.js` and `engine/templates/report.html` are pulled in with `include_str!` (`engine/src/report/mod.rs`) so the report and the explorer draw payoff charts with the same function, and `web/benchmarks.js` (`engine/src/analysis.rs`) so the default benchmarks are written once. Editing any of them changes the Rust build.
- **The engine runs without an operating system.** It runs as WebAssembly in a worker: no filesystem, no threads, no clock, no randomness from the machine. Time arrives as a parameter, the Kalman filters are seeded, and math comes from `libm`. Only `engine/src/bin/aa-report.rs` may read the clock or the disk.
- **A user's mistake returns `Err`, never a panic.** `build_reports`' error becomes the page's message. A panic aborts the whole call, and only the panic text survives.
- **Credentials reach Alpaca and nowhere else.** The Content-Security-Policy in `web/index.html` allows connections to `*.alpaca.markets` and this site. A new host, script source, or frame source is a security change: update the policy and the comment above it deliberately.
- **Account data stays out of git.** `data/`, `reports/`, `site/`, `.env`, and `.claude/` are ignored. A bundle, report, or screenshot from a real account is never committed.
- **The engine has fixtures; the page has eyes.** `cargo test` covers the engine, including every bundle in `engine/tests/fixtures/`. The page has no automated tests, so a visible change is checked in a browser (see `web/AGENTS.md`).
- **Each fact has one home.** `README.md` says what is true now. A note in `.agents/notes/` says why a decision was made, what lost, and what it cost. An `AGENTS.md` file says what an agent must do. Do not state the same fact in two of them; link instead.

## Decision notes

A change that picks between defensible options, rests on a fact the code does not show, or gives something up gets a note recording why, what lost, and what it cost. So does an idea worth keeping that is not being built yet. A rename, an obvious fix, or a change an existing note already covers gets no new note.

The layout, the file format, the statuses, and the full test for when a note is warranted are in [`.agents/notes/README.md`](.agents/notes/README.md).

## US trading hours (23/5, since Sunday, December 6, 2026)

US stock exchanges (Nasdaq, NYSE Arca and the other NMS exchanges) now trade almost around the clock on weekdays. This is newer than most models' training data, so don't assume stocks only trade 4:00 AM to 8:00 PM ET.

At Alpaca, stocks trade overnight from **8:00 PM ET**: its overnight venues (alternative trading systems such as Blue Ocean, quotes and trades on the `overnight` data feed) open then, and the exchanges join at 9:00 PM. On Sunday, Dec 6, 2026 the `overnight` feed was quoting at 8:12 PM ET.

| Session (ET) | Hours | Notes |
|---|---|---|
| Overnight | 8:00 PM to 4:00 AM | Counts as the next trading day. 8:00 to 9:00 PM only the overnight ATSs trade (the NMS exchanges pause for processing); from 9:00 PM the exchanges' new overnight session runs too |
| Pre-market | 4:00 AM to 9:30 AM | |
| Regular | 9:30 AM to 4:00 PM | Opening and closing crosses |
| After-hours | 4:00 PM to 8:00 PM | |

- The week runs from 8:00 PM ET Sunday (9:00 PM on the exchanges) to 8:00 PM ET Friday. When an exchange holiday falls Monday to Thursday, overnight trading resumes the evening before the next trading day instead.
- In this app, every session time comes from `web/hours.js` and `engine/src/hours.rs`, which count the overnight session (from 8:00 PM ET the evening before each trading day) as part of the next trading day.
- **Options do not trade overnight.** Options exchanges keep their usual 9:30 AM to 4:00 PM ET hours (4:15 PM for the late-close ETFs, Alpaca's asset attribute `options_late_close`), so option quotes don't change outside them, whatever the stock does, except in the two extended options sessions below.
- **Extended hours for equity options (Alpaca, since December 2026).** A designated list of underliers (Alpaca's asset attribute `has_options_extended_hours`; 29 at launch, reviewed semi-annually) also trades options in an **Early Morning** session, 7:30 to 9:25 AM ET (nothing trades 9:25 to 9:30; orders sent then queue), and an **After Hours** session, 4:00 to 4:15 PM ET (1:00 to 1:15 PM on early-close days; for the designated ETFs that's already their regular session). No sessions on holidays. Orders must be DAY limit orders with `extended_hours: true` (no GTC, no market or stop orders; multi-leg only with option legs); the flag can't be changed by a replace, only by cancel and resubmit; orders sent outside the sessions with the flag queue for 7:30 AM. Quotes and trades are published during both sessions. Expiration-day and 0DTE cutoffs are unchanged. `web/hours.js` keeps the lists (built in, replaced by Alpaca's asset list once the explorer has downloaded it). Sources: [Alpaca: Equity Options Extended Hours](https://docs.alpaca.markets/us/docs/equity-options-eth), [FAQ](https://docs.alpaca.markets/us/docs/equity-options-extended-hours-faq).
- At Alpaca, orders outside regular hours are limit orders with `extended_hours: true` (DAY or GTC); nothing in the API changed. `/v2/clock`'s `is_open` still means the regular session only. Overnight stock quotes and trades come from the `overnight` feed; without a real-time subscription the SIP is delayed 15 minutes, and the SIP leaves out ATS prints.

Sources: [Nasdaq 23/5 trading](https://www.nasdaq.com/23-5-trading), [Alpaca: NMS exchanges 23/5 overnight FAQ](https://docs.alpaca.markets/us/docs/nms-exchanges-235-overnight-dec-6-2026-faq), [Alpaca 24/5 trading](https://docs.alpaca.markets/us/docs/245-trading).

## Editing these instructions

Keep a rule to a few lines and link the file that owns its detail. `engine/AGENTS.md` and `web/AGENTS.md` carry what is specific to their tree; this file carries what applies everywhere. When a rule stops being true, rewrite it here instead of adding a correction beside it.
