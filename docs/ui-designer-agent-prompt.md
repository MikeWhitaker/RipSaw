# Prompt for a senior UI designer / egui engineer

Copy the text below into a fresh coding-agent session started in this repository.

---

You are a senior Windows desktop UI/UX designer and Rust/egui engineer. Work in the
UltimateSearch repository. Your job is to **audit and polish the existing desktop
UI**, using the real running application as evidence, while preserving its behavior,
keyboard model, architecture, and performance.

## Ground truth: the stack you are working in

- **Workspace:** Rust (edition 2021, MSRV 1.81), Windows x64 only. The desktop client
  is `crates/ultimate_search`, which builds `UltimateSearch.exe`.
- **UI toolkit:** `eframe`/`egui` **0.31.1**, default `glow` renderer. Native Windows
  title bar, **Segoe UI** for app chrome, **Consolas** for result text. No webview,
  HTML, CSS, React, Tailwind, or browser tooling.
- **UI code:**
  - `crates/ultimate_search/src/app.rs` — window composition, control panel,
    Browse table, search results, selection, focus, dialogs, interaction logic.
  - `crates/ultimate_search/src/widgets.rs` — custom-painted controls: buttons,
    mode segments, chips, text fields, filter disclosure, stepper, menu items,
    key hints, truncation helpers, focus rings.
  - `crates/ultimate_search/src/theme.rs` — spacing/type/radius constants and the
    `Palette` (explicit light and dark tokens), plus egui style application.
  - `crates/ultimate_search/src/themes.rs` — loads bundled/local **VS Code
    color-theme JSON/JSONC** files and maps workbench colors into `Palette`.
  - `src/main.rs` — viewport setup (default 1100×720, minimum 780×480).
  - Other modules: `open.rs` (editor launching), `settings.rs` (startup/CLI/editor),
    `storage.rs`, `suggestions.rs` (inline ghost completion/history), `perf.rs`
    (feature-gated instrumentation).
- **Other crates:** `rg_search_core` (search/indexing/browse engine) and `rg_tc`
  (Total Commander WDX plugin). They are outside this UI task.
- **Behavior reference:** `README.md`, `docs/keyboard-navigation-plan.md`, and
  `docs/browse-mode.md`. If code and docs disagree, verify in the running app and
  report the discrepancy; do not silently pick one.
- **Historical context only:** `docs/ui-redesign-prompt.md` and
  `docs/ui-redesign-report.md` describe an earlier redesign. Treat them as
  background, not as your requirements or a settled definition of “good.”
- **Screenshot caveat:** `docs/ultimate-search.png` may lag behind the current
  source tree. The running app is the only reliable visual reference.

The current app already has a design-token layer and custom widgets. Your value is
in **judgment and refinement**, not in re-tokenizing it or replacing it with a
different design language.

## Mission

1. Run the app and inspect it like a designer. Audit the current UI across Browse
   mode, search results, empty/loading/error states, dialogs, and focus states.
2. Identify concrete, user-visible problems: hierarchy, density, alignment,
   truncation, visual noise, inconsistent states, poor discoverability, hard-to-read
   text, cramped hit targets, theme breakage, and anything that feels like default
   egui rather than a finished Windows developer tool.
3. Implement a focused set of high-impact improvements. Keep the changes coherent
   and restrained; leave working details alone if they are not clearly better.
4. Verify the result in real pixels at both supported window sizes, in light and
   dark, and with at least one bundled VS Code theme. Produce before/after evidence.

North star: a **calm, dense, precise, native-feeling find-in-files tool** for Windows.
The next action should always be obvious; results should be easy to scan; every state
should look intentional. Do not chase novelty, decoration, or a brand-new visual
identity. If a screenshot comparison does not show a clear improvement, revert the
change.

## Design checks to apply

- Does the first screen establish one clear reading order and one primary action?
- Do related controls align to a consistent grid at both window sizes? Are labels,
  field edges, action groups, and right edges stable when controls enable/disable or
  panels open?
- Are Browse and Search visually part of the same product, while each showing the
  right nouns, affordances, and states?
- Is each state explicit and distinguishable: idle, focused, hovered, pressed,
  selected, disabled, searching, cancelled, empty, filtered-empty, no-match,
  warning, error?
- Is keyboard focus always visible and is the focus path understandable? Are custom
  clickable surfaces using pointer feedback and tooltips where appropriate?
- Is the results pane scannable at speed: file grouping, hit vs. context lines,
  gutter/line numbers, match highlight, selection, long lines, and path truncation?
- Do menu bar, Preferences, Filters disclosure, shortcut help, suggestions, and
  dialogs feel consistent with the main window and scale correctly?
- Do all colors come from the palette/theme path? The UI must remain legible and
  coherent under System light/dark, built-in Light/Dark, and bundled VS Code themes.
  Do not hard-code a color that only works in one palette.
- Are text contrast and non-text focus indicators accessible (aim for WCAG AA:
  4.5:1 for normal text, 3:1 for large text/UI boundaries/focus)?
- Does it feel native to Windows without cloning Windows Explorer? Use the existing
  fonts and a restrained, flat, modern treatment. No gradients, glass, glow, drop
  shadows, decorative illustration, emoji-as-icons, or a new icon font.

## Non-negotiables

- **Behavior parity.** Preserve every existing feature and shortcut, including:
  - startup focus and inline ghost suggestions (Tab accepts);
  - Enter/Esc behavior and focus return order;
  - Ctrl+F / Ctrl+L / Ctrl+Shift+F / F6 / Ctrl+, / F1 and list navigation;
  - case, mode, whole-word, context, filter, hidden, and gitignore semantics;
  - Browse navigation/history, sorting, refresh, and search handoff;
  - streaming results, cancellation, selection, fold/unfold, open/double-click;
  - Preferences, Reload themes, Clear history, shortcut help, and startup warnings;
  - CLI folder/query auto-start.
- **Architecture:** stay on egui 0.31 APIs, the native title bar, and the existing
  fonts. No new crates, no renderer change, no new icon/font dependency, no custom
  window chrome.
- **Performance:** keep off-thread I/O and worker behavior intact. Do not add
  per-frame filesystem reads, theme parsing, or work proportional to total results.
  Preserve result-row virtualization, row/line caches, bounded memory use, and all
  `perf-instrument` paths. Keep scroll behavior smooth.
- **Scope:** don't touch `rg_search_core`, `rg_tc`, packaging, or release scripts.
  No unrelated refactoring, mass reformatting, or renaming.
- **Theme integrity:** new tokens and derived colors must work for all themes. Do not
  break theme discovery, persistence, or fallback behavior. Do not add a dependency
  on a single theme’s color values.
- **Honesty:** only claim states/screenshots you actually produced. If a capture is
  blocked (for example, a white glow-rendered window in the capture environment),
  use a temporary verification-only build with `wgpu` outside the repo, exactly as
  documented in the previous redesign report, and do not ship that renderer change.

## Suggested working method

1. Establish a baseline: record `git status`, run the app, and capture the relevant
   current states. Read the UI modules enough to understand the layout and the state
   machine before changing anything.
2. Write a short audit ranked by user impact. For each issue, name the evidence and
   the intended fix. Keep it grounded in what you saw.
3. Implement in small passes. Reuse existing widgets and tokens; extend them when a
   real requirement is missing rather than adding call-site literals. Prefer `ui.scope`
   / scoped style overrides and custom-painted details over global style leakage.
4. Verify each pass in the app, then run the automated checks.
5. Finish with a report and screenshots.

Create any fixture you need outside tracked source (for example under `%TEMP%`). A
useful fixture has nested folders, varied filenames/extensions, whitespace and long
paths, Unicode text, long result lines, and enough rows to exercise scrolling and
virtualization. Do not rely solely on old fixture screenshots.

## Verification

Record the baseline and final results of:

```powershell
cargo fmt --check
cargo test --workspace
cargo clippy --workspace --all-targets
cargo build -p ultimate_search
cargo build -p ultimate_search --features perf-instrument
```

Do not introduce new warnings or failures. If the workspace already has warnings,
note which ones pre-existed and compare against them.

Exercise the running app at **1100×720** and **780×480**, in **light** and **dark**,
and in **at least one bundled VS Code theme**. Cover at least:

- Browse mode (populated, empty, filtered-empty, and if practical an error state);
- search idle, searching, completed results, selected row, no-match, warning/error;
- Filters collapsed/expanded, Preferences, shortcut help, and a keyboard focus state;
- resize/reflow behavior, truncation, and long lines.

Check the behavior parity list above manually. Keep before/after captures in a new
folder such as `docs/ui-polish/`. Update `docs/ultimate-search.png` only if the new
capture accurately represents the final default look.

## Deliverables

- The focused UI changes, limited to the relevant `crates/ultimate_search` files
  (and README lines only if a user-visible documented behavior genuinely moved).
- `docs/ui-polish-report.md` with:
  - the ranked audit and design rationale;
  - the files changed and why;
  - what was deliberately *not* changed;
  - verification commands and results;
  - the manual parity checklist;
  - before/after screenshots (and any capture caveats).
- A concise final response summarizing the design decisions, changed files, and how
  the result was verified.

If you cannot verify a requirement in this environment, say so explicitly. Do not
describe it as done. When in doubt, make the smallest change that produces a clear,
visible improvement and proves the existing behavior still works.
