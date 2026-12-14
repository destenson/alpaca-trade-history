# Decision: a take-profit travels with the order, in its client order id

Status: implemented

## Problem

A take-profit on an opening option order was saved only in the browser that set it (`localStorage`). A second device signed in with the same keys, such as a phone, could not see it, so the closing order was placed only if that one browser was open when the order filled. The page has no server, so the only state every device shares is the Alpaca account.

## Decision

When the app places or replaces an opening option order with a take-profit, it sets the order's `client_order_id` to `tp<percent>-<random UUID>` (Alpaca allows up to 128 characters, unique per order). Every device reads the percent back from the order (`tpTagOf` in `web/app.js`): an open tagged order is followed like a locally saved one, and a tagged order that filled while the device was closed is picked up from the closed orders. The closing order keeps its fixed id `tp-<opening order id>`, which Alpaca accepts only once, and before placing it each device looks that id up (`GET /v2/orders:by_client_order_id`, 404 when absent), so a closing order placed elsewhere is never repeated, even after it filled or was cancelled. A fill this device did not see while open is acted on only while the account still holds the contracts that filled.

The browser's own entry still wins on that device: changing or removing a take-profit without changing the order is saved there only (a removal is kept as an `off` entry so the tag is not taken up again).

## Alternatives considered

Replacing the order to rewrite its tag whenever only the take-profit changes would keep every device in step, but each replace gives the order a new id and can cost its place in the queue, for a change that today sends nothing to Alpaca.

Leader election between devices, or syncing the browser's list through some other channel, needs shared state or a server the page does not have; Alpaca's unique `client_order_id` already makes "first device wins" safe without one.

## Consequences

Any open device acts on the fill, and two devices can never place the same closing order. A take-profit changed or removed later without touching the order disagrees between devices until the order is changed: another device follows the percent saved with the order. Orders placed before this change, or outside the app, carry no tag and keep working only in the browser that saved them. Each check downloads the closed orders submitted since the last one (the first is the report's own download).
