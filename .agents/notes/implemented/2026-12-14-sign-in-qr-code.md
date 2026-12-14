# Decision: Overview's QR code carries the keys in the URL fragment, drawn in the page, and only in the full report

Status: implemented

## Problem

Opening the app on a phone meant typing the site's address and both API keys on a phone keyboard. A QR code on the page can carry all three, but the keys can trade on the account, so the code must not leak them, and the shareable view must never carry them.

## Decision

A card at the bottom of Overview (`mountQr` in `web/app.js`) shows a QR code of this page's address (live or `/dev/`, whichever is open). In the full report the address ends in `#k=<key>&s=<secret>&e=<live|paper>`, taken from the keys the tab holds; the card is framed in red and the code is drawn only after **Show QR code** is pressed (the choice lasts for the tab, across refreshes). In the shareable view the code holds only the address. The card is added by the page, so neither downloaded report has it. On opening, the page (`qrKeys`) removes the fragment from its address and history before anything else, seals the keys under the "Keep unlocked" device key (a non-extractable AES key in IndexedDB) with no passphrase, saves a record that holds no keys (`sealed: true`), and opens the report (`sealScanned`); when the device already has keys saved, it only fills the form, so they aren't replaced unasked. When the seal is gone (Lock, Forget, 30 days without a visit) the page drops that record and shows the key form. The code is drawn by `web/qr.js` (byte mode, level M, versions 1 to 20).

## Alternatives considered

A third-party QR service or library from a CDN: the first would receive the keys, the second would be a new script source in the Content-Security-Policy; the encoder is about 200 lines.

Keys in the query string: it is sent to GitHub Pages and lands in its logs; the fragment never leaves the browser.

Opening the shareable view on the other device: that view is built in the browser from the account, the site has nowhere to hold a copy, and a report is far larger than a QR code holds (under 3 KB), so a code without keys can only open the sign-in form.

Keeping the keys only in the page's memory: Chrome on Android hands a TradingView link to its app and reloads the page on the way back, which signed the phone out. Keeping them in the tab's `sessionStorage` survives that but holds them in plain text. Saving them with "Remember" stores them unencrypted, since a passphrase can't travel in the code. Asking for a passphrase on the phone means typing, which the code exists to avoid.

## Consequences

Anyone who sees the revealed code, or a photo of it, has the keys; the red frame and the reveal button are the only guard. A phone's camera or scanner app may keep the scanned address in its own history. On the scanning device the keys can't be read out of the browser profile, but any script on the site's origin can ask the browser to decrypt them, as with Keep unlocked; Lock there signs the device out until the next scan.
