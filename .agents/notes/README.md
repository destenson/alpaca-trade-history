# Decision notes

A decision note records one decision: why it was made, what lost, and what it cost. It holds the reasoning that code and `README.md` cannot carry — those two say what is true now, a note says why, and what changing it would give up.

Notes are ordinary markdown files in this directory. Nothing reads them automatically except an agent following [`../../AGENTS.md`](../../AGENTS.md).

## Where a note lives

The path carries the status and the date: `.agents/notes/{proposed,implemented,rejected}/yyyy-mm-dd-topic-title.md`.

- `proposed/` — a proposal that is not built, or only partly built. Writing one is how an idea worth keeping survives the conversation that produced it.
- `implemented/` — the decision shipped. Keep it true to the code: when a later change moves a file, renames a function, or alters a default the note names, fix the note in that same change. Never rewrite an implemented note into a different decision; write a new note and cross-link the two.
- `rejected/` — considered and declined. Keep it only while it stops someone making that mistake again; otherwise delete it.

The date is the day the topic was first proposed. Cross-references between notes are relative markdown links to the file, never a number or a bare title, so a note that moves leaves a broken link rather than a silent misdirection.

## When to write one

When a change picks between options that were each defensible, rests on a fact the code does not show, or gives something up that a reader would otherwise try to restore. A fact the code does not show is a data source's quirk or timing, a session or holiday rule, an accounting or tax convention, a venue's behavior, a licensing or privacy constraint.

One note per decision. When an existing note already owns the subject, update it instead of adding a second file, and when a decision reverses an earlier one, keep both and link them.

## The file

```markdown
# Decision: <the decision, as a statement>

Status: proposed | implemented | rejected — <one line, only for rejected>

## Problem

What was wrong or missing, written so it stands on its own.

## Decision

What was decided. In `proposed/` this section is `## Proposal` and may use the future
tense; in `implemented/` it is present tense and describes what shipped.

## Alternatives considered

Each alternative that was genuinely on the table and why it lost — one short paragraph
each. Recording that there were no alternatives is better than inventing one.

## Consequences

What the decision bought and what it cost or ruled out. In a proposal this is where the
risks go.
```

A note is read by someone who sees the repository and not the conversation that produced it. Write the facts, not the process: no session links, no review commentary, no account of how the work went, no checkboxes tracking progress. If a sentence only makes sense to someone who was there, delete it or restate it.

Small is good. A note a reader can check against the code in a minute is more likely to stay true than a page of history.

## Keeping notes from rotting

A note that no longer matches the code is worse than no note, because it reads as authority. When you change something a note relies on, fix the note in the same change. When a note has been overtaken by a new decision, move the old one to `rejected/` only if its reasoning still prevents a mistake; otherwise delete it and let the new note stand alone.
