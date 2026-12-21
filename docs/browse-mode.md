# Browse mode

Status: implemented  
Date: 2026-12-20

Browse mode replaces the results-pane empty state. When no search is being
shown, the pane lists what is directly inside the current **In** folder, acting
as a preview of the scope that a search would use.

## Layout

```
File name  [ *.rs; utils                                             ]
Find       [ Search text (literal, regex, or fuzzy) ]  Text Regex Fuzzy  [Search]  Cancel  Open
In         [ C:\Data\Repos\UltimateSearch ]                                      [Browse]
           Case sensitive  Smart case  Whole word  Context - 2 +         Filters 0
------------------------------------------------------------------------------
4 folders · 4 files                                              Up    Refresh
Name                          Type        Modified ↓               Size
docs                          Folder      2026-12-20 10:15            —
crates                        Folder      2026-12-20 09:42            —
scripts                       Folder      2026-12-18 22:03            —
samples                       Folder      2026-12-16 11:27            —
README.md                     Document    2026-12-20 10:15       24.1 KB
Cargo.toml                    Data        2026-12-20 09:12        1.2 KB
Cargo.lock                    Data        2026-12-20 09:12       58.1 KB
LICENSE                       Document    2026-12-01 12:00        1.1 KB
```

The In field remains the single path display. The browse strip shows colored
folder and file counts on the left, with quiet Up and Refresh controls on the
right.

## Table

- Columns: **Name**, **Type**, **Modified**, **Size**. All four headers sort.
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
  a folder is entered (the scope changes); a text file opens in the configured
  editor; any other file (executables, documents, images, archives, and so on)
  is opened through its default Windows linked action. The top Open button
  activates the same selection.

## Visual reference

Dark and light builds of the table. Both captures clear **Exclude binary files**
so every category is represented in one view.

![Browse file list in the dark theme](ui-browse-color/dark.png)

![Browse file list in the light theme](ui-browse-color/light.png)

## Scope and navigation

- Entering a folder updates **In** immediately and reloads the table.
- Any change to a different folder — entering a child, Up, history, the Browse
  dialog, or committing a new In path — clears the File name filter so the new
  folder starts unfiltered. Refreshing the same folder keeps the current filter.
- Browse history is maintained. `Up` and Alt+Up go to the parent folder;
  Alt+Left and Alt+Right move backward and forward. Alt navigation is
  browse-only. History is not shown as extra buttons or a breadcrumb.
- Editing In commits on Enter or focus loss. A successful commit becomes the
  new scope. An invalid path shows an error and leaves the last successfully
  loaded table intact.
- Enter in In with a content query present still starts a search.
- The Browse dialog picks a new scope and refreshes the table.
- Search-folder suggestion history still records folders only when a search
  starts; browsing does not add entries to that history.

## Filters

Browse is a scope preview, so every existing filter applies:

- Hidden files and gitignore rules apply to both files and folders.
- File name is the first field at the top and is focused at startup; Include
  and Exclude stay in the Filters panel. File name filters both files and
  folders; Include and Exclude globs filter **files only**, so folders remain
  visible for those. Folders filtered out by File name return when the query
  is cleared.
- Typing while the Browse table has focus appends the typed text to File name
  and moves focus there, so the field and the filtered listing stay in sync.
- Excluded binary files remain listed but are dimmed; they can still be
  selected and opened using their default Windows action.
- Text-like filter changes (File name, Include, Exclude) update the listing
  live after a short pause. Hidden/gitignore, fuzzy-file-name, and case-mode
  changes apply immediately.
- The strip counts reflect the rows currently shown.
- Invalid globs show an error without replacing the last good listing.

## Search lifecycle

- Browse is the initial view. File name is focused at startup, so typing there
  filters the listing immediately. Typing while the Browse table is focused
  appends to File name and moves focus there. Typing in Find leaves Browse
  visible until Enter (or Search) starts the search.
- Starting a search switches to Search mode. No-match and cancelled states keep
  their current results-pane treatment.
- Clearing Find returns to Browse. If a search is still running when Find is
  cleared, it is cancelled.
- Pressing Search with an empty query retains the existing "Enter a search
  pattern" validation message and does not leave Browse.

## Freshness

- The listing is re-read when the window regains focus, on F5, and from the
  Refresh control.
- After a search finishes, Browse is refreshed when it is next shown.
- Refreshing preserves row selection, sort, and scroll position where the
  item/position still exists.
- Listing work happens off the UI thread. Stale results from earlier requests
  are ignored, and the previous table stays visible while a filter update runs.

## Empty and error states

- Empty folder: `This folder is empty`.
- Everything filtered out: `No items match the current filters`, with a
  **Clear filters** action.
- Missing, inaccessible, or unreadable folder: show the error and leave the
  last good table if one exists; do not present it as merely empty.
- Individual unreadable children are counted; if the rest of the listing is
  usable, it is shown with a warning that the list may be incomplete.
- Searching from Browse with no query keeps the existing validation message.

## Defaults confirmed during the interview

1. Folder rows show `—` in Size.
2. The filtered-empty state offers **Clear filters**.
3. Clearing Find while a search is running cancels it and returns to Browse.

## Out of scope for the first version

- Recursive folder trees or a recursive file list.
- File/folder icons and a preview pane.
- A background filesystem watcher.
- Column resizing or reordering.
- Persisting the browse sort across app launches.

## Implementation

- `crates/rg_search_core/src/browse.rs` — `BrowseOptions`, `BrowseEntry`,
  `BrowseListing`, and `BrowsePlan`. Uses the same ignore walker and file
  filters as search, limited to depth 1.
- `crates/ripsaw/src/app.rs` — Browse state, background listing
  worker, debounce, history, table rendering, and search-mode transitions.
- `docs/browse-mode.md` is the behavior reference; `README.md` documents the
  user-facing controls.
