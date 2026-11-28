# Glass over the board: design language

The visual language of arbiter's interface. It replaces the earlier "Calm Infrastructure"
language (graphite surfaces, borders over shadows, no parallax), which this file used to
describe.

**Where it applies.** The Svelte interface in `web-ui-svelte/` is built in this language. The
React interface in `web-ui/` still shows the earlier look and is not being restyled.

## The idea

Two layers, with a strict division of work between them.

- **The board** is the background: an isometric circuit board with bundles of wires running
  to a central chip and small modules standing on it. It gives the product its identity. It
  is decoration and nothing else.
- **Glass panels** float above the board and hold everything the user reads or operates.

The guiding feeling is a control surface for something alive: a little luminous, but calm
enough to read tables on for hours.

## The board

- **It never carries data.** No wire, module or pulse stands for a job, a run or a worker.
  A picture that had to stay truthful for every possible installation could not stay
  readable, and a decorative one that looked meaningful would mislead.
- It is fixed behind the page and drifts slowly as the page scrolls: 150px over the first
  2500px scrolled, then it holds. The amount depends on distance scrolled, not on the page's
  length, so it sits in the same place on every page for the same scroll.
- Each section looks at a different part of the board (a fixed offset per section).
- Pages that are mostly tables and text use the **calm** board: dimmer, with no moving
  parts. The Overview shows it at full strength.
- With reduced motion requested, nothing on the board moves.

## Glass panels

- **All text and controls sit on a panel, never directly on the board.**
- A panel is translucent and blurs what is behind it, with a light top edge, a thin inner
  line, an accent line along the bottom, and a shadow underneath. Depth comes from these;
  panels are not outlined boxes.
- Two diagonal rays of light cross the glass. They are fixed to the window, not to each
  panel: every panel shows the part of one shared light field behind it, so a ray continues
  from one panel into the next, and panels scroll through the rays. In the light theme a ray
  is only slightly lighter than the panel.
- Three short wires under some Overview panels tie them to the board. They are decoration.

## Color

All color comes from custom properties in `web-ui-svelte/src/theme/tokens.css`. A theme is
one block of values there, chosen by `data-theme` on the root element. Components and
stylesheets reference the properties and never a raw color. The board's colors are
properties too, because the board repeats one drawing through svg `<use>`, and those copies
only inherit properties.

- **Dark (default):** deep violet ground, near-white text, cyan and violet accents.
- **Light:** a lavender ground with pale panels and dark text; teal and violet accents.
- **Cyan** marks the primary action, the current page and success. **Violet** marks
  activity (running). A soft red marks failure.
- **State never rests on color alone.** Each run state has its own mark shape as well:
  filled oval (succeeded), diamond (failed), ring with a pulse (running), open ring
  (queued), dashed ring (cancelled, offline). Error lines in a log carry a bar in the
  margin as well as a color.

## Typography

- **Inter** for text, 15px body.
- **Space Grotesk** for the brand and headings.
- **JetBrains Mono** for anything that is data: ids, times, cron expressions, counts,
  commands, log lines, and the small uppercase column labels.
- Fonts come from npm packages pinned by the lockfile. They are not vendored.

## Layout

- Content is centered, at most 1288px wide, with 32px between panels.
- Dense enough to scan: table rows are 52px, and a page shows its data without a hero
  section above it.
- Main controls are at least 44px tall. Secondary ones (log toolbar, header) may be 36px.
- Corners are 8px.

## Controls

- A button is bordered glass. A page has at most one **solid** button, for its main action.
  A destructive action is outlined in red and asks for confirmation.
- The right side of the header is quiet: a small theme icon, the user's name, and "Log out"
  as plain text. Navigation on the left stays the strongest thing in the bar.
- Dropdowns are the app's own, so the open list matches the theme and hangs directly off
  its field as one piece.

## Navigation

- Every view has an address. Details and forms are pages, not panels that slide over a
  list. Filters live in the address, so a filtered view can be linked to.
- The current page is marked in the header by bolder text and a short streak of light with
  a small pad under it.
- The header stays at the top while scrolling on wide screens. On narrow screens it wraps
  to several rows and scrolls away.

## Motion

- Decorative motion belongs to the board only.
- In the interface, motion shows that something is happening: the pulse on a running mark,
  a log following its newest line.
- Everything respects the reduced-motion setting.

## Words

Name things by what the reader gets or does, in everyday words: "Overview", not
"Dashboard". Established scheduler terms (job, run, worker, cron) stay.

## Honesty

Never present unfinished work as complete. Where the product cannot do something, the
interface says so at the point where it matters, such as a note on a disabled job that it
cannot be started by hand. Surfaces are marked Stable / Experimental / Planned / Not planned
in IMPLEMENTED_SURFACE.md and FOLLOWUPS.md.

## The feeling

After six hours in the interface the user should feel calm, focused and confident. The
board is there to be glanced at, the panels to be worked in.
