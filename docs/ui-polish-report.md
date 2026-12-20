# UltimateSearch UI polish report

This pass audited the running desktop app and made a small, focused set of
behavior-preserving changes. The work sits on top of the uncommitted prior pass
that promoted **File name** to the first field and tightened the Filters card;
that layout, its tests, and its documentation were preserved.

- **App:** `crates/ultimate_search`, `eframe`/`egui` 0.31.1, `glow` renderer,
  native Windows title bar.
- **Fixture:** temporary folder with nested directories, Unicode and long names,
  long lines, ignored/hidden files, and 24 filler files, plus a
  `5000-file/203 MB` corpus for streaming and cancellation checks.
- **Sizes:** 1100×720 and 780×480 client area.
- **Appearances:** built-in Dark, built-in Light, bundled **One Dark Pro**, and
  bundled **GitHub Light**.
- **Capture method:** actual on-screen pixels from the shipped `glow` renderer;
  no `wgpu` verification build was needed.

## Ranked audit

### 1. Enter dropped keyboard focus — High

**Evidence:** In the baseline, pressing Enter in Find started a search but left no
focus ring anywhere; four Down presses did nothing until the results area was
clicked. The result pane, Find, and the initial focus state looked unrelated to
each other, and the next action was no longer obvious from the keyboard.

This was a code/documentation contradiction. The keyboard plan states:

> Starting a search does not move focus out of Find.

and the manual flow is `Find → type → Enter → Down`. egui's single-line
`TextEdit` surrenders focus on Enter, and the app had no restoration step.

**Change:** Enter in File name, Find, and In now refocuses the field that
handled it, after the app's command has been evaluated. This applies to starting
a search and committing a folder. File name and In use the same rule.

**Evidence:** [Before](ui-polish/before/dark-default-keyboard-after-enter.png) /
[After](ui-polish/after/dark-default-selected.png).

### 2. Esc also removed field focus — High

**Evidence:** After Esc cancelled a running search, the Find field lost its focus
ring and further typing was ignored. The layered Esc model expects the app (not
egui) to decide whether Esc dismisses, cancels, or backs out, while leaving a
keyboard home. The existing ghost-suggestion path already consumed Esc, but a
field without a visible ghost did not.

**Change:** The shared text-field widget installs the same arrow/tab focus
filter that egui's text editor uses, with Esc claimed by the app. Esc therefore
reaches the layered handler without egui clearing focus first. The existing
ghost-dismissal and Tab-acceptance rules are unchanged. Verified by a new widget
test and in the running app: after cancelling a 5000-file search, typing appended
to Find.

### 3. Completed empty states advertised actions that did not exist — Medium-high

**Evidence:** The no-match and cancelled screens showed `Enter Search` and
`Esc Cancel`, even though no search was running. They also repeated the resolved
editor from Filters (`Open with: …`) in a state where no item can be opened.

Idle, no-match, cancelled, and failed-search states all used the same two hints
and only differed in a title/detail line, making the states less distinct than
they should be.

**Change:** Each search empty state now has truthful next actions:

| State | Hints |
|---|---|
| Idle | `Enter` Search · `F1` Shortcuts |
| No matches | `Enter` Search again · `Ctrl+Shift+F` Filters |
| Cancelled | `Enter` Search again · `F1` Shortcuts |
| Search could not start | `Ctrl+F` Edit pattern · `Ctrl+L` Folder |

The editor information remains where it belongs: Filters, Preferences, and the
open notice. No new button or layout was added.

**Evidence:** [Before](ui-polish/before/dark-default-nomatch.png) /
[After](ui-polish/after/dark-default-nomatch.png).

### 4. A failed search could look like the previous search's result — Medium-high

**Evidence:** Starting a new invalid regex after a completed no-match search left
the old summary in place and showed `No matches`, while the actual error
appeared only in a bottom callout. That is three different statements about one
state. The inverse case — old results are still visible — is useful context and
should not be discarded.

**Change:** When the result pane is empty, a search error now outranks the stale
summary: the summary reads `Search failed`, the empty state is
`Search could not start` with the error-specific hints, and the detailed parser
message remains in the bottom callout. When previous result rows are still
present, those rows and their summary are left intact, with the error shown
below; the app does not silently destroy useful context.

A new test pins the empty-pane precedence. The invalid-regex scenario was
reproduced in the app.

**Evidence:** [Before](ui-polish/before/dark-default-error.png) /
[After](ui-polish/after/dark-default-error.png).

### 5. Preferences' initial keyboard focus was invisible — Medium

**Evidence:** Preferences moves initial focus to the Theme picker, but egui's
`ComboBox` does not paint the app's focus treatment. The dialog was fully
keyboard-operable while giving no visual indication of where focus was.

**Change:** The picker paints the shared 1.5 px focus ring when it has focus or
is the initial focus target. It uses `palette.focus_ring`, like every other
control, so it follows all built-in and VS Code themes. Verified at both sizes.

**Evidence:** [Before](ui-polish/before/dark-default-preferences.png) /
[After](ui-polish/after/dark-default-preferences.png).

### 6. Shortcut discovery and stale copy — Medium

**Evidence:**

- The top bar offered only **Preferences**; F1 help was discoverable only by
  knowing the key or opening Preferences.
- The shortcut reference did not state the File name startup focus or the
  updated F6 focus order.
- The Search tooltip still said “Enter in Find or In” after File name became a
  search-starting field.

**Change:** Added a **Shortcuts** item to the menu bar that opens the same
reference as F1; updated the F6 wording and footer in the shortcut reference;
updated the Search tooltip; and documented the menu entry in README and the
keyboard plan. No shortcut was added, removed, or rebound.

**Evidence:** [Before](ui-polish/before/dark-default-shortcuts.png) /
[After](ui-polish/after/dark-default-shortcuts.png).

## Files changed

| File | Why |
|---|---|
| `crates/ultimate_search/src/app.rs` | Enter focus restoration; contextual search empty states; error precedence in summary/empty state; Preferences picker focus ring; Shortcuts menu item; shortcut-help and Search-tooltip copy; focused regression tests. |
| `crates/ultimate_search/src/widgets.rs` | Shared text field claims Esc in its egui focus-lock filter so the app's layered Esc handling can run without losing focus. Added a widget test. |
| `README.md` | Mention the new top-bar **Shortcuts** entry. |
| `docs/keyboard-navigation-plan.md` | Keep the discoverability notes synchronized with the menu entry and contextual empty-state hints. |
| `docs/ui-polish/` | New before/after evidence folder. |
| `docs/ui-polish-report.md` | This report. |
| `docs/ultimate-search.png` | Replaced the stale screenshot (it predated the File name row and current menu bar) with the final dark default-size search view. |

No changes were made to `theme.rs`, `themes.rs`, any theme file,
`rg_search_core`, `rg_tc`, packaging, scripts, or the renderer.

## Deliberately not changed

- **Control geometry, spacing, type, and radii.** The existing token scale and
  custom widgets already produced consistent grids at both sizes. Re-tokenizing
  would have created churn without a visible win.
- **The File name-first layout.** It is part of the preceding working-tree
  change, is documented and tested, and was not reversed. Its full-width field
  and startup focus are intentional; the new shortcut-help footer and tooltips
  now explain that behaviour instead of competing with it.
- **Result virtualization, row heights, line caches, gutter/column layout, and
  match painting.** No per-result work or filesystem/theme parsing was added.
  The existing viewport-bounded line clipping and right-edge truncation are
  performance decisions; the fixture's long lines were checked and left on that
  path rather than adding horizontal scrolling.
- **The active-search spinner's left slot.** It briefly shifts the summary line
  while a search runs. Reserving the slot permanently would misalign the idle
  summary with the content edge, so this was left as-is.
- **One Dark Pro's subtler match highlight.** It comes from the theme's own
  `editor.findMatchForeground`/background mapping. The palette path and the
  theme documentation already define this; no single-theme color was
  introduced.
- **Old results when a new search fails while old rows still exist.** The useful
  previous view stays visible with the parser error below it; the stale-state
  fix is limited to an empty result pane where the old summary would otherwise
  be the only explanation.
- **Native Windows title bar, fonts, and renderer.** No custom chrome, new
  font, icon font, emoji icon, shadow, gradient, or crate was added.
- **Other workspace warnings.** The warnings listed below are in unchanged
  `rg_search_core`/`rg_tc` code and unchanged tests; they were not mass-cleaned
  as part of a UI pass.

## Verification

### Baseline and final commands

The working tree already had uncommitted changes before this pass, and some
checks were first run after editing. I have marked that explicitly rather than
inventing a baseline.

| Command | Baseline (session start) | Final |
|---|---|---|
| `cargo fmt --check` | not captured before editing | exit 0 |
| `cargo test --workspace` | exit 0 — 32 `rg_search_core` + 6 `rg_tc` + 70 `ultimate_search` tests passed | exit 0 — 32 + 6 + 73 tests passed; doc-tests 0 |
| `cargo clippy --workspace --all-targets` | not captured before editing | exit 0; only warnings in unchanged code (below) |
| `cargo build -p ultimate_search` | passed (debug binary used for the baseline captures) | exit 0 |
| `cargo build -p ultimate_search --features perf-instrument` | not captured before editing | exit 0 |

No new crate, feature, dependency, or renderer was introduced. The
`perf-instrument` build is a compile-only check in this pass; no new perf
benchmark was run.

### Remaining clippy warnings

These are present in code this task did not change:

- `rg_search_core`: 4 lib warnings (large enum variants, a collapsible `if`,
  and a manual char comparison) plus 3 example warnings.
- `rg_tc`: 2 lib warnings (two unsafe functions missing `# Safety` sections,
  repeated in its test target).
- `ultimate_search`: 3 `clippy::single_range_in_vec_init` warnings in the
  pre-existing `prepare_line_display` tests. The changed UI code, its new tests,
  and the production binary report no warnings.

The app already had the underlying unchanged code; the important comparison is
that this pass introduced no additional warnings. Two temporary warnings from
the first draft (a complex empty-state return type and a redundant struct
update) were removed before the final run.

### Added tests

- `enter_in_find_starts_search_keeps_focus_and_down_enters_results`
  (`app.rs`) — the full `Find → Enter → search completes → Down` path.
- `error_state_outranks_a_stale_no_match_summary` (`app.rs`) — the failure-state
  precedence rule.
- `escape_keeps_focus_in_the_field_for_the_app_layers` (`widgets.rs`) — Esc is
  available to the app rather than clearing field focus.

## Manual behavior-parity checklist

| Required behaviour | Check performed | Result |
|---|---|---|
| Startup focus and inline ghost suggestion (Tab accepts) | Launched without a pattern; confirmed File name focus. Typed `nee` in Find, confirmed ghost `needle` and Tab keycap, then pressed Tab. | Pass; ghost accepted (`nee` → `needle`). |
| Enter/Esc behaviour and focus return | Real app: `Ctrl+F`, type, Enter, wait, Down; selected a hit. Cancelled a running 5000-file search with Esc and typed another character. | Pass; focus stayed with Find after Enter, Down entered results, and Esc cancellation left Find editable. |
| Ctrl+F / Ctrl+L / Ctrl+Shift+F / F6 / Ctrl+, / F1 | Manually exercised focus shortcuts, F6 cycling, F1, Preferences, and Ctrl+Shift+F opening Filters with Include focused. | Pass. With no visible result list, F6 correctly skipped the list zone. |
| Case, mode, whole-word, context, filename, hidden, gitignore semantics | UI controls and engine options were not changed; full workspace tests pass. Fixture search confirmed smart-case matching, context lines, and exclusion of hidden/`.gitignore`d files (35 files scanned). | Pass within automated coverage and spot checks. |
| Browse navigation, history, sorting, refresh, and search handoff | Existing Browse tests pass. Manually used Ctrl+L to enter an empty folder and an invalid folder, verified table preservation + error callout, and applied a live File name filter. | Pass. |
| Streaming, cancellation, selection, fold/unfold, open/double-click | Captured active 5000-file searches and cancelled one. Keyboard selection exercised. Open and header double-click were tested with a harmless temporary `.cmd` editor: both logged `README.md:3:24`. Folding is covered by the existing tests. | Pass. |
| Preferences, Reload themes, Clear history, shortcut help, startup warnings | Opened Preferences; clicked Reload themes and Clear history; confirmed history went to “No remembered values yet” and the clear button disabled. Opened help by F1 and by the menu bar. Launched with an unbalanced editor command and confirmed the warning + Filters auto-open. | Pass. |
| CLI folder/query auto-start | Every final capture launched an isolated copied executable with a folder argument; search captures also passed the pattern argument. | Pass. |
| Theme integrity | Exercised built-in Light, Dark, One Dark Pro, and GitHub Light, including results, empty states, focus rings, errors, Filters, and Preferences. | Pass; all new colors come from the existing palette path. |

Not re-run manually: the actual editor integration beyond the temporary fake
editor, and external WDX/plugin behaviour (outside this UI task). Existing
automated coverage for those areas still passes.

## Screenshots

### Capture setup and caveats

- Captures are client-area pixels, exactly 1100×720 or 780×480; the native title
  bar is excluded.
- The default **glow** renderer was used. The former white-window capture issue
  did not occur, so no temporary `wgpu` build and no renderer change was made.
- The app ran from an isolated copy under `%TEMP%\us-ui\run`, with isolated
  appearance/history files. The fixture and corpus were temporary and are not
  tracked.
- The 5000-file corpus was about 203 MB with one match per 40 KB file. Searching
  it took about 0.35 s to complete; the searching captures were taken mid-scan,
  and the cancellation capture stopped after roughly 1,900–2,400 files.
- `bundled-*` images are **One Dark Pro**; `github-light-*` images are
  **GitHub Light**. The current test history file was cleared during preference
  verification, which is why later captures show fewer remembered values.
- The failed-search after capture uses an invalid regex (`[`) after an empty
  literal search. The before capture uses an invalid regex after a no-match
  search, which is why it shows the stale `No matches` state being fixed.

### Before / after pairs

**Enter → Down keyboard flow**

| Before | After |
|---|---|
| ![Before: Down after Enter selects nothing](ui-polish/before/dark-default-keyboard-after-enter.png) | ![After: Down after Enter selects a hit](ui-polish/after/dark-default-selected.png) |

**Completed no-match state**

| Before | After |
|---|---|
| ![Before: No matches with Esc Cancel and Open with](ui-polish/before/dark-default-nomatch.png) | ![After: No matches with Search again and Filters](ui-polish/after/dark-default-nomatch.png) |

**Failed search state**

| Before | After |
|---|---|
| ![Before: stale No matches and old summary](ui-polish/before/dark-default-error.png) | ![After: Search could not start state](ui-polish/after/dark-default-error.png) |

**Preferences initial focus**

| Before | After |
|---|---|
| ![Before: theme picker focused without a visible ring](ui-polish/before/dark-default-preferences.png) | ![After: theme picker with focus ring](ui-polish/after/dark-default-preferences.png) |

**Shortcut help and menu bar**

| Before | After |
|---|---|
| ![Before: shortcut modal and Preferences-only menu](ui-polish/before/dark-default-shortcuts.png) | ![After: Shortcuts menu and updated reference](ui-polish/after/dark-default-shortcuts.png) |

**Default window chrome and content**

| Before | After |
|---|---|
| ![Before: dark default Browse](ui-polish/before/dark-default-browse.png) | ![After: dark default Browse](ui-polish/after/dark-default-browse.png) |

### Final coverage by theme and size

All paths below are under `docs/ui-polish/`.

**Dark, 1100×720** — [Browse](ui-polish/after/dark-default-browse.png),
[results](ui-polish/after/dark-default-results.png),
[selected](ui-polish/after/dark-default-selected.png),
[opened hit](ui-polish/after/dark-default-opened.png),
[searching](ui-polish/after/dark-default-searching.png),
[cancelled](ui-polish/after/dark-default-cancelled.png),
[no match](ui-polish/after/dark-default-nomatch.png),
[search failed](ui-polish/after/dark-default-error.png),
[Filters](ui-polish/after/dark-default-filters.png),
[Preferences](ui-polish/after/dark-default-preferences.png),
[shortcuts](ui-polish/after/dark-default-shortcuts.png),
[Browse error](ui-polish/after/dark-default-browse-error.png),
[empty folder](ui-polish/after/dark-default-empty.png),
[filtered-empty](ui-polish/after/dark-default-filtered-empty.png),
[startup warning](ui-polish/after/dark-default-warning.png),
[long file name](ui-polish/after/dark-default-browse-longname.png).

**Dark, 780×480** — [Browse](ui-polish/after/dark-min-browse.png),
[results](ui-polish/after/dark-min-results.png),
[selected](ui-polish/after/dark-min-selected.png),
[searching](ui-polish/after/dark-min-searching.png),
[no match](ui-polish/after/dark-min-nomatch.png),
[Filters](ui-polish/after/dark-min-filters.png),
[Preferences](ui-polish/after/dark-min-preferences.png),
[shortcuts](ui-polish/after/dark-min-shortcuts.png),
[startup warning](ui-polish/after/dark-min-warning.png),
[long file name](ui-polish/after/dark-min-browse-longname.png).

**Light, 1100×720** — [Browse](ui-polish/after/light-default-browse.png),
[results](ui-polish/after/light-default-results.png),
[selected](ui-polish/after/light-default-selected.png),
[no match](ui-polish/after/light-default-nomatch.png),
[search failed](ui-polish/after/light-default-error.png),
[Filters](ui-polish/after/light-default-filters.png),
[Preferences](ui-polish/after/light-default-preferences.png),
[shortcuts](ui-polish/after/light-default-shortcuts.png).

**Light, 780×480** — [Browse](ui-polish/after/light-min-browse.png),
[results](ui-polish/after/light-min-results.png),
[no match](ui-polish/after/light-min-nomatch.png).

**Bundled One Dark Pro** — [Browse](ui-polish/after/bundled-default-browse.png),
[results](ui-polish/after/bundled-default-results.png),
[selected](ui-polish/after/bundled-default-selected.png),
[no match](ui-polish/after/bundled-default-nomatch.png),
[search failed](ui-polish/after/bundled-default-error.png),
[Filters](ui-polish/after/bundled-default-filters.png),
[Preferences](ui-polish/after/bundled-default-preferences.png),
[minimum-size no match](ui-polish/after/bundled-min-nomatch.png).

**Bundled GitHub Light** — [results](ui-polish/after/github-light-default-results.png),
[no match](ui-polish/after/github-light-default-nomatch.png),
[Filters focused by keyboard](ui-polish/after/github-light-filters-keyboard.png),
[ghost suggestion](ui-polish/after/github-light-ghost-suggestion.png),
[ghost accepted](ui-polish/after/github-light-ghost-accepted.png),
[shortcut menu](ui-polish/after/github-light-shortcuts-menu.png).

Representative final states:

![Dark, minimum size, Filters open](ui-polish/after/dark-min-filters.png)

![Bundled One Dark Pro, selected hit](ui-polish/after/bundled-default-selected.png)

![Dark, active streaming search](ui-polish/after/dark-default-searching.png)

![Dark, long file name at minimum size](ui-polish/after/dark-min-browse-longname.png)

The previous 21 baseline captures remain in [`docs/ui-polish/before`](ui-polish/before).
They cover populated/empty/filtered Browse, results/selection, no-match, the old
error state, Filters, Preferences, shortcut help, startup warnings, and the
three baseline appearances.
