# RipSaw


RipSaw is a 100% - AI - generated windows text-search window with a Sublime-style,
grouped result pane, plus a 64-bit Total Commander content plugin named
`rg_tc`. Both are backed by one Rust search core built on `grep-regex`,
`grep-searcher`, and `ignore`. No `rg.exe` subprocess is involved.

![RipSaw dark-theme result view](docs/ripsaw.png)

By default the window follows the active Windows light/dark theme. The
built-in light and dark palettes are always available, and local
VS Code-compatible themes can be selected from Preferences.

The examples below use `C:\Data\Repos\UltimateSearch` as the checkout path;
substitute your own clone path if it differs.

## Upgrading from UltimateSearch

RipSaw was previously named UltimateSearch. A pre-rename `UltimateSearch.ini`
next to the exe is still read when `RipSaw.ini` is missing. The old
`UltimateSearch.history.ini` and `UltimateSearch.appearance.ini` files are also
still read, both next to the exe and under `%LOCALAPPDATA%\UltimateSearch\`.
Local themes in `%LOCALAPPDATA%\UltimateSearch\themes\` are still discovered.
New settings are written under the RipSaw names, and a RipSaw file takes
precedence when both exist; the old files are left untouched.

Update Total Commander toolbar buttons and user commands that point at
`UltimateSearch.exe` to point at `RipSaw.exe` instead. The `rg_tc` content
plugin keeps its name.

## Repository layout

| Path | Purpose |
|---|---|
| `crates/rg_search_core` | Shared search engine: ripgrep-based matching, context blocks, include/exclude filters, fuzzy matching, UTF-8/UTF-16 BOM handling, thread-safe per-file cache, and one-level folder listings for Browse mode |
| `crates/rg_tc` | `rg_tc.wdx64` Total Commander content plugin |
| `crates/ripsaw` | `RipSaw.exe` egui/eframe desktop UI |
| `scripts/build-dist.ps1` | Release build and `dist` packaging |
| `scripts/publish-release.ps1` | Version bump, build, git push, tag, and GitHub release publishing |
| `scripts/test_wdx.py` | Out-of-process WDX ABI checks using Python `ctypes` |
| `samples/` | Sample `rg_tc.ini`, `RipSaw.ini`, and a Total Commander user-command snippet |
| `dist/` | Generated deliverables (ignored by Git) |

## Build

Requirements: Windows x64, Rust stable MSVC toolchain, and the MSVC build
tools. The release build is produced for `x86_64-pc-windows-msvc`.

```powershell
cargo build --release
```

Or use the packaging script, which also copies artifacts and prints the
Total Commander install path:

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\build-dist.ps1
```

Release profile: `opt-level = 3`, `lto = true`, `strip = true`,
`codegen-units = 1`.

Generated deliverables:

| Artifact | Purpose |
|---|---|
| `dist\rg_tc.wdx64` | 64-bit Total Commander content plugin |
| `dist\rg_tc.ini` | Pattern sidecar read by the plugin (must stay next to the DLL) |
| `dist\RipSaw.exe` | Standalone search window |
| `dist\RipSaw.ini` | Optional editor command configuration |
| `dist\THIRD-PARTY-NOTICES.md` | Sources and MIT license texts for the bundled themes |

The build script does not overwrite an existing `dist\*.ini` during later
builds, so local edits are preserved. Close `RipSaw.exe` before
rerunning the packaging script, and unload the content plugin (or close
Total Commander) if it has `rg_tc.wdx64` loaded; Windows locks running
executables and loaded DLLs.

`target/` and `dist/` are ignored by Git. Built binaries for tagged versions
are attached to the repository's Releases page.

### Publishing a release

`scripts\publish-release.ps1` builds the app and publishes it to GitHub:

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\publish-release.ps1 -Bump patch
```

The script:

- reads the workspace version from `Cargo.toml` and uses the tag
  `v<version>`;
- requires the `main` branch with no staged changes and no uncommitted changes
  other than the unrelated `docs/ripsaw.png` (tracked) and `icon.png`
  (untracked) files;
- with `-Bump patch|minor|major`, updates the version, builds the
  distribution, commits `Cargo.toml` and `Cargo.lock` as
  `Bump version to <version>`;
- runs `cargo test --workspace` unless `-SkipTests` is passed, then runs
  `scripts\build-dist.ps1` and verifies the executable version;
- pushes `main`, creates and pushes the annotated version tag, and creates or
  updates the GitHub release with `RipSaw.exe`, `rg_tc.wdx64`, the
  INI files, `THIRD-PARTY-NOTICES.md`, `README.md`, and `LICENSE`;
- reads a token from `GITHUB_TOKEN`, `GH_TOKEN`, or Git Credential Manager
  (`git credential fill`). `gh` is not required;
- supports `-DryRun` (prints the plan and release notes without modifying or
  publishing anything), `-Notes`, and `-NotesFile` for custom release notes.

The tag must match the committed `Cargo.toml` version. If the tag already
exists at the current commit, the script updates that release and replaces its
assets, which makes retries safe. If the tag points at another commit, bump
the version first. If publishing fails after the version bump commit has been
created, rerun without `-Bump` to continue with the already-committed version.

## Total Commander WDX installation checklist

1. Use **64-bit** Total Commander (32-bit TC cannot load `.wdx64`).
2. Open **Configuration -> Options -> Plugins -> Content plugins (.WDX)**.
3. Click **Add** and select:

   `C:\Data\Repos\UltimateSearch\dist\rg_tc.wdx64`

4. The plugin exposes two fields:
   - `FirstMatch` — the first matching line, trimmed.
   - `Matches` — boolean whether the file contains a match.
5. Edit `dist\rg_tc.ini` next to the DLL:

   ```ini
   [Search]
   Pattern=TODO|FIXME
   ```

   The pattern is a Rust regular expression and is matched case-sensitively.
   The plugin reloads it when the INI modification time or size changes.
6. Use the fields in a custom column view or the **Find Files** Plugins tab.

The Total Commander content-plugin SDK help (`contentplugin.chm`, © Christian
Ghisler) was the reference used for the ABI. The SDK help file itself is not
redistributed in this repository; keep the SDK file from the Total Commander
plugin SDK locally if you want to consult it.

## Launching RipSaw from Total Commander

The app accepts an optional folder and an optional search text:

```text
RipSaw.exe "<folder>" ["<search text>"]
```

If a search text is supplied, the search starts automatically.

### Toolbar button

1. Right-click the Total Commander toolbar and choose **Change button bar...**
2. Click **Add...**
3. **Command:**

   `C:\Data\Repos\UltimateSearch\dist\RipSaw.exe`

4. **Parameters:**

   `"%P:~0,-1"`

   `%P` includes a trailing backslash. The documented substring syntax
   `%P:~0,-1` removes it before quoting. An optional auto-start pattern can be
   added, for example:

   `"%P:~0,-1" "TODO"`

5. Leave **Start path** empty and give the button a tooltip such as
   `RipSaw`.
6. Click **OK**.

The older `"%P."` alternative also works because the app canonicalizes the
folder path (the dot resolves back to the current folder).

### Remap Alt+F7 to RipSaw

The app is not a `cm_` command, so create a user command first. Add this
section to `%APPDATA%\GHISLER\usercmd.ini` while Total Commander is closed
(the same section is in `samples\usercmd-ripsaw.ini`):

```ini
[em_RipSaw]
button=C:\Data\Repos\UltimateSearch\dist\RipSaw.exe
cmd=C:\Data\Repos\UltimateSearch\dist\RipSaw.exe
param="%P:~0,-1"
```

Then open **Configuration -> Options -> Misc -> Redefine hotkeys**, choose
**Alt+F7**, select `em_RipSaw`, and click the checkmark. Alternatively
use the dialog itself: choose the magnifying glass, open the `usercmd.ini`
page, click **New...**, and fill in the same command, program, and parameters.

This reassigns TC's built-in Find Files shortcut. Keep the original shortcut
on another key if you still want the native dialog.

## Using RipSaw

- **Search modes:** literal text (default), regex, or fuzzy content matching.
  Regex and fuzzy content are mutually exclusive. Fuzzy content matches query
  characters in order, not necessarily adjacent.
- **Case:** `Case sensitive` and `Smart case` are mutually exclusive toggles.
  If both are off, matching is case-insensitive. Smart case becomes
  case-sensitive when the pattern contains an uppercase literal.
- **Whole word:** applies to literal and regex modes; disabled for fuzzy
  content.
- **Context:** 0–50 lines before and after hits; default 2. Blocks separated by
  gaps are shown with a compact `…` in the gutter. Matching lines get a colon
  after the line number.
- **File name:** the first field at the top of the window and the one focused
  at startup, so files can be narrowed by name or extension before anything
  else. A plain fragment is a case-insensitive substring filter; globs such as
  `*.rs` work too. `Fuzzy file names` treats this field as a subsequence query
  against the file name (or relative path when the query contains a slash). In
  Browse, this filter applies to both files and folders; during a content
  search it filters files. Navigating to a different folder clears this field
  so the new folder starts unfiltered.
- **Include / Exclude:** semicolon-, comma-, or newline-separated globs.
  Include/exclude filtering is applied on top of the hidden/gitignore rules;
  an include glob does not un-ignore a hidden or gitignored file.
- **Hidden / gitignore:** hidden files/dotfiles are skipped by default;
  `.gitignore` and `.ignore` rules are respected by default. Both are
  toggleable.
- **Exclude binary files:** enabled by default. A file is treated as binary
  when it has a known binary/container extension (for example `.pdf`, images,
  archives, Office documents, or executables) or a NUL byte in its first
  8 KiB. Binary files are skipped before content matching; uncheck the chip
  to search them. In Browse they remain visible but are dimmed while this
  filter is on; they can still be selected and opened. UTF-16 files with a BOM
  are still treated as text.
- **Searching:** press Enter in the Find field, press Enter in File name or In
  when a query is present, or click **Search**. Results stream in as files
  finish. **Cancel** (or Esc) stops the search.
- **Opening a hit:** select a result line or file header and click **Open**, or
  double-click it. A file header opens its first match. The line number and the
  first match character column are passed to the editor.
- **Folding:** click a file header to fold or unfold its matches. A folded
  header keeps its match count; double-click still opens the file.
- **Summary bar:** files searched, matched files, hits, unreadable files, and
  elapsed time.
- **Preferences:** the top menu bar's **Preferences** item opens a dialog with
  an **Appearance** section (theme picker and **Reload themes**), the resolved
  editor, and the suggestion-history file location. **Clear history** removes
  all remembered completion values.

### Keyboard navigation

The app is fully usable without the mouse. Press **F1** for the in-app shortcut
reference (also available from the top menu bar's **Shortcuts** item and from
**Preferences**).

- **Panes:** **File name** is focused at startup. **Ctrl+F** focuses Find,
  **Ctrl+L** focuses In, **Ctrl+Shift+L** focuses the Destination path,
  **Ctrl+Shift+F** opens/focuses Filters (focusing Include; pressing it again
  while Filters has focus hides it), **Ctrl+Right** opens/focuses the
  Destination, **Ctrl+Left** retracts it, **Ctrl+Tab** / **Ctrl+Shift+Tab**
  cycle File name, Find, In, the Destination path (when open), Filters (when
  open), the results/Browse list, and the Destination list (when open),
  **Ctrl+,** opens Preferences, and **F1** opens the shortcut list. Direct
  focus shortcuts select existing text so typing replaces it.
- **Dual panes:** The Source keeps In; the Destination has its own editable
  path field in its strip. Clicking a pane makes it active (accent outline and
  stronger Source/Destination label). While focus is in either file list,
  **Tab** / **Shift+Tab** switch the active pane and keep focus on the list;
  text-field Tab behavior is unchanged.
- **Lists:** Tab treats each list as a single stop. Up/Down move the cursor,
  PageUp/PageDown move a page, Home/End jump to the ends, Enter opens the
  selection, and Space folds a result header. Down from Find or In enters the
  visible list without skipping its first row; Up from the first row returns to
  Find (search results) or In (Browse), and in the Destination it returns to the
  Destination path field. In results, Left selects a line's header or collapses
  a header, and Right expands a header or selects its first line. In Browse,
  Right/Enter enter a folder and Left goes to the parent. **Ctrl+R** refreshes
  the active folder; Alt+Left/Right/Up navigate the active pane's history.
  **Ctrl+C** copies the full path of the selected row (system path plus file or
  folder name) to the clipboard. **F5** copies and **F6** moves the Source
  selection to the Destination folder.
- **Type to filter/search:** typing a printable character other than Space while
  the results list has focus moves to Find and appends to the query; in Source
  Browse, typing appends to **File name** and filters files and folders (Space
  keeps its list action); in the Destination, typing selects a row by prefix.
  **Ctrl+F** selects the whole query so typing replaces it. Enter still starts
  the search from Find.
- **Tab:** accepts a visible ghost suggestion; the next Tab moves focus. An
  empty File name field shows no suggestion, so Tab goes straight to Find.
- **Esc order:** close dialog → dismiss inline suggestion → cancel running
  search → return from a list/control to Find or In/Destination path → no-op.
  Esc in the Destination path field returns focus to the Source. Esc never
  clears text and never collapses the Destination.
- **Browse sorting:** Ctrl+1/2/3 sort the active file pane by
  Name/Modified/Size with the same direction toggle as the column headers.
- Mouse and keyboard share the same selection. Keyboard movement scrolls the
  selected row into view, and a focus ring marks the active list row.

See [docs/keyboard-navigation-plan.md](docs/keyboard-navigation-plan.md) for
the full interaction rules and implementation notes.

### Browse mode

When no search is showing — at startup or after Find is cleared — the Source
pane lists the folders and files directly inside **In**. It uses the same
hidden, gitignore, and file filters as search, so it previews the scope a
search would scan. A second **Destination** pane folds out from the right edge
with **Ctrl+Right**; it uses the same Browse table with independent folder,
sort, selection, history, and loading state. The Destination always shows a
folder listing and has its own editable path field, while the Source keeps its
search-results view when a search is running.

- **Table:** the Name, Type, Modified, and Size headers sort. Folders always
  appear above files and are sorted separately. The default is Modified
  newest-first; a newly selected column uses its natural direction (Name and
  Type ascending, Modified and Size descending). Folder Size is `—`.
- **Type cues:** each row has a color-coded file/folder icon and Type chip
  (Folder, Code, Document, Image, Media, Archive, Data, Executable, or Other).
  The active sort header and the folder/file counts use the same accent family.
  Colour is never the only cue: the chip always spells out the category.
- **Opening:** single-click selects. Double-click or press Enter with the table
  focused to open; the top **Open** button opens the same selection. Folders
  are entered and update In. Text files open in the configured editor; other
  files, including executables, documents, images, and archives, run or open
  through their default Windows linked action.
- **Row tooltips:** hovering a row shows its full path, and a dimmed binary row
  also explains why it is outside search scope. The tooltip stays while the
  pointer keeps moving and dismisses after about three seconds of stillness;
  moving the pointer again shows it.
- **Navigation:** entering a folder changes the scope and adds it to that
  pane's Browse history. **Up** or Alt+Up goes to the parent; Alt+Left/Alt+Right
  move through the active pane's history. Changing to a different folder — by
  entering it, Up, history, the Browse dialog, or editing In — clears the File
  name filter so the new folder is shown in full; Refresh/Ctrl+R keeps the
  current filter. Edits to In commit on Enter or focus loss. An invalid path
  shows an error and leaves the current table in place. Choosing a folder with
  **Browse** commits the new Source scope. Destination navigation uses its own
  path field (Enter commits; an invalid path is reported without changing the
  current folder).
- **Filters:** hidden/gitignore rules, Exclude binary files, File name,
  Include, and Exclude all apply. File name is the first field at the top, so
  name/extension filtering works without opening the Filters panel. In Browse,
  File name filters both files and folders; Include and Exclude globs affect
  files only, so folders remain visible for those. Binary files stay visible
  but are dimmed while Exclude binary files is on, showing they are outside
  search scope; they remain selectable and openable. With the filter off they
  are ordinary, searchable rows. Text filters update live after a short pause;
  hidden, gitignore, binary, fuzzy-file-name, and case changes apply
  immediately.
- **Freshness:** the active list reloads when the window regains focus, on
  **Ctrl+R**, or with **Refresh**. A search refreshes the Source the next time
  Browse is shown. Selection is preserved where the item still exists.
- **Source and Destination:** **Ctrl+Right** opens the Destination with a
  ~200 ms ease-out fold-out and moves focus into its list; **Ctrl+Left**
  retracts it (~140 ms) and returns focus to the Source. On first open in a
  session the Destination starts in the Source's current folder; while hidden
  and reopened it keeps its folder, sort, and selection. Each pane narrows its
  columns as it gets smaller (Type first, then Modified) and remains usable at
  the 780x480 minimum size. The Source File name filter affects only the Source
  table. The Source strip chevron (or the search-summary chevron while a search
  is running) opens and closes the Destination without covering a scrollbar.
- **File operations (Copy/Move):** **F5** copies and **F6** moves the Source
  selection (a selected file, folder, or search-result file) into the
  Destination folder, whichever pane is active. A compact dialog shows the
  source and destination; Enter confirms the focused default and Esc cancels.
  Validation and conflict pre-scan run on a background planning thread (a
  short Cancelable **Checking destination…** dialog). Existing top-level
  targets trigger a Replace/Skip/Cancel conflict dialog with an **Apply to all**
  option (Skip is the safe default). Copy is recursive and
  chunked, cancels promptly, and writes through a temporary file so an existing
  target is never half-written. Same-volume moves use rename; cross-volume moves
  copy and commit first, then delete the source. Junctions and directory
  symlinks are never traversed. Progress is shown in a modal dialog with a
  Cancel button (Esc cancels); completion refreshes the affected panes, selects
  the Destination result when visible, and summarizes copied/moved/skipped/
  failed counts in the message bar.
- **Search handoff:** typing in Find leaves Browse in place until Enter or
  **Search** starts the search. Clearing Find returns to Browse and cancels an
  in-flight search. No-match and cancelled search states stay visible while a
  query is present. The Destination keeps showing its folder listing throughout.
- **Empty states:** an empty folder, a fully filtered table (with **Clear
  filters**), and an unreadable folder are distinguished instead of showing a
  blank pane.

See [docs/browse-mode.md](docs/browse-mode.md) for the full interaction rules.

### Themes

**System (follow Windows)** is the default appearance and keeps tracking the
Windows light/dark setting. **RipSaw Light** and **RipSaw Dark** use the
built-in palettes. Popular VS Code themes are preinstalled in
the executable and appear in the picker automatically:

- **One Dark Pro**, **Dracula**, **Nord**
- **GitHub Light**, **GitHub Dark**
- **Catppuccin** Latte, Frappé, Macchiato, Mocha
- **Tokyo Night** Dark, Storm, Light
- **Gruvbox** Dark/Light Hard, Medium, Soft

The bundled themes are MIT-licensed; their upstream sources, versions, and
license texts are in
`crates\ripsaw\assets\themes\THIRD_PARTY_NOTICES.md`. The packaging
script copies that file to `dist\THIRD-PARTY-NOTICES.md`.

To install an additional VS Code theme, copy its color-theme `.json` file
into either:

1. `themes\` next to `RipSaw.exe`, or
2. `%LOCALAPPDATA%\RipSaw\themes\`.

A local file with the same name as a bundled theme overrides the bundled
copy. The copy next to the exe wins when the same file name exists in both
folders. A missing folder is normal and ignored. The expected file shape is
the standard VS Code color-theme JSON:

```json
{
  "$schema": "vscode://schemas/color-theme",
  "name": "Example",
  "type": "dark",
  "colors": {
    "editor.background": "#1e1e1e",
    "foreground": "#d4d4d4"
  },
  "tokenColors": []
}
```

Open **Preferences** from the top menu bar and pick a theme in the
**Appearance** combo box. The picker shows the theme's `name` (or the file
name stem if `name` is missing) and marks the theme as Dark or Light. The
choice applies immediately. **Reload themes** rescans both folders in case
you added or removed files; restarting is not required.

The selection is persisted in `RipSaw.appearance.ini` next to the exe,
using `%LOCALAPPDATA%\RipSaw\` when the exe folder is not writable.
The file is a small UTF-8 INI:

```ini
[Appearance]
Theme=One Dark Pro.json
```

Built-in selections are stored as `System`, `Light`, and `Dark`; a VS Code
theme is stored by file name.

Theme discovery runs at startup and when **Reload themes** is clicked. Theme
files are read only at those times; there is no filesystem watcher and no
per-file parsing per frame.

The app reads the workbench `colors` map. `tokenColors` is currently ignored,
so syntax token colors do not affect the result pane yet. `name` is used for
the picker label and `type` selects dark/light. If `type` is missing, the
luminance of `editor.background` decides the polarity; if that is missing too,
the theme is treated as dark. Colors accept `#RGB`, `#RGBA`, `#RRGGBB`, and
`#RRGGBBAA` (case-insensitive); invalid values are ignored. VS Code theme
files are JSONC in practice, so line/block comments and trailing commas are
accepted in addition to plain JSON.

The main workbench keys mapped into the app palette are:

- Surfaces: `editor.background`, `sideBar.background`, `input.background`,
  `list.hoverBackground`, `list.activeSelectionBackground`
- Text: `foreground`, `editor.foreground`, `descriptionForeground`,
  `disabledForeground`
- Borders and focus: `input.border`, `panel.border`, `contrastBorder`,
  `focusBorder`
- Buttons: `button.background`, `button.hoverBackground`,
  `button.foreground`, `button.secondaryBackground`,
  `button.secondaryHoverBackground`, `button.border`
- Highlights and callouts: `editor.findMatchBackground`,
  `editor.findMatchForeground`, `errorForeground`,
  `inputValidation.errorBackground`, `editorWarning.foreground`,
  `inputValidation.warningBackground`, `notifications.infoBackground`
- Result details: `editorLineNumber.foreground`,
  `editorCodeLens.foreground`, `textLink.foreground`

Missing keys start from the built-in dark or light palette for the resolved
type. Dependent surfaces and accents are derived from the available keys
(for example, a missing sidebar color is derived from `editor.background`,
and missing selection backgrounds are blended from the accent and panel
color). Translucent colors are composited over their background. If a theme
value would make text unreadable or have too little contrast, that field falls
back to the built-in palette instead of producing an unusable result.

Invalid JSON/JSONC files are skipped during discovery. A missing or corrupt
`RipSaw.appearance.ini` falls back to **System (follow Windows)**.
If the selected theme file is removed or becomes invalid, the app also falls
back to System without showing a blocking error. Explicit Light/Dark or file
themes are not overwritten when Windows changes its theme; System continues
to follow Windows and keeps the title bar in sync.

### Inline completion and history

All five text fields (**Find**, **Search folder**/**In**, **File name**,
**Include**, and **Exclude**) show at most one inline ghost suggestion while
they are focused and the caret is a collapsed caret at the end of the value
(with no selection). The untyped remainder is drawn in muted text after the
typed value, with a small `Tab` keycap at the right of the field; an empty
focused field shows the ghost in place of its placeholder. Moving the caret,
selecting text, blurring the field, or changing the value hides it.

- **Tab** accepts the visible ghost, replaces the field with the full value,
  puts the caret at the end, and keeps focus. The suggestion then disappears,
  so the next Tab moves focus normally. **Shift+Tab** never accepts and always
  moves focus as usual. **Enter** searches only the typed value and never
  accepts a ghost. **Esc** dismisses a visible ghost without cancelling an
  active search and suppresses it while the value and focus stay unchanged;
  without a visible ghost, Esc keeps its normal cancel-search behavior.
- Suggestions combine per-field recent history with live context. **Find**
  suggests recent content patterns with case-sensitive prefix matching.
  **Search folder** suggests recent canonical folders (case-insensitively) and
  live completion of child directories from the parent path, including
  directories with a trailing separator; quoted paths are completed with a
  closed quote and never produced incomplete. **File name** and **Include**
  complete the active `;`/`,`/newline-separated glob segment using recent glob
  tokens plus `*.ext` globs for extensions in the current result set (only
  while the folder field matches the result root) and cheap top-level project
  markers such as `Cargo.toml` → `*.rs` or `package.json` → `*.js`/`*.ts`.
  **Exclude** offers existing top-level noise folders such as `target`,
  `node_modules`, `.git`, and `dist` before recent history tokens.
- History is recorded only when a search actually starts: the Find pattern,
  the canonical Search folder, and the individual non-empty glob tokens from
  File name, Include, and Exclude. Each field keeps at most 20 entries and
  moves reused entries to the front (case-sensitively for Find, case-
  insensitively for paths and globs).
- History is stored locally as a human-readable UTF-8 file named
  `RipSaw.history.ini` next to `RipSaw.exe`. If that folder is
  not writable, the app uses
  `%LOCALAPPDATA%\RipSaw\RipSaw.history.ini` instead. The file
  is written atomically, values are escaped so special characters and Unicode
  round-trip, and a missing or corrupt file is ignored.

### Editor command

`RipSaw.ini` next to the exe configures the command used by **Open**
and double-click. Placeholders are `{path}`, `{line}`, and `{col}`:

```ini
[Editor]
Command=code -g "{path}:{line}:{col}"
; Command=notepad++ -n{line} "{path}"
; Command=subl "{path}:{line}:{col}"
```

Leave `Command=` empty to auto-detect, in this order:

1. Sublime Text
2. VS Code
3. Notepad++

If no editor is found, the app falls back to the Windows default application;
that opens the file but cannot jump to the line. The command template is read
at app startup, so restart after editing the INI. The program is spawned
directly (with a `cmd.exe /C` fallback for `.cmd`/`.bat` launchers), not
through shell expansion of the placeholders. The launch suppresses the console
window, so console-subsystem launchers such as Sublime's `subl.exe` and `.cmd`
shims do not flash a DOS box before the editor opens.

The settings warning is shown in the window and the detected editor is shown
in the empty state and in the **Filters** panel (`Open with: ...`).

## WDX plugin reference

| Field index | Name | Type | Return value |
|---|---|---|---|
| 0 | `FirstMatch` | `ft_stringw` (11) | First matching line, trimmed, UTF-16, truncated to the buffer capacity |
| 1 | `Matches` | `ft_boolean` (6) | 1 if the file has a match, otherwise 0 |

- **Pattern:** `[Search] Pattern=...` in `rg_tc.ini` next to the DLL.
  Regex is case-sensitive and single-line. Empty, missing, or invalid patterns
  report `ft_fieldempty` from both fields.
- **No match:** `FirstMatch` reports `ft_fieldempty`; `Matches` reports
  `ft_boolean` 0.
- **Buffers:** `ContentGetValueW` receives `maxlen` in **bytes**. String output
  is truncated on UTF-16 boundaries, always NUL-terminated, and never leaves a
  dangling high surrogate. Boolean output requires 4 bytes available; smaller
  buffers are refused instead of overrunning.
- **Errors:** invalid field index returns `ft_nosuchfield`; unreadable files
  return `ft_fileerror`; directories and empty/missing patterns return
  `ft_fieldempty`.

The SDK used here defines `ft_fieldempty = -3` and `ft_nosuchfield = -1`.
Those are the values implemented; the original request's "-1 for fieldempty"
would collide with `ft_nosuchfield` in the real header.

### Caching

The plugin is a per-file API: Total Commander does not pass the original
search root to `ContentGetValueW`. The plugin therefore uses a thread-safe,
bounded per-file cache keyed by:

- file path, size, and modification time,
- content options (pattern included),
- context and stop-after-first settings,
- a revision derived from the `rg_tc.ini` modification time and size.

The desktop app reuses the same per-file cache across directory searches.
Repeated searches therefore avoid rescanning unchanged file contents while
still noticing edited or replaced files. The plugin keeps the pattern cache
separate and reloads/compiles the regex when the sidecar changes.

## Search behavior and limits

- The engine is line-oriented. Patterns cannot span lines; a literal newline
  in the pattern is rejected.
- UTF-8 and UTF-16 files with a BOM are handled automatically. The desktop
  **Exclude binary files** filter is enabled by default and skips binary files
  before searching (see the filter description above). With the filter off,
  binary files follow ripgrep's behavior: a NUL in the first 64 KiB, or in a
  matching or context line, stops the search; matches already found in that
  file are still reported, and the rest of the file is skipped. Files without
  a BOM are treated as UTF-8/ASCII with lossy display for invalid bytes; there
  is no ANSI codepage selector.
- No replace-in-files, archive search, or live-as-you-type search in this
  version.
- Long result lines are clipped visually to the window width; widen the window
  to see more.
- The WDX companion intentionally exposes only `FirstMatch` and `Matches`.
  The context pane belongs to the app.

## Tests

```powershell
cargo test --workspace
python .\scripts\test_wdx.py
```

Current verification:

- **153 Rust tests pass**: 41 core tests (context grouping, regex/literal/fuzzy,
  filters, UTF-16, binary classification/filtering, cache, first-match-only,
  plus immediate one-level Browse listings, folder-preserving globs,
  file-name/hidden/gitignore/binary filtering, and invalid-filter/root
  validation), 6 plugin tests, and 106 app tests (including inline-completion
  candidate generation, glob
  segment preservation, ranking/caps, history escaping and round-trip,
  temp-dir path resolution, directory completion, live extension/noise
  context, legacy settings/history/appearance/theme fallbacks,
  Tab/Shift+Tab/Esc/Enter and caret interaction in the text-field
  widget, launching a `.cmd` editor through the placeholder template, hex
  color parsing, JSONC comments/trailing commas, VS Code key mapping and
  partial-theme derivation, theme discovery precedence and persistence,
  bundled-theme parsing/usability and local override, built-in
  selection/fallback behavior, the Preferences dialog fitting the 780x480
  minimum window, Browse sorting, counts, timestamps, click/Enter folder
  entry, Back history, search-to-Browse handoff, invalid paths, header
  sorting, live-filter debounce/restore, and keyboard navigation: list
  cursors, Down/Up handoffs, result folding, Browse enter/parent, Esc and
  dialog focus restoration, type-to-search, direct pane/filter shortcuts,
  Browse sort shortcuts, empty-folder focus return, nearest-row selection on
  refresh, and the shortcut overlay fitting 780x480), plus dual-pane coverage:
  Ctrl+Right opening without entering the Source folder, Destination
  hide/show state preservation, Tab pane switching from lists only, F5/F6
  semantics and Ctrl+R refresh, Destination path validation/Esc layering,
  search results staying visible with the Destination open, stale listing
  rejection and independent pane state, recursive copy/move and conflict
  planning, same-path/into-self guards, cancellation cleanup, cross-volume
  move fallback, and the copy confirmation running in the background.
- `scripts\test_wdx.py` passes. It loads a copy of `dist\rg_tc.wdx64` with its
  sidecar INI from a temp directory and checks field enumeration, SDK return
  values, `FirstMatch`/`Matches`, UTF-16 and Unicode paths, binary files,
  null/error cases, string truncation with guard words, boolean buffer bounds,
  and pattern reload/invalid/empty patterns.
- `dumpbin /exports dist\rg_tc.wdx64` reports exactly two exports:
  `ContentGetSupportedField` and `ContentGetValueW`, for an x64 image.

The plugin was exercised through its real DLL ABI outside Total Commander;
registration in TC is the manual checklist above.

## License

MIT. See [LICENSE](LICENSE).
