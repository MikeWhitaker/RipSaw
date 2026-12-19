# UI redesign prompt — make UltimateSearch tight and sleek

You are a senior Windows desktop UI engineer and visual designer. The repository is
`C:\Data\Repos\UltimateSearch`; the desktop client is `crates/ultimate_search`
(Rust, edition 2021, eframe/egui 0.31). The current dark-theme screenshot is
`docs/ultimate-search.png`; the UI code lives mainly in
`crates/ultimate_search/src/app.rs`, `theme.rs`, and `main.rs`.

## Objective

Redesign the UltimateSearch window so it feels **tight and sleek**: dense but
composed, precisely aligned, clearly hierarchical, calm, and polished in both
light and dark themes. It should look like a deliberate, modern developer tool —
not default egui with different colors.

This is a UI/visual-design pass with **full behavioral parity**, not a feature
change. Do not stop at recoloring: restructure the control area into a coherent
grid, establish hierarchy, and refine the result view into a scannable list.

Read `app.rs`, `theme.rs`, and `main.rs`, then study the screenshot. Build and
run the app and judge the real pixels at both window sizes and in both themes.
Iterate until every state looks intentional.

## Current-state audit

From the screenshot and code:

1. **Ragged alignment.** "Find" and "In" labels have different widths, so the two
   fields start at different x positions and end at different x positions. Browse
   does not align with the Search/Cancel/Open group. Hardcoded widths (`238`,
   `90`, `280`, `220`, minimum `140`, button `74`, height `22`) make wrapping
   unpredictable at smaller widths.
2. **Option soup.** Eight checkboxes, a context stepper, and an editor label sit
   in one wrapped strip broken up by four vertical `ui.separator()` bars. Every
   item carries the same visual weight; there is no grouping and no primary vs.
   secondary hierarchy.
3. **Default-looking chrome.** Every corner is square, every control has a 1px
   border, buttons are flat gray, and the accent color appears mostly on focus
   and hover. Enabled, disabled, primary, and secondary actions do not read
   differently. The separator bars look dated.
4. **Results lack hierarchy.** The full absolute path in tan is the loudest thing
   on screen. There is no relative-path hierarchy, no per-file count, no crisp
   selected state, and no distinction between hit lines and context lines beyond
   the highlight.
5. **Flat feedback.** Status is one long plain line; warnings, errors, and
   notices compete with it; the searching state has no clear visual change beyond
   a spinner.
6. **No design tokens.** Colors, spacings, radii, heights, and type sizes are
   scattered across call sites, and the palette lacks surface, raised, border,
   accent-hover, and disabled tokens.

## Non-negotiables

- **Behavior parity.** Preserve every existing feature, shortcut, label meaning,
  and enable rule:
  - Enter in Find or In starts a search; Esc cancels an active search; Find gets
    initial focus.
  - Regex / Fuzzy content are mutually exclusive; Case sensitive / Smart case are
    mutually exclusive; Whole word is disabled while Fuzzy content is on; Context
    is 0–50.
  - File name, Fuzzy file names, Include, Exclude, Search hidden files, and
    Respect .gitignore all still work with the same semantics.
  - Search, Cancel, and Open keep their enable/disable behavior; Open opens the
    selection; double-click opens; clicking a file header selects it and
    double-clicking opens its first match; selection and hover feedback stay.
  - Streaming results, scroll-to-top on a new search, cancellation, status text
    information, settings warnings, errors, notices, the detected-editor label,
    and auto-start from CLI arguments all remain.
- **Both themes are first-class.** Light and dark must both be deliberately
  designed, not just inverted. Continue following the live Windows app theme.
  Verify text/background and highlight contrast (aim for WCAG AA: 4.5:1 for normal
  text, 3:1 for large text and non-text focus indicators).
- **Performance.** Keep `ScrollArea::show_rows` virtualization and the custom
  painter-based rows. Do not add per-frame work proportional to total results.
  Do not alter search-core, worker behavior, or the `perf-instrument` event
  schema.
- **Keep the native Windows title bar and window chrome.** No frameless window,
  no custom window controls, no new icon font, no new crates. Stay on egui 0.31
  APIs and the existing Segoe UI / Consolas fonts.
- **No unrelated churn.** The WDX plugin, search engine, packaging, and CLI stay
  untouched. If a README statement becomes inaccurate (for example, if the
  "Open with" label moves out of the bottom control row), update that line only.

## Design direction

North star: the best modern find-in-files panel — calm surfaces, crisp type, one
accent color, restrained borders, perfect alignment, nothing shouting. "Tight"
means compact, aligned, and rhythmically consistent. "Sleek" means refined
surfaces, clear hierarchy, restrained color, and polished interaction states.

Rules:

- Use an 8px-based spacing scale (`4 / 8 / 12 / 16`) and a small set of control
  heights. No one-off padding per widget.
- Put design tokens (spacing, radii, heights, type sizes, colors) in `theme.rs`.
  Extend `Palette` with explicit hover, selected, focus, match-highlight, danger,
  warning, and disabled tokens; remove unused tokens.
- Consistent rounding: ~6px for controls, ~8px for containers, ~4px for chips and
  row highlights. Do not mix square and rounded controls.
- No vertical separator bars in control rows. Use spacing and grouping; use
  hairline borders only where they separate major regions (for example, between
  the control area and results).
- One clear primary action per state: **Search** when idle, **Cancel** while a
  search is running (Search remains clickable to restart). Everything else is a
  quiet secondary or ghost control. Disabled controls must be unmistakably dimmer
  but still legible.
- Restraint: no gradients, neon glow, glassmorphism, drop shadows, decorative
  illustrations, or emoji-as-icons. Prefer flat surfaces separated by subtle
  contrast and a single hairline where needed.

### Starting tokens (tune for look and contrast, don't treat as final)

| Token | Starting point |
|---|---|
| Spacing scale | 4 / 8 / 12 / 16 px |
| Control height | 28 px inputs and buttons; 24 px chips |
| Radii | 6 px controls, 8 px containers, 4 px chips/row highlights |
| UI type | Segoe UI: 13 px body, 11.5–12 px secondary, 12.5 px buttons |
| Code type | Consolas: 12.5–13 px, right-aligned tabular gutter |
| Dark surfaces | app `#1b1d20`, surface `#212428`, field `#2a2e34`, border `#343a42`, text `#e8eaed`, muted `#9aa3ad`, accent `#5aa9f5` |
| Light surfaces | app `#f4f5f7`, surface `#ffffff`, field `#ffffff`, border `#d5dae0`, text `#1d2126`, muted `#5f6b78`, accent `#0b66c3` |

## Target layout

Sketch (proportions and alignment are the point, not the exact glyphs):

```
┌ UltimateSearch ──────────────────────────────────────────────────────────────
│  Find   [ needle…                                ]  [Text│Regex│Fuzzy]  Search  Cancel  Open
│  In     [ C:\Users\…\us_ui_fixture              ]                            Browse
│         [Case sensitive] [Smart case] [Whole word]   Context − 2 +   Filters (2) ▾
│  ── expanded filters (aligned two-column form grid) ──────────────────────────
│     File name / Fuzzy file names / Include / Exclude / Search hidden files /
│     Respect .gitignore / Open with: Sublime Text
├───────────────────────────────────────────────────────────────────────────────
│  ◌ Searching 1,240 files… · 7 hits in 4 files                                │
│  docs\guide.md                                             1 matching line     │
│    1  # Guide                                                                   │
│    3  This document mentions a [needle] in prose so we can test markdown.      │
```

### Top controls

Use three compact rows, plus an optional disclosure panel:

1. **Query row.** Find field flexes to fill space. A segmented mode control
   (`Text | Regex | Fuzzy content`) sits next to it. Search, Cancel, and Open are
   fixed-width buttons with a shared right edge. Preserve the current tooltips.
   Use either a fixed-width label column or a leading icon plus placeholder —
   do not mix — and make the Find and In fields share identical left and right
   edges. Never let the action group reflow or change width as buttons enable and
   disable.
2. **Location row.** Same field geometry as the Find row. Browse is a quiet
   secondary button whose right edge matches the action group above.
3. **Options row.** Case sensitive, Smart case, and Whole word become compact
   toggle chips with an unmistakable selected state (not color alone). Keep the
   Context stepper, styled as `Context − 2 +` with a comfortable hit target.
4. **Filters disclosure.** Move File name, Fuzzy file names, Include, Exclude,
   Search hidden files, Respect .gitignore, and the muted "Open with: …" label
   into a collapsible **Filters** panel. The trigger shows a count of active
   non-default filters and sits at the right end of the options row. Collapsed by
   default is fine, but it must be obvious and must stay open while the user is
   editing filters. Inside, use a properly aligned form grid with muted labels;
   align the right edge of its fields with the rest of the panel. All controls
   stay keyboard reachable. Expand automatically if a warning needs the space.

The control panel's outer padding should feel deliberate (for example 12px
horizontal) and the results area should read as a distinct, calmer surface with a
single hairline between them.

### Results

- **Pinned summary bar.** At the top of the results area, about 32px tall. While
  searching, show the spinner and live counts; when finished, show the same
  information as today (files searched, query description, hits/files, elapsed,
  and the cancelled/unreadable variants). Establish hierarchy inside the line —
  quiet labels, stronger numbers, muted query detail — instead of one uniform
  run of text. Keep the query description and all current status information.
- **Warnings, errors, notices.** Show these as slim, readable callouts directly
  below the summary, not as stray colored lines competing with results. Do not
  hide the settings warning or errors.
- **File headers.** When a file is under the search root, show the root-relative
  path with directories muted and the filename brighter; show the full path on
  hover. Keep headers clickable/double-clickable as today. A subtle per-file count
  is encouraged, but derive and label it accurately (`file.matched_lines` is the
  number of matching lines, not the hit count — label it accordingly, or compute
  true matches). Separate file groups with spacing, not heavy rules or a
  repeated full-width box.
- **Line rows.** Right-aligned gutter using tabular figures; matching lines at
  full text strength, context lines slightly muted; refined match-highlight
  colors for each theme; gap rows rendered as a compact `…` in the gutter. Keep
  the fixed virtualized row height derived from font metrics and keep long lines
  clipped at the window edge.
- **Selection and hover.** Full-width row highlight with a crisp 2px accent bar
  on the selected row, a subtle hover fill, and hover cursor feedback on
  selectable rows. Selected file headers must read as selected too.
- **Empty state.** Calm, centered, and purposeful: a short instruction, keyboard
  hints (Enter to search, Esc to cancel), and the detected editor on open. For no
  matches, state it plainly alongside counts/time. No decorative art.

### State polish

- Define explicit enabled, hover, pressed, focused, and disabled visuals for
  every widget class you introduce (text fields, primary button, secondary
  button, chips, stepper, disclosure, result rows).
- Focus must be visible on keyboard navigation: a 1.5–2px accent ring on focused
  inputs/buttons, with no oversized focus blob.
- Use pointer cursors on all clickable custom surfaces and tooltips on truncated
  text and icons.
- Avoid layout shifts: enabling Cancel/Open, opening Filters, or finishing a
  search must not move the query row or action group.
- At the minimum window size (780×480), the controls must still fit and align
  gracefully; the results pane must retain usable space.

## Implementation notes

- Suggested split: tokens and reusable widget styling/helpers in `theme.rs` (or a
  small new `widgets.rs` module); layout and result painting in `app.rs`;
  window-size changes only in `main.rs` if strictly needed. Keep helpers small and
  named (`primary_button`, `secondary_button`, `toggle_chip`, `labeled_field`,
  `section_divider`, etc.) rather than repeating style literals.
- Use egui's `Response`/`Sense` for custom interactive surfaces, `ui.scope` or
  scoped style mutation instead of leaking global style changes, and painter
  primitives for icons and selection bars (no emoji). If you add a stroke with
  the painter in egui 0.31, use the current `StrokeKind` API correctly.
- Do not regress the custom row painter: keep gutter width computed from font
  metrics and keep tab expansion and match-span remapping working.
- Avoid per-frame allocation of large vectors or galleys proportional to the
  full result set; the current virtualization must remain intact.
- Preserve the `#[cfg(feature = "perf-instrument")]` code paths and logging.

## Verification

1. `cargo fmt --check` and `cargo test --workspace` must pass. Run
   `cargo clippy --workspace --all-targets` and leave no new warnings if the
   workspace was clean before you started.
2. Run the app against a fixture and capture screenshots at the default size
   (1100×720) and minimum size (780×480), in both dark and light themes, for:
   initial/empty state, mid-search with Cancel enabled, completed results with a
   selected line, Filters expanded, no-match state, and an error/warning state.
   If the old `us_ui_fixture` is gone, recreate the three-file fixture from the
   current screenshot (`docs/guide.md`, `src/lib.rs`, `src/main.rs`) so the
   before/after comparison is fair.
3. Manually verify the parity checklist: Enter/Esc, auto-focus, mutual
   exclusions, Whole word disabled under Fuzzy, Context range, every filter,
   Browse, selection/Open/double-click/file-header open, theme switching while
   open, resize behavior, streaming/cancel, and CLI auto-start.
4. Comparison images: include them in your report. Once the look is settled,
   replace `docs/ultimate-search.png` with a fresh dark-theme result screenshot
   (keep the default window size and a `needle` search so the README remains
   representative).

## Definition of done

- Find and In fields share the same left and right edges; all right-side action
  buttons share one right edge; no ragged or wrapped layout at either window size.
- Primary vs. secondary vs. disabled actions are obvious at a glance, with one
  primary action per state.
- Options are grouped; Filters is discoverable, shows an active-filter count, and
  contains every previously visible control without losing keyboard access.
- Results read at a glance: file groups, hit vs. context lines, gutter, highlight,
  and selection each have a clear role. No visual noise remains.
- Both themes are cohesive and accessible; focus states are visible.
- All existing behavior works; tests pass; streaming performance and
  virtualization are unchanged.
- The final report lists the design decisions, the files changed, verification
  output, and before/after screenshots.

If the render still looks like default egui with a nicer palette, the job is not
finished.
