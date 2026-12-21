# AGENTS.md — working notes for RipSaw

RipSaw (formerly UltimateSearch) is a Windows search/browse desktop app written in
Rust (egui/eframe) plus a Total Commander WDX content plugin. Read this file and the
pointers below before exploring the code; keep it current when layout, commands, or
conventions change.

## Repository map

- `crates/rg_search_core/` — search/browse engine shared by the GUI and the plugin.
  `search.rs` (content search, streaming results), `browse.rs` (one-level folder
  listing), `binary.rs` (binary detection), `cache.rs` (file cache), `matcher.rs`,
  `options.rs`, `ini.rs`.
- `crates/rg_tc/` — Total Commander content plugin, a `cdylib` in
  `crates/rg_tc/src/lib.rs`, shipped as `dist/rg_tc.wdx64`.
- `crates/ripsaw/` — eframe desktop app, binary `RipSaw`:
  - `src/app.rs` — app state, `eframe::App::update`, menus, shortcuts, focus
    handling, search-result rendering, and most headless tests (helpers at the
    bottom).
  - `src/file_pane.rs` — shared Browse table/pane used by Source and Destination;
    per-pane state, listing generations, history, sort, and list keyboard actions.
  - `src/fileops.rs` — F5/F6 copy/move planning, conflict decisions, recursive
    copy, cancellation, and summaries.
  - `src/open.rs` — open files in the configured editor or Windows default action.
  - `src/widgets.rs` — custom-painted widgets and text fields.
  - `src/suggestions.rs` — inline completion. `src/theme.rs` and `src/themes.rs` —
    palettes and VS Code theme loading. `src/settings.rs` and `src/storage.rs` —
    persisted settings/history.
- `docs/` — behavior references: `browse-mode.md` (dual-pane Browse and file
  operations), `keyboard-navigation-plan.md` (complete key map and focus rules),
  `performance-analysis.md`, and UI reports. `README.md` is user-facing. When
  behavior changes, update the relevant doc and the F1 shortcut overlay in `app.rs`.
- `scripts/` — `build-dist.ps1`, `test_wdx.py`, and perf harnesses.
- `dist/` and `target/` are gitignored. `dist/` holds locally built binaries and
  sample INI files.
- Icons: root `icon.png` is the 2048px master. `crates/ripsaw/assets/icon.png`
  (256px, embedded by `main.rs` as the window/taskbar icon) and
  `crates/ripsaw/assets/icon.ico` (sizes 16-256, embedded into the EXE by
  `build.rs`) are generated from it. The mark is a white gear on a dark rounded
  badge; keep the badge so it stays visible on light title bars and taskbars.

## Build, test, format

- Windows only in practice; many app tests are `#[cfg(windows)]`.
- `cargo test -p ripsaw` runs headless egui tests (temp dirs, no window needed).
- `cargo test --workspace`, `cargo check --workspace --all-targets`, and
  `cargo fmt --check` are the usual checks.
- `powershell -File scripts\build-dist.ps1` builds release and copies `RipSaw.exe`
  and `rg_tc.wdx64` into `dist\`.
- A running RipSaw locks `target\release\RipSaw.exe`. To build while the app is
  open, set `CARGO_TARGET_DIR` to another directory (for example
  `target\release-build`), or close the app first.

## Behavior to know before changing the UI

- The app opens in Browse mode. Source shows a one-level folder listing; a search
  switches Source to search results; clearing Find returns to Browse. Destination
  is a second independent Browse pane that folds out from the right.
- F5/F6 always operate on the Source selection and the Destination folder,
  regardless of which pane is active.
- Shortcuts are centralized in `handle_global_shortcuts`, `handle_copy_shortcut`,
  `handle_browse_shortcuts`, `handle_escape`, and `handle_list_tab`. List
  navigation lives in `FilePane::handle_list_keys` (Browse) and
  `RipSawApp::handle_result_list_keys` (search results) via `list_key_input`.
- Read focus with `ctx.memory(|memory| memory.focused())`. Focused list ids are
  `results_list_id()`, `browse_list_id()`, and `destination_list_id()`. Rows are
  custom-painted, not text widgets or selectable labels.
- egui 0.31 gotcha: Ctrl+C arrives as `egui::Event::Copy`, not `Key::C`.
  Clipboard writes use `ctx.copy_text(text)`. Copy-selected-path is implemented in
  `handle_copy_shortcut`.
- Tests use `egui::Context` with `pump_test_frame(...)` (returns `FullOutput`;
  inspect `platform_output.commands` for clipboard), plus `test_browse_app`,
  `wait_for_test_browse`, and `wait_for_test_search`.
- The working tree often contains in-progress changes. Check `git status --short`
  and `git diff` before editing, and do not revert unrelated work.

## Maintaining this file

- Add durable facts here: where things live, commands, gotchas, architectural
  decisions. Put repeatable task procedures in `.agents/skills/<name>/SKILL.md`
  and personal, uncommitted notes in `AGENTS.local.md`.
- Keep it concise. Prefer pointers to README/docs over copying their text, and
  remove or update notes when code moves.
