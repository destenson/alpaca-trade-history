# Decision: live quotes and order events come over Alpaca's websockets, held by one tab and shared

Status: implemented

## Problem

Every live update (every 15 seconds) downloaded positions, open orders, option snapshots and stock snapshots again, whether or not anything had moved.

## Decision

`web/stream.js` opens three websocket connections: the trading stream's `trade_updates`, a stock stream (trades only; the app reads no stock quotes) and the options stream (quotes and trades). Streamed prints and quotes are written into the shared cache (`web/data.js`), whose snapshots of streamed symbols are then kept for five minutes instead of four seconds; the five-minute download brings the Greeks, implied volatility and daily bar the streams don't carry, and never replaces a newer streamed print or quote. While the order stream is connected, positions and open orders are downloaded only after an order event, after a reconnection (events may have been missed), or every five minutes in case something changes them without an event (an assignment or exercise).

Alpaca allows one connection per account and endpoint, and the live app, `/dev/` and every extra tab share one origin. So one tab per account holds the connections (a Web Lock named for the account) and passes what it receives to the others on a BroadcastChannel; every tab sends it the symbols it wants every 30 seconds. The report's symbols (positions, then open orders) come before the Strategy explorer's, within the free plan's caps: 30 stock symbols, 200 option contracts. Anything past a cap is downloaded as before.

The stock stream follows the header's Feed: `sip` asks for the full feed's stream and takes IEX's when the plan refuses it; otherwise IEX. Options try OPRA, then the indicative feed. The options stream sends MessagePack even to a browser (checked: its first frame to a browser that sends no `Content-Type` header is binary), so `stream.js` has its own small encoder and decoder instead of a dependency.

## Alternatives considered

Each tab opening its own connections: the second tab, or `/dev/` beside the live app, is refused (error 406) and polls, so the saving disappears exactly when several tabs are open.

Streaming the overnight feed too: it is a separate subscription on a separate endpoint; its snapshots are still downloaded as before.

## Consequences

A minute of live updates with the market open went from 26 requests to 10 in a local test against a fake stream (what's left: the overnight stock snapshots, the clock and the bars). Keys are needed in the page: a socket can't carry the cloud proxy's injected headers, so the cloud sessions' empty-key runs don't stream. The Content-Security-Policy allows `wss://stream.data.alpaca.markets`, `wss://api.alpaca.markets` and `wss://paper-api.alpaca.markets`. Nothing about streaming is stored: the IndexedDB history the live app and `/dev/` share is unchanged.
