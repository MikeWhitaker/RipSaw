# Browse mode

Status: implemented  
Date: 2026-12-21

Browse mode is the folder-listing view of a file pane. The original results
pane is the **Source**; a second pane can be folded out from the right edge as
the **Destination**. Both panes use the same Browse table component, but each
keeps its own folder, listing, sort, selection, history, and loading state.

## Layout

```
File name  [ *.rs; utils                                             ]
Find       [ Search text (literal, regex, or fuzzy) ]  Text Regex Fuzzy  [Search]  Cancel  Open
In         [ C:\Data\Repos\UltimateSearch ]                                      [Browse]
           Case sensitive  Smart case  Whole word  Context - 2 +         Filters 0
------------------------------------------------------------------------------
Source                                  4 folders · 4 files            Up Refresh  >
Name                          Type        Modified ↓               Size
docs                          Folder      2026-12-20 10:15            —
crates                        Folder      2026-12-20 09:42            —
scripts                       Folder      2026-12-18 22:03            —
samples                       Folder      2026-12-16 11:27            —
README.md                     Document    2026-12-20 10:15       24.1 KB
```

When the Destination is open the central area is split 50/50:

```
Source  4 folders · 1 file        Up Refresh  <  |  Destination  [ C:\Incoming            ]
4 folders · 1 file        Up Refresh              |  1 file · 0 folders        Up Refresh
Name ... Size                                      |  Name ... Size
```

The In field remains the Source path display. The Destination has its own
compact editable path field in its strip, because In must keep targeting the
Source. The Destination strip also has the same count strip, Up, and Refresh
controls as the Source.

The Source strip carries a small discovery chevron at its right end. It opens
the Destination when closed and retracts it when open; its tooltip names
Ctrl+Right or Ctrl+Left. While the Source shows search results the chevron moves
to the right end of the search-summary row. The chevron sits in the strip, above
the table, so it never covers a scrollbar.

## Table

- Columns: **Name**, **Type**, **Modified**, **Size**. All visible headers
  sort.
- Both panes hide columns as the pane narrows: Type first, then Modified. Name
  and Size always stay, so both panes remain usable at the 780x480 minimum
  window size.
- Folders always stay above files. Column sorting applies within each group.
  Type sorts by broad category, then by natural file name. The active header
  shows an arrow and an accent pill.
- Each row has a category-tinted icon tile and a labelled Type chip. The
  categories are Folder, Code, Document, Image, Media, Archive, Data,
  Executable, and Other. The icon shape and chip text carry the same meaning
  without relying on colour.
- Binary files remain visible when Exclude binary files is on, but are drawn
  dimmed to signal that they are outside search scope. They remain selectable
  and openable; opening uses their default Windows action. With the filter off
  they look like ordinary files and are also included in search. Search always
  skips excluded binary files.
- Hovering a row shows its full path as a tooltip; a dimmed binary row also
  explains why it is excluded from search. The tooltip is transient: it
  dismisses after about three seconds without pointer movement and returns
  when the pointer moves again.
- The default sort is Modified newest-first. A newly selected column uses its
  natural direction: Name and Type ascending, Modified descending, Size
  descending.
- Folder Size is `—`; no per-folder scanning is performed for it.
- Modified times are shown in local time as `YYYY-MM-DD HH:mm`.
- File sizes use human-readable units.
- Rows are selected with a single click. The selection uses the existing
  selection styling.
- Double-click or Enter while the table has focus opens the selected row:
  a folder is entered (the pane's folder changes); a text file opens in the
  configured editor; any other file (executables, documents, images, archives,
  and so on) is opened through its default Windows linked action. The top Open
  button activates the Source selection.

## Source and Destination panes

- **Opening and focus:** `Ctrl+Right` folds the Destination out with an ease-out
  animation, selects it as the active pane, and moves keyboard focus into its
  file list immediately. If the Destination is already open and the Source has
  focus, `Ctrl+Right` moves focus to the Destination list; if the Destination
  already has focus it is a no-op.
- **Retracting:** `Ctrl+Left` retracts the Destination with a reverse animation
  and returns focus to the Source. It is a no-op when the Destination is
  closed. Esc never collapses the panel.
- **Tab switching:** while focus is in a file list (Source Browse rows, Source
  search results, or Destination rows), `Tab` and `Shift+Tab` switch the active
  pane and keep focus on a list. Text-field Tab behavior, including accepting a
  ghost suggestion, is unchanged.
- **Active pane:** clicking a pane makes it active. The active pane has an
  accent outline and a stronger Source/Destination label; the inactive pane has
  a quiet border and label.
- **First open:** in a session, the Destination starts in the Source's current
  folder. Its listing is seeded from the Source listing when possible for an
  immediate view and then refreshed asynchronously. Later hide/show cycles keep
  the Destination's folder, sort, selection, history, and path text.
- **Independent state:** each pane has its own folder, listing, pending request
  and generation token, sort, selection, history, path errors, and loading
  state. Navigating one pane never changes the other pane's selection, sort,
  or history.
- **Editing the Destination path:** the Destination path field commits on
  Enter. An invalid path shows a message-bar callout, leaves the Destination
  folder and table unchanged, and keeps focus in the field. `Ctrl+Shift+L`
  opens the Destination if necessary and focuses/selects its path field.
- **Destination listing filters:** the Destination always shows a folder
  listing. The global Include/Exclude, hidden, gitignore, binary, fuzzy-name,
  and case-mode filters apply to it, but the **File name** filter affects only
  the Source table. Typing in the Destination list performs typed-prefix row
  selection instead of editing the Source File name filter.
- **Search handoff:** the Source keeps its search-results view while a search
  runs, even when the Destination is open. Search controls and Find continue to
  target the Source.
- **Esc layering:** Esc in a Source list returns focus to In (Browse) or Find
  (results); Esc in the Destination list returns focus to the Destination path
  field; Esc in the Destination path field returns focus to the Source. Esc
  never collapses the Destination.
- **Animation:** opening takes about 200 ms and closing about 140 ms with
  ease-out motion. The Destination width grows from zero to the split width
  while the Source narrows to match, content is clipped to its changing rect,
  and a 1 px accent seam and soft shadow follow the leading edge. Only geometry
  animates: no re-listing or duplicate rendering happens during the animation.
  Repaints are requested while it runs.

## File operations (V1: Copy and Move only)

- **F5 copies** and **F6 moves**. They always act on the Source selection and
  the Destination folder, regardless of which pane is active. With the
  Destination closed or no valid Source selection, the message bar shows a hint
  instead of doing nothing.
- F5/F6 open a compact confirmation dialog showing the Source item(s) and the
  Destination folder. Enter confirms the focused default button; Esc cancels.
- A source item may be a selected file, folder, or search-result file. The
  operation API takes a list of source paths so multi-selection can be added
  later; V1 selects one item at a time.
- **Pre-scan and conflicts:** guard validation and the top-level destination
  conflict pre-scan run on a background planning thread while a small
  "Checking destination…" dialog offers Cancel (Esc). A conflict dialog offers
  Replace, Skip, or Cancel plus an "Apply to all" toggle. Skip is the safe
  default and has the initial focus. Replacing a folder replaces that whole
  top-level folder.
- **Guards:** the same source/target path is a no-op message; moving into the
  source's own folder is a no-op; copying or moving a folder into itself or a
  descendant is rejected. These checks run before any write.
- **Copy:** folders are copied recursively. File data is copied in 256 KiB
  chunks so cancellation is prompt and byte progress is shown. A file is
  written under a temporary name in the destination folder and committed with
  a rename; an existing target is moved to a temporary backup during the swap
  and restored if the final rename fails. Failed or cancelled overwrites
  therefore never truncate or half-write the existing destination file.
- **Move:** same-volume moves use `std::fs::rename` (including whole folders,
  which avoids traversing links inside them). Cross-volume moves copy and
  commit the complete destination first, then delete the source. Cancellation
  and failures leave the source intact.
- **Links:** junctions and directory symbolic links are never traversed. Copy
  reports them as skipped/unsupported; a move across volumes reports a source
  tree containing them as skipped/unsupported. Same-volume renames may move a
  link itself without following it.
- **Copy path:** **Ctrl+C** with a file pane's list focused copies the selected
  file or folder's full path (system path plus name) to the clipboard as text.
  It works in the Source list, the Destination list, and the Source
  search-results list. Text fields keep their normal Ctrl+C behavior.
- **Progress:** operations run on a background thread with a modal progress
  dialog showing the current item, item count, byte progress where known, and
  a Cancel button; Esc also cancels. The window stays responsive, and other
  conflicting actions/shortcuts are disabled while the operation runs.
- **Failures:** a per-item failure is reported with its path and OS error and
  does not abort unrelated work unnecessarily.
- **Completion:** the dialog closes, affected panes refresh through the async
  listing path (an active Source search-results view is left alone), the
  copied/moved top-level item(s) are selected in the Destination when visible,
  and the message bar shows copied/moved/skipped/failed counts. Paths are shown
  without `\\?\` verbatim prefixes.

## Scope and navigation

- Entering a folder updates the pane's folder immediately and reloads its
  table.
- Any change to a different folder — entering a child, Up, history, the Browse
  dialog, or committing a new In path — clears the Source File name filter so
  the new folder starts unfiltered. Refreshing the same folder keeps the
  current filter.
- Each pane maintains its own Browse history. `Up` and Alt+Up go to the parent
  folder; Alt+Left and Alt+Right move backward and forward through the active
  pane's history. History is not shown as extra buttons or a breadcrumb.
- Keyboard navigation (Enter/Right, Left, Alt+Up, Alt+Left/Right, Up/Down,
  PageUp/PageDown, Home/End, and type-to-select) acts on the active pane.
- Editing In commits on Enter or focus loss. A successful commit becomes the
  new Source scope. An invalid path shows an error and leaves the last
  successfully loaded table intact.
- Enter in In with a content query present still starts a search.
- The Browse dialog picks a new Source scope and refreshes the table.
- Search-folder suggestion history still records folders only when a search
  starts; browsing does not add entries to that history.

## Filters

Browse is a scope preview, so every existing filter applies to the Source;
the Destination applies the same filters except File name:

- Hidden files and gitignore rules apply to both files and folders.
- File name is the first field at the top and is focused at startup; Include
  and Exclude stay in the Filters panel. File name filters both files and
  folders; Include and Exclude globs filter **files only**, so folders remain
  visible for those. Folders filtered out by File name return when the query
  is cleared. File name affects only the Source table.
- Typing while the Source Browse table has focus appends the typed text to
  File name and moves focus there, so the field and the filtered listing stay
  in sync.
- Excluded binary files remain listed but are dimmed; they can still be
  selected and opened using their default Windows action.
- Text-like filter changes (File name, Include, Exclude) update the Source
  listing live after a short pause. Hidden/gitignore, fuzzy-file-name, and
  case-mode changes apply immediately.
- The strip counts reflect the rows currently shown.
- Invalid globs show an error without replacing the last good listing.

## Search lifecycle

- Browse is the initial view. File name is focused at startup, so typing there
  filters the Source listing immediately. Typing while the Source Browse table
  is focused appends to File name and moves focus there. Typing in Find leaves
  Browse visible until Enter (or Search) starts the search.
- Starting a search switches the Source to Search mode. No-match and cancelled
  states keep their current results-pane treatment. The Destination remains a
  folder listing.
- Clearing Find returns the Source to Browse. If a search is still running when
  Find is cleared, it is cancelled.
- Pressing Search with an empty query retains the existing "Enter a search
  pattern" validation message and does not leave Browse.

## Freshness

- The Source listing is re-read when the window regains focus, on Ctrl+R, and
  from the Refresh control. Ctrl+R refreshes the active pane; Refreshing a
  folder preserves row selection, sort, and scroll position where the item or
  position still exists.
- The Destination refreshes on the same triggers while it is open, when its
  filters change, and after a file operation affects it. Its first open seeds
  from the Source listing and then refreshes asynchronously.
- After a search finishes, Browse is refreshed when it is next shown.
- Listing work happens off the UI thread. Each pane has its own generation
  token; stale results from earlier requests are ignored, and the previous
  table stays visible while a filter update runs.
- Never fetch a listing every frame: requests are triggered by navigation,
  explicit refresh, filter changes, focus regain, or operation completion.

## Empty and error states

- Empty folder: `This folder is empty`. The Destination's empty state has a
  list container so keyboard focus stays on the pane.
- Everything filtered out: `No items match the current filters`, with a
  **Clear filters** action.
- Missing, inaccessible, or unreadable folder: show the error and leave the
  last good table if one exists; do not present it as merely empty.
- Individual unreadable children are counted; if the rest of the listing is
  usable, it is shown with a warning that the list may be incomplete.
- A Destination path error is shown in the message bar and does not replace
  the current Destination listing.
- Searching from Browse with no query keeps the existing validation message.

## Defaults confirmed during the interview

1. Folder rows show `—` in Size.
2. The filtered-empty state offers **Clear filters**.
3. Clearing Find while a search is running cancels it and returns to Browse.
4. The Destination path field commits on Enter; focus loss does not navigate.
5. Only top-level destination targets are pre-scanned for conflicts; replacing
   a conflicting folder replaces the whole folder.
6. The split is 50/50 and fixed; there is no draggable divider.

## Out of scope for the first version

- Multi-selection, delete/rename/new folder, drag and drop, clipboard file
  operations (copy/paste of the files themselves), tabs, undo, Destination
  search, and persisting pane state across restarts.
- Recursive folder trees or a recursive file list.
- File/folder icons beyond the category tiles and a preview pane.
- A background filesystem watcher.
- Column resizing or reordering, or a draggable split divider.
- Persisting the browse sort across app launches.

## Implementation

- `crates/rg_search_core/src/browse.rs` — `BrowseOptions`, `BrowseEntry`,
  `BrowseListing`, and `BrowsePlan`. Uses the same ignore walker and file
  filters as search, limited to depth 1.
- `crates/ripsaw/src/file_pane.rs` — the shared `FilePane` state and table/strip
  rendering used by both Source and Destination, plus listing generations,
  history, per-pane debounce, typed-prefix selection, and column adaptation.
- `crates/ripsaw/src/fileops.rs` — validation guards, top-level conflict
  scanning, operation plans, conflict decisions, recursive copy/move,
  chunked copy with cancellation, temporary-file/backup-safe replacement,
  cross-volume fallback, junction/link handling, and operation summaries.
- `crates/ripsaw/src/app.rs` — Source/Destination ownership, fold-out
  animation and geometry, active-pane focus routing, file-operation dialogs and
  completion handling, search integration, and shortcut dispatch.
- `docs/browse-mode.md` is the behavior reference; `README.md` documents the
  user-facing controls.
