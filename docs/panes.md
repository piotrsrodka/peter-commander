# Panes and files

[← Documentation](README.md)

The two panes: how they list files, the Left and Right menus, tree view,
marks, quick search, file operations and the command line.

## The panes

- Two panes side by side; Tab switches the active one. Alt+F1 points the
  left pane at the right pane's directory, Alt+F2 the other way. Ctrl+U
  swaps them (see [Swapping the panels](#swapping-the-panels)).
- The panes (and the F3 [quick view](quick-view.md)) follow changes made on
  disk by other programs.
- Each pane has a status row (Settings: status bars); in a git repository
  it shows the branch and the changes (see [Git](git.md)).
- Sizes are in decimal units, as the desktop shows them (1 KB = 1000 B).
- Fits a tiny terminal: as it gets shorter, the F-key bar, menu bar, status
  row, column names and command line give their rows to the files one by
  one (F9 still opens the menu, and a long menu scrolls).
- Drag the border between the panes to resize them (see [Mouse](mouse.md));
  Options > Equal Panes puts it back at 50/50.

## Left and Right menus

As in Norton Commander, the Left and Right menus (Alt+L, Alt+R, or F9) set
how that pane lists its entries:

- **Full** or **Brief** (names only, in one column);
- **Tree** (see [below](#tree-view));
- the **Size**, **Date** and **Time** columns, each on or off;
- sort by **Name**, **Extension** (type), **Time** or **Size**; picking the
  same sort again reverses it;
- **Re-read**.

Each pane keeps its own, remembered for the next start.

Brief is Full with no column: ticking a column in Brief switches to Full
with just that one, unticking the last one is Brief, and Full brings back
the columns there were.

Space on an item applies it and keeps the menu open (so does Space on any
menu switch, e.g. Options > Wrap Lines); Enter after that only closes it.

A click on a column header sorts by it, and again the other way. Sorted by
type, the Name header says `Type ↑` and a click there reverses that sort.

## Tree view

Left/Right > Tree lists the pane as a tree, with Full or Brief (the columns
stay as they're set). Directories open below themselves, indented, with
`▸`/`▾` before them.

| Key | In the tree |
|---|---|
| → | Opens a closed directory; on an open one: to its first entry |
| ← | Closes an open directory; elsewhere: up to the directory it's in |
| Enter | Goes into a directory, as always; `..` goes up and keeps it open |
| Click on `▸`/`▾` | Opens or closes the directory |

- With text typed on the command line, ←/→ are the command line's.
- Copy, move, delete, view, edit, rename and marks work on nested files
  where they are, marks from several levels at once (Rename Selected wants
  them in one directory).
- MkDir and New File create in the directory of the row under the cursor.
- Quick search goes by the names shown.
- Open directories stay open across reloads; archives are always listed
  flat (Tree is greyed out there).

## Marks

- Insert marks or unmarks the entry and moves down; a right click marks a
  file without moving the cursor.
- File > Select File marks as Insert does. Select Files and Unselect Files
  ask for patterns (e.g. `*.jpg *.png`) and mark or unmark the files that
  match; Invert Selection flips the marks.
- F5, F6, F8 and Compress work on the marked entries, or the one under the
  cursor if none is marked. Rename Selected needs one or more marked.

## Quick search

Ctrl+F (or Command > Quick Search) jumps to a file by typing part of its
name, shown in a small `Search:` box on the active pane's bottom edge, as
in Norton Commander. Up/Down step through the matches, Backspace takes a letter back, Esc
or Enter ends the search. Any other key ends it and then does what it
normally does (F5 copies the entry just found, say). A click outside the
box ends it too.

## Swapping the panels

Ctrl+U (or Command > Swap Panels) swaps the left and right sides, as in
Norton Commander: each pane goes over with everything in it (directory,
cursor, marks, Full/Brief/Tree, sort, Git Changes, an open archive), and so
do the quick view or the editor beside it. The border between them
mirrors, and the keyboard stays with the same pane. What each side keeps
for the next start (its view, sort, the border) goes along. Not with the
editor full screen, nor in `pce`; with the editor's keyboard (in its
pane) Ctrl+U is the editor's, which does nothing with it: click the list
first.

## File operations

| Key | Does |
|---|---|
| F2 | Rename the entry |
| F5 / F6 | Copy / move the marked or selected entries to the other pane |
| F7 | Make a directory |
| Shift+F4 | Make a new empty file |
| F8 | Move to the desktop trash (or delete, per Settings) |
| Shift+F8 | Delete permanently |

- In windows with a name or path, typing edits it. Up enters the field
  (Left/Right move the cursor), Down goes to the buttons.
- F5/F6: a new name copies beside a same-named file.
- Copy and move show a progress bar and can be cancelled; Esc or
  [ Background ] lets them run while you work, and Ctrl+B (Command > Show
  Progress) shows the progress again.
- Delete goes to the desktop trash by default (Settings: trash). Shift+F8
  deletes for good. There is no trash on Android (Termux): F8 deletes
  there.
- **Rename Selected** (File menu, one or more marked files): edits the
  names together, one per line, in the built-in editor full screen (or in
  your `$EDITOR`, with Settings: External editor), and warns before
  anything is overwritten. In the built-in editor, save the list (Ctrl+S)
  and close it (Esc) to go on; closed without saving, nothing is renamed.
- Compress and Decompress: see [Archives](archives.md).

## Opening files

Enter on the entry under the cursor:

- a directory: goes into it;
- an archive: browses it (see [Archives](archives.md));
- an executable script or binary: runs it directly, in the pane's
  directory;
- a text file: edits it, as F4 does (see [Editor](editor.md));
- images, PDFs, audio, video and HTML: opens them in your system's default
  app;
- on a bare Linux console (tty), an image is shown full-screen by Peter
  Commander itself (see [Quick view](quick-view.md#images)).

## The command line

- Type anywhere to fill the command line at the bottom; Enter runs it in
  the active pane's directory, or opens the selection if it's empty. `cd`
  works.
- Once something is typed it has a cursor: ←/→, Ctrl+←/→ by word,
  Home/End, Delete, and a click move or edit it. Esc clears it (or closes
  F3's view).
- Pasting into it never runs anything: only the first line goes in, to
  check and run with Enter.
- The prompt shows the active pane's folder name (`~` at home), or its full
  path with the Full path prompt setting.
- Ctrl+O hides the panels to show the terminal under them, with the
  previous command output. After a command, Peter Commander waits for Enter
  or returns at once, per Settings.
- Ctrl+L (Command > Show Logs) shows recent status and error messages.
