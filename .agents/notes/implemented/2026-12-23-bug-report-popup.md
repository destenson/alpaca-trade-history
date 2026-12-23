# Decision: bug reports open from a shortcut on the thing itself, as text

Status: implemented

## Problem

Reporting a bug or asking for a feature meant describing in words which tab, card, table, column and row it was about. The site is static on GitHub Pages, so it has no server to send a report to.

## Decision

Ctrl+click on anything, or Ctrl+B for whatever is under the pointer, opens a popup (`web/bugreport.js`) that names the spot and takes a note. Its two buttons are the same for everyone: Copy report, and Open GitHub issue, which opens a prefilled issue the reader submits under their own account. The smallest thing under the pointer is picked, including parts of charts and of open popups. The report leaves out table and tile values and drops dollar amounts from quoted words, because the repository and its issues are public.

## Alternatives considered

A Report button in the tab bar that starts a picking mode: it takes space in a bar that already overflows, and needs an extra click.

Filing the issue from the page: it needs a GitHub token in the page or a server to hold one.

A screenshot in the report: the page would have to redraw itself as an image, which can miss the very visual bug being reported, and a prefilled link can't carry one. The reader pastes their own.

## Consequences

Ctrl+click no longer opens a link in a new tab. Nothing on the page says the shortcuts exist, and there is no way to open the popup on a touch screen.
