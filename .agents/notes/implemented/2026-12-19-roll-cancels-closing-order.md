# Decision: a roll cancels the position's open closing order and carries its take-profit over

Status: implemented

## Problem

A take-profit's closing order (or any open limit order closing the same contracts) keeps those contracts reserved at Alpaca, so a roll order that closes them is refused. Rolling also lacked a way to weigh rolling against simply closing.

## Decision

Roll… (strategy explorer, `rollOrder` in `web/strategies.js`, `rollOrderFrom` and the order popup in `web/app.js`) treats the open orders closing the roll's closing legs like the Close… popup does: they are listed, cancelled, the roll is placed, and they are placed again if Alpaca rejects it. When one of them is a take-profit's closing order (`tp-<id>`), its percent (the opening order's tag, else worked out from the opening fill and the closing limit) prefills the roll's own take-profit, which follows only the contracts the roll opens (`tpOpenOf`), priced from their fills. Pressing Roll… moves the builder to the next listed expiration at the same strikes. In roll mode the builder's figures add Close now, Close now P/L, Roll net, and the new position's chance of profit and expected P/L, from the same distribution the scan ranks by (`oddsBase`).

## Alternatives considered

Leaving the closing order in place and letting Alpaca refuse the roll: the roll could never be placed while a take-profit was open. Shifting strikes by how far the stock moved since opening: not asked for; the same strikes are kept and can be moved with the strike buttons.

## Consequences

Cancel and re-place is two steps, so outside market hours (when Alpaca holds a cancel until the open) the roll is refused before anything is sent, as for Close…. A roll needing more than 4 legs is still two orders: close first, then open.
