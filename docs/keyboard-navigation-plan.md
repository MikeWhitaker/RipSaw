# Keyboard navigation plan

Status: implemented in the app. List cursors, Down/Up handoffs, layered Esc,
direct pane/filter shortcuts, Ctrl+Tab focus-stop cycling, the F1 shortcut
reference, type-to-search, Browse sort keys, dual-pane switching, and dialog
focus restoration are in place. Optional polish such as smart reselection
after folder navigation and a theme-by-theme contrast audit remains future
work.

The goal is that a power user can launch the app, search, browse, open results,
fold files, reach filters, and get back to editing the query without touching
the mouse. The mouse stays a first-class alternative and never ends up in a
different state from the keyboard.

## Starting point (before this work)

- **Find** was focused at startup (now **File name** is the default field).
  **Enter** in Find/In runs a search, **Esc**
  cancels a running search, **Ctrl+R** refreshes Browse, and
  **Alt+Up/Left/Right** navigate Browse. **Tab** accepts an inline ghost
  suggestion; the next Tab moves focus. (The first implementation used F5 for
  Refresh and F6 for focus cycling; those keys now mean Copy and Move, and
  Refresh/focus cycling moved to Ctrl+R and Ctrl+Tab.)
- Browse rows and search result rows can only be selected with the mouse.
  Search results have no arrow-key navigation, no keyboard opening, and no
  keyboard folding. Browse has Enter only after a row has been clicked, and no
  Up/Down/Page/Home/End movement.
- Every row is a custom clickable widget. In egui 0.31 that makes it a focus
  stop, so Tab could walk every visible row. Arrow keys can also be interpreted
  as spatial focus movement unless the focused widget claims them.
- There are no shortcuts for focusing Find, In, or Filters, for cycling panes,
  or for opening Preferences. There is no in-app shortcut reference.

## The model

1. **A list has one cursor and one Tab stop.** Up/Down moves that cursor.
   Individual rows are never Tab stops. A list with no selection selects its
   first selectable row when it receives focus.
2. **File name is the default field; Find is home for the query; Down enters
   the visible list; Up/Esc comes back.** File name and Find are for typing,
   the list is for navigating. The list belongs to Find in search mode and to
   In in Browse mode; Up from the first row returns to that owner.
3. **Enter commits, Esc backs out.** Enter runs a search from Find/In, opens
   the selected item from a list, and activates a focused button/chip. Esc is
   layered, never destructive by accident:
   1. open dialog/overlay (Preferences, shortcuts) — close it and restore focus;
   2. visible ghost suggestion in the focused field — dismiss it;
   3. running search — cancel it;
   4. focus in a list, Filters, or a secondary control — return to the
      owning input (Find for results/Filters, In for Browse);
   5. otherwise do nothing. Esc never clears typed text.
4. **Focus is always visible.** A selected row and a focused list are distinct
   states. Moving the cursor with the keyboard scrolls the row into view.
   Selection is preserved when focus leaves and re-enters the list.
5. **Mouse and keyboard share one state.** Clicking a row selects and focuses
   the list; clicking a sort header does not strand focus on the header.
   Starting a search, appending results, returning from the editor, or having
   the message bar appear must not steal focus or reset selection.

Starting a search does not move focus out of Find. Pressing Enter in Find
always runs the search; pressing Down is how the user chooses results. This
avoids accidentally opening a hit when the user only meant to search.

## Key map

These have no conflicts with the existing Enter/Esc/Tab/Alt-arrow bindings.
Direct-focus shortcuts select the existing field text so typing replaces it.
F5/F6 moved from Refresh/focus cycling to the file-operation commands; Ctrl+R
and Ctrl+Tab/Ctrl+Shift+Tab replaced them.

### Global and pane focus

| Key | Action |
|---|---|
| Startup | Focus **File name**, the first field at the top |
| `Ctrl+F` | Focus **Find**, with the current query selected |
| `Ctrl+L` | Focus **In**, with the current path selected |
| `Ctrl+Shift+L` | Open the Destination if necessary and focus its path field |
| `Ctrl+Shift+F` | Open Filters if closed and focus **Include**. If Filters already has focus, hide it and return to Find. If Filters is open and focus is elsewhere, focus it without hiding it. |
| `Ctrl+Right` / `Ctrl+Left` | Open/focus the Destination, or retract it and return to the Source |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next/previous focus stop: File name → Find → In → Destination path (when open) → Filters (only when open) → results/Browse list → Destination list (when open) |
| `Ctrl+,` | Open Preferences |
| `F1` | Open the keyboard shortcut reference |
| `Ctrl+R` | Refresh the active file pane |
| `F5` / `F6` | Copy / Move the Source selection to the Destination folder |

`Tab`/`Shift+Tab` still reaches every existing control, including buttons, mode
segments, chips, the context stepper, and Preferences. While focus is in either
file list (Source Browse rows, Source search results, or Destination rows),
`Tab`/`Shift+Tab` switch the active pane and keep focus on a list; text-field
Tab behavior (including ghost acceptance) is unchanged. Ctrl+Tab is the fast
focus-stop path, not the only path. The bottom message bar has no focus stop.

### Text fields

| Key | Action |
|---|---|
| `Enter` (File name/Find/In) | Run the search; in File name or In with no query, commit the folder (existing) |
| `Down` | Move into the visible list, selecting the first row if none is selected |
| `Tab` | Accept a visible ghost suggestion and stay; the next Tab moves focus. An empty File name field has no ghost, so Tab moves to Find. |
| `Shift+Tab` | Move focus; never accepts a ghost (existing) |
| `Esc` | Dismiss a visible ghost (existing); otherwise use the layered Esc rules |

### Search results list

| Key | Action |
|---|---|
| `Up` / `Down` | Move the cursor by one selectable row, skipping spacers and gaps. Up on the first row returns to Find. |
| `PageUp` / `PageDown` | Move by one visible page |
| `Home` / `End` | First / last selectable row |
| `Enter` | Open the selected header or line |
| `Space` | Toggle fold on a file header; no-op on lines |
| `Left` | On a line, select its file header. On an expanded header, collapse it. |
| `Right` | On a collapsed header, expand it. On an expanded header, select its first line. |
| `Ctrl+C` | Copy the selected row's full path to the clipboard |
| `Esc` | Cancel a running search first; otherwise return to Find |

### Browse table

| Key | Action |
|---|---|
| `Up` / `Down` | Move the cursor by one row. Up on the first row returns to In. |
| `PageUp` / `PageDown` | Move by one visible page |
| `Home` / `End` | First / last row |
| `Enter` | Open the selected file, or enter the selected folder |
| Typing a printable character | Append to **File name**, move focus there, and filter the listing |
| `Right` | Enter the selected folder; no-op on a file |
| `Left` | Go to the parent folder |
| `Alt+Left` / `Alt+Right` | Back / forward through the active pane's Browse history |
| `Alt+Up` | Go to the parent folder |
| `Ctrl+R` | Refresh the active folder |
| `Tab` / `Shift+Tab` | Switch the active pane while focus stays on a file list |
| `Ctrl+C` | Copy the selected row's full path to the clipboard |
| `F5` / `F6` | Copy / Move the Source selection to the Destination folder |
| `Esc` | Return to this pane's path control (In for Source, the Destination path field for Destination) |

The Destination list behaves the same way. Its `Esc` returns to the Destination
path field, and `Esc` in the Destination path field returns focus to the
Source. Esc never collapses the Destination. Typing in the Destination list
selects a row by prefix instead of editing the Source File name filter.

### Implemented power shortcuts

- **Type-to-search/filter from a list:** typing a printable character other
  than Space focuses Find in the results list and appends to the current query
  at the end; Enter still starts the search. In Source Browse, typing appends
  to File name and filters files and folders. In the Destination, typing
  selects a row by prefix. Ctrl+F selects all, so Ctrl+F followed by typing
  replaces the query. Space, Enter, arrows, F-keys, and modified keys keep
  their list meanings.
- **Browse sort:** `Ctrl+1` / `Ctrl+2` / `Ctrl+3` sort the active file pane by
  Name / Modified / Size, with the same direction-toggle behavior as the
  headers.

Entering a folder selects its first row (implemented above). Future polish:
going up/back/forward could reselect the folder navigated from when possible.

## List details and edge cases

- Selectable rows are headers and lines in results; spacers and gap rows are
  skipped. Browse rows are all selectable.
- The selected row stays visible when moving, paging, juggling folds, or after
  a resize. Folding a file that contains the cursor moves the cursor to that
  file's header (the current behavior when clicking a header).
- Search results stream in: appending rows must not move or clear the cursor.
  Starting a new search clears the old selection (existing behavior) and leaves
  focus in the field that started it.
- If rows disappear because filters/sort/refresh changed, keep the selected
  item if it still exists, otherwise select the nearest surviving row. If the
  list becomes empty, return focus to its owner (results → Find, Browse → In).
- Clicking empty list space focuses the list rather than clearing focus to
  nowhere. Clicking a header, row, or sort control ends with the list focused.
- Dialogs/overlays are modal for keyboard purposes: background shortcuts do not
  fire while Preferences or the shortcut reference is open, Esc closes the
  dialog first, and closing restores focus to the control that opened it.
- The bottom message bar never takes focus; errors/notices appearing and
  disappearing must not interrupt typing or list navigation.

## Discoverability

- **F1 shortcut reference** lists every shortcut grouped as above. Esc closes
  it. This is the source of truth and can also be opened from the top menu
  bar's **Shortcuts** item or from Preferences.
- Tooltips for Search, Filters, Preferences, and the lists include their
  shortcuts, e.g. “Show filters (Ctrl+Shift+F)”.
- Completed empty states point at the next useful action instead of showing a
  Cancel hint when nothing is running; the list focus ring makes the active
  navigation surface obvious.
- README gains a "Keyboard navigation" section once the keys exist.

## Implementation notes

- Give each list **one focusable container ID** (results list, Browse table)
  instead of making every row a tab stop. Rows remain pointer targets; clicking
  requests focus on the container. Expose the selected row through the list's
  accessibility info (`WidgetInfo::selected`) rather than one focusable node per
  row.
- While a list has focus, claim arrow keys with egui's focus lock
  (`EventFilter { vertical_arrows: true, horizontal_arrows: true, .. }`) so
  egui's spatial focus navigation does not move focus to another widget. Leave
  `tab: false` so Tab can still leave the list. Handle Esc in the same focused
  list handler.
- Keep navigation state in the app (`Selection`, Browse selection) and keep row
  painting pure. Add small pure helpers for "next/previous selectable row",
  paging, and fold/expand transitions so they can be unit-tested without egui.
- For results, maintain selectable row indices when `rows` is rebuilt; moving
  the cursor should not scan every row and every keypress should not rebuild
  the row list. The rows are virtualized, so scroll the selected row into view
  and resolve selection from the row index, not from the visible range.
- Direct focus (`Ctrl+F`, `Ctrl+L`, `Ctrl+Shift+F`, `Ctrl+Shift+L`) requests
  focus and uses `TextEditState` to select all existing text. Ctrl+Tab moves
  focus without selecting field text; entering a list still selects its
  preserved or first row.
- Type-to-search must append from the key/text event in the same frame; a field
  focused on a later frame will not see that event. Ignore it while a dialog is
  open or a modifier (Ctrl/Alt/Shift) is held.
- Route keys by focus target instead of adding more independent Enter/Esc
  handlers. In particular, there must be one definition of Esc priority and one
  owner for list Enter so a key cannot both navigate and trigger a field/button.
- Preserve the existing Tab-to-accept-ghost behavior exactly; Ctrl+Tab and the
  direct focus shortcuts bypass it.

## Phases

### Phase 1 — Make lists navigable

- Single focusable results list and Browse table.
- Arrow/Page/Home/End movement, Enter open, results folding, Browse enter/parent.
- Down from Find/In into the list and Up from the first row back.
- Layered Esc, selection preservation, scroll-into-view, focus rings, single Tab
  stop, no focus loss on list updates.
- Pure selection helpers and keyboard tests.

Exit criterion: from launch, a keyboard-only user can type a query, search,
enter results, navigate, fold, open, return, and edit the query. Browse can be
entered, navigated, and exited without a mouse. Filters remain reachable with
Tab.

### Phase 2 — Direct commands and discoverability

- Ctrl+F, Ctrl+L, Ctrl+Shift+L, Ctrl+Shift+F, Ctrl+Right/Left,
  Ctrl+Tab/Ctrl+Shift+Tab, Ctrl+, and F1.
- F1 reference window; tooltip shortcut hints.
- Dialog keyboard handling and focus restoration; background shortcuts suspended
  while a dialog is open.
- Type-to-search from lists and Browse sort shortcuts.

Exit criterion: every pane and dialog is reachable in one or two keys; no
shortcut double-fires; Esc has one observable priority order.

### Phase 3 — Polish

- Future polish: smart folder-navigation selection.
- Accessibility pass for list announcements and selected state.
- Contrast/theme check of focus rings at 780×480 and 1100×720 in both bundled
  and file themes.
- Performance check with large result sets; no per-key full-list scans.

## Verification

Manual scenarios:

1. Launch → File name focused → type a name/extension filter → Enter query in
   Find → Enter → wait/stream → Down → Up/Down → Space/Left/Right → Enter opens
   → return to app → selection unchanged.
2. Launch → In (Ctrl+L) → Enter path → Down → arrows → Right/Enter enters
   folder → Left/Alt+Left/Alt+Right → Ctrl+R → Ctrl+F → type → Enter.
3. Ctrl+Shift+F opens and focuses Filters (Include); Tab/Space/Enter edit
   filters; Esc returns to Find; Down enters results.
4. Ctrl+Tab/Ctrl+Shift+Tab cycles focus stops; closed Filters are skipped;
   Ctrl+Right opens and focuses the Destination; Ctrl+Left retracts it; Tab
   between file lists switches panes; focus ring is always visible; Tab never
   walks individual rows.
5. Ctrl+, then Esc closes Preferences and restores focus; F1 opens and closes
   the shortcut reference; background shortcuts do not fire while either is
   open.
6. List becomes empty under a filter/refresh: focus returns to the owner field
   instead of being lost.

Automated coverage:

- Pure tests for row movement/paging/skipping spacers, fold/expand transitions,
  selection preservation, and owner-field selection.
- Keyboard component tests that pump frames and send events for search list
  navigation, Browse navigation, Down/Up handoff, layered Esc, single-Tab-stop
  behavior, and dialogs. Existing tests for Tab/ghost behavior must keep
  passing.

## Not in this plan

- No automatic focus jump into results after a search; Down is explicit.
- No vim/leader modes, configurable key bindings, or command palette in this
  pass.
- No change to the inline-suggestion Tab contract or to the Browse
  history shortcuts. Refresh is now Ctrl+R, and F5/F6 are file operations.
