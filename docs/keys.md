# Keys

[← Documentation](README.md)

All keys, by where the keyboard is. F1 shows them in the app too (←/→ flip
the help pages).

## Function keys (panes)

| Key | Name | Does |
|---|---|---|
| F1 | Help | The help pages |
| F2 | Rename | Rename the selected entry |
| F3 | View | [Quick view](quick-view.md) (or `$PAGER`, per Settings) |
| F4 | Edit | Edit the file (built-in [editor](editor.md), or `$EDITOR`) |
| Shift+F4 | New File | Create a new empty file |
| F5 | Copy | Copy the marked or selected entries to the other pane |
| F6 | Move | Move them to the other pane |
| F7 | MkDir | Create a new directory |
| F8 | Delete | Move to trash (or delete, per Settings) |
| Shift+F8 | Delete | Delete permanently |
| F9 | Menu | Open the pull-down menu |
| F10 | Quit | Quit Peter Commander |

## Shortcuts and navigation (panes)

| Key | Does |
|---|---|
| Tab | Switch the active pane (or onto the quick view beside it, or back to the editor) |
| Up / Down | Move the selection |
| Home / End | Top / bottom of the listing |
| PgUp / PgDn | Move by one screenful (in Two Columns: both columns) |
| Enter | Open the entry, or run the command line if something is typed (see [Opening files](panes.md#opening-files)) |
| Insert | Mark / unmark the entry and move down |
| ← / → | In [Two Columns](panes.md#two-columns): the same row of the column before / after; in [tree view](panes.md#tree-view): close / open a directory |
| Ctrl+F | Quick Search: jump to a name by typing part of it |
| Ctrl+G | [Git Changes](git.md#git-changes) |
| Ctrl+O | Show the terminal under the panels (previous command output) |
| Ctrl+U | Swap Panels: left and right change places, also from the editor in its pane (see [Swapping the panels](panes.md#swapping-the-panels)) |
| Ctrl+B | Show a copy or move running in the background |
| Ctrl+L | Show Logs: recent status and error messages |
| Ctrl+Q | Quit, as F10 |
| Alt+F1 | Left = Right: point the left pane at the right pane's directory |
| Alt+F2 | Right = Left: the other way |
| Alt+F / Alt+O / Alt+C | Open the File / Options / Command menu |
| Alt+L / Alt+R | Open the Left / Right menu |
| Typing | Fills the [command line](panes.md#the-command-line) |
| Esc | Clears the command line, or closes the quick view |

The File menu's Select File (Insert), Select Files, Unselect Files and
Invert Selection have no other keys.

## Menus

| Key | Does |
|---|---|
| ←/→, ↑/↓ | Move between menus and items |
| Enter | Run the item |
| Space | Apply the item and keep the menu open (Enter then only closes it) |
| Esc, F9 | Close the menu |

## Dialogs

In windows with a name or path, typing edits it. Up enters the field
(←/→ move the cursor, Home/End, Backspace, Delete), Down goes to the
buttons, Enter presses the focused one, Esc cancels.

## Quick view (after Tab)

| Key | Does |
|---|---|
| Arrows, PgUp/PgDn, Home/End | Scroll (←/→ sideways when unwrapped) |
| Ctrl+F | Find; F3 / Shift+F3 next / previous, Esc clears |
| F3 | Diff → Text → Hex and back (a text file: Text ↔ Hex) |
| F5 | Hex: go to `0x1A40`, `1A40h`, `6720` or `50%` |
| Ctrl+G | Go to a line (in hex: an offset) |
| Ctrl+D | Readable diff ↔ git's own (also with the keyboard on the pane) |
| Ctrl+A | Select all the text (see [Selecting and copying text](quick-view.md#selecting-and-copying-text)) |
| Ctrl+C | Copy the selected text |
| F4 | Edit the file shown |
| Esc | Let go of a selection, else close the quick view |
| Tab | Keyboard back to the pane |

## Editor

See [Editor: keys](editor.md#keys). Tab indents there (Shift+Tab unindents),
so the way out is Esc, or a click on the file list beside it. In `pce`, Esc,
F10 or Ctrl+Q close it.

## Git Changes

See [Git Changes](git.md#git-changes): F2 stage/unstage, F3 diff, F4 edit,
F8 discard, Enter go to the file, Esc back.

## Tree view

See [Tree view](panes.md#tree-view).

## Quick search

The search shows in a small box on the active pane's bottom edge.
Up/Down step through matches, Backspace takes a letter back, Esc or Enter
ends it; any other key ends it and does its usual job.

## Full-screen images (Linux console)

←/→ next / previous image, Esc or `q` back.

## Settings

Up/Down move, ←/→ pick a side, Space flips the switch, Tab to the
buttons, Enter Save, Esc or F9 Cancel. See [Settings](settings.md).
