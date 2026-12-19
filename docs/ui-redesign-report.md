# UltimateSearch UI redesign

This pass kept the search engine, worker behavior, shortcuts, and fixture semantics
unchanged and rebuilt the visual layer around three rows of aligned controls, a
collapsible filter panel, and a more scannable result pane.

## Design decisions

- **Tokens, not call-site literals.** `theme.rs` now owns the 4/8/12/16 px spacing
  scale, 28 px controls, 24 px chips, 6/8/4 px radii, Segoe UI 13/11.5/12.5 px type,
  and explicit light/dark palettes. The palette has distinct hover, selected,
  pressed, focus, match-highlight, warning, danger, notice, and disabled tokens.
- **A single control grid.** `Find` and `In` share a fixed label column, and their
  fields share both edges. Search/Cancel/Open are fixed-width controls sharing one
  right edge; Browse ends on that same edge. The action group cannot reflow when a
  button is enabled or disabled.
- **Mode, options, and filters have separate jobs.** Text/Regex/Fuzzy is one segmented
  control. Case sensitive, Smart case, and Whole word are check-marked chips (so the
  selected state is not colour alone). Context is a labelled `− 2 +` stepper.
  File name, Fuzzy file names, Include, Exclude, hidden files, `.gitignore`, and the
  detected editor are inside a collapsible, two-column filter card. The trigger always
  shows the active-filter count and the card stays open while it is being edited. A
  startup settings warning opens it automatically.
- **One primary action per state.** Search is primary while idle; Cancel is primary
  while a search is running and Search drops to the secondary style. Open is secondary
  and is enabled only for a selection.
- **The result pane is quieter than the controls.**  A 32 px summary bar pins the live
  counts or completed status at the top. Callouts sit beneath it. File groups use
  root-relative headers (muted directories, brighter file names), a true
  "N matching line(s)" count derived from `matched_lines`, gapped rows with compact
  `…` in the gutter, and right-aligned line numbers. Matching lines use full-strength
  text; context lines are slightly muted. Both light and dark match highlights were
  tuned separately.
- **Selection and focus are explicit.** Selected rows get a full-width rounded fill and
  a 2 px accent bar. Hover is a quieter fill and selectable rows use a pointing-hand
  cursor. Every custom control paints its own hover, pressed, focus, and disabled state;
  Focus rings are 1.5 px accent strokes spaced 2 px outside the control. Header paths
  carry a full-path tooltip.
- **Virtualization is intact.** `ScrollArea::show_rows` and the custom painter rows are
  preserved. The added work in a row is limited to the visible rows (header path,
  header count, gutter, and code layout). No per-frame loop scales with the total result
  count.
- **Calmer chrome.** Separator bars, square corners, popup shadows, and the old tan
  full-path header were removed. The scroll bar floats and stays dormant until the
  result pane is hovered.

## Files changed

| File | Change |
|---|---|
| `crates/ultimate_search/src/theme.rs` | Design tokens, light/dark palettes, typography, widget visuals, floating scroll style |
| `crates/ultimate_search/src/widgets.rs` (new) | Reusable custom-painted controls: action button, segmented mode control, toggle chip, text field, filters trigger, context stepper, key hints, focus rings |
| `crates/ultimate_search/src/app.rs` | Three-row control grid, filter disclosure/card, results summary and callouts, relative-path headers, per-file counts, selected/hover/gutter painting, empty states, tests |
| `crates/ultimate_search/src/main.rs` | Only `mod widgets;` added (perf-instrument wiring predates this pass) |
| `README.md` | Corrected the gap marker (`…`), opening behavior, summary-bar wording, and the new location of the editor label |
| `docs/ultimate-search.png` | Fresh dark-theme default-size result screenshot |
| `docs/ui-redesign-report.md` | This report |
| `docs/ui-redesign/` | Verification screenshots and overview sheets |

Search-core, the WDX plugin, packaging, CLI behavior, and the perf event schema were
left untouched. The pre-existing working-tree changes outside these UI paths (core
performance work, scripts, instrumentation) were not altered.

## Verification

Commands run from the repository root:

```text
cargo fmt --check                                  exit 0
cargo test --workspace                             exit 0
  rg_search_core: 27 passed
  rg_tc:           6 passed
  ultimate_search: 8 passed
cargo clippy --workspace --all-targets             exit 0
  ultimate_search: 0 warnings
  pre-existing rg_search_core / rg_tc warnings remain
cargo build -p ultimate_search                     exit 0
cargo build -p ultimate_search --release           exit 0
cargo build -p ultimate_search --features perf-instrument  exit 0
```

Manual checks against the fixture and a 45,000-file cancellation corpus:

- Enter in Find and Enter in In both start a search; Find receives initial focus.
- Tab reaches the mode segments, Search, In, Browse, chips, stepper, Filters, and the
  filter fields; focus rings show on each.
- Case sensitive and Smart case toggle mutually exclusively; Whole word is visibly
  disabled in Fuzzy mode; Context plus increments the value.
- Filters stay open while editing. File name `*.rs` applied with Search changed the
  summary to `Searched 3 files ... 6 hits in 3 files` and the count badge to `1`.
- Settings warning state auto-opened Filters and rendered the warning callout; the
  search-error state wraps its callout at 780×480.
- Selecting a line enables Open. Open and double-clicking a file header both launched a
  harmless configured editor and showed the `Opened guide.md in cmd` notice.
- Esc on a streaming search produced `cancel_requested` and `cancel_to_done` events
  (about 6 ms from cancel request to worker completion) and the finished state used the
  `Stopped after ...` summary with Cancel disabled.
- Theme launch was verified in dark and light. Both themes are shown below at both
  required client sizes.

### Screenshot capture note

The shipped app keeps eframe's default `glow` renderer. During verification, the local
OpenGL/glow presentation began returning a white client window even for the unmodified
upstream UI; I therefore captured the final image set with a temporary copy of the same
UI source built with eframe's optional `wgpu` feature. That copy lives outside the
repository and changed only the renderer feature in its own manifest and `Renderer`
selection. The screenshot source files (`app.rs`, `theme.rs`, `widgets.rs`) are
byte-identical to the final working tree. The normal `glow` debug and release builds were
rebuilt and re-tested after capture.

## Screenshots

### Before / after (dark, 1100×720 client)

| Before | After |
|---|---|
| ![Before](ui-redesign/before-dark-default-results.png) | ![After](ui-redesign/dark-default-results.png) |

### Overview sheets

![Dark default overview](ui-redesign/overview-dark-default.png)

![Dark minimum overview](ui-redesign/overview-dark-min.png)

![Light default overview](ui-redesign/overview-light-default.png)

![Light minimum overview](ui-redesign/overview-light-min.png)

### Individual captures

Each link is a 1100×720 or 780×480 client-area capture.

| Theme / size | empty | active | selected | filters | no match | warning | error |
|---|---|---|---|---|---|---|---|
| dark / default | [empty](ui-redesign/dark-default-empty.png) | [active](ui-redesign/dark-default-active.png) | [selected](ui-redesign/dark-default-selected.png) | [filters](ui-redesign/dark-default-filters.png) | [no match](ui-redesign/dark-default-nomatch.png) | [warning](ui-redesign/dark-default-warning.png) | [error](ui-redesign/dark-default-error.png) |
| dark / min | [empty](ui-redesign/dark-min-empty.png) | [active](ui-redesign/dark-min-active.png) | [selected](ui-redesign/dark-min-selected.png) | [filters](ui-redesign/dark-min-filters.png) | [no match](ui-redesign/dark-min-nomatch.png) | [warning](ui-redesign/dark-min-warning.png) | [error](ui-redesign/dark-min-error.png) |
| light / default | [empty](ui-redesign/light-default-empty.png) | [active](ui-redesign/light-default-active.png) | [selected](ui-redesign/light-default-selected.png) | [filters](ui-redesign/light-default-filters.png) | [no match](ui-redesign/light-default-nomatch.png) | [warning](ui-redesign/light-default-warning.png) | [error](ui-redesign/light-default-error.png) |
| light / min | [empty](ui-redesign/light-min-empty.png) | [active](ui-redesign/light-min-active.png) | [selected](ui-redesign/light-min-selected.png) | [filters](ui-redesign/light-min-filters.png) | [no match](ui-redesign/light-min-nomatch.png) | [warning](ui-redesign/light-min-warning.png) | [error](ui-redesign/light-min-error.png) |
