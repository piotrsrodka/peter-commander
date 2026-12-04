# Editor

[← Documentation](README.md)

The built-in text editor (F4), and `pce`, the same editor on its own.

## Opening

- F4 (or Enter on a text file) edits the file in the other pane; F4 again
  makes it full screen.
- A click on the file list beside the editor gives it the keyboard (there
  F4 edits another file, F3 views one); Tab there, or a click in the text,
  gives it back. In the editor Tab indents.
- Command > Open Editor starts an untitled text.
- Esc clears a selection, or else closes the editor and goes back to the
  quick view you came from.
- Closing and quitting ask first about unsaved changes.
- Full screen can hide the menu bar: focus mode (Settings: Focus mode
  editor).
- Or edit in your `$EDITOR` instead (Settings: External editor sends F4
  there).
- File > Rename Selected opens the list of marked names here, full screen
  (see [Panes and files](panes.md#file-operations)): Ctrl+S, then Esc,
  renames; closed without saving, nothing is.
- Ctrl+U swaps the sides, the editor along, whether the keyboard is in
  the editor (it stays there, with everything unsaved) or on the list
  beside it; not full screen (see
  [Swapping the panels](panes.md#swapping-the-panels)).

## Keys

Notepad keys:

| Key | Does |
|---|---|
| Ctrl+S | Save (File > Save As... for a new name) |
| F2 | Rename the file being edited |
| Ctrl+Z / Ctrl+Y | Undo / redo |
| Ctrl+A | Select all |
| Ctrl+C / Ctrl+X / Ctrl+V | Copy (a flash says how much: `Copied 3 lines`, `Copied 12 chars`) / cut / paste |
| Shift+arrows | Select |
| Ctrl+←/→ | Move by word |
| Home / End | Line start / end |
| Ctrl+Home / Ctrl+End | File start / end |
| Tab | Indent (see below) |
| Shift+Tab | Unindent: a tab or up to 4 spaces off the line's start |
| Ctrl+Backspace / Ctrl+Delete | Delete a word |
| Ctrl+F | Find |
| F3 / Shift+F3 | Next / previous match |
| Ctrl+G | Go to line: `12`, or `12:5` for line and column |
| Ctrl+U | Swap the panels, the editor along (not full screen) |
| F9, Alt+E | Menu, Edit menu |

- Tab puts in spaces up to the next multiple of 4 columns, or a real tab
  character in Makefiles (`Makefile`, `GNUmakefile`, `*.mk`), Go files and
  files already indented mostly with tabs (judged by the first few hundred
  indented lines). `.editorconfig` isn't read.
- With a selection over several lines, Tab indents each of them by one level
  and Shift+Tab unindents them; the same lines stay selected, and Ctrl+Z
  undoes it in one step. Empty lines aren't indented.
- In Find, typing searches as you go (case doesn't matter); Enter keeps the
  match selected, Esc clears it; F3 goes on.
- The bracket at the cursor is marked with its partner: `()`, `[]`, `{}`,
  and `<>` in HTML/XML-like files.
- Mouse: a click places the cursor, Shift+click or a drag selects. A click
  on the path in the title copies it.

## What it shows

- Code is coloured as in the quick view (Settings: Syntax highlighting; see
  [Quick view](quick-view.md#syntax-highlighting)).
- Settings: Line numbers shows them down the left, and lights up the
  cursor's line.
- Optional line wrap: Options > Wrap Lines, shared with the F3 quick view
  (which scrolls sideways with ←/→ when unwrapped).
- Line endings and tabs are kept as they are; a stray CR shows as `␍`.

## pce: the editor alone

`pce` is Peter Commander's built-in editor on its own, full screen, with the
same keys (F1 shows them), theme and settings: for quick edits from the
shell, and as `$EDITOR`.

```sh
pce notes.txt                      # edit a file (one not there yet is made on the first save)
pce +12 src/main.rs                # starting at line 12
pce                                # an untitled text; Save asks for a name
git config --global core.editor pce
export EDITOR=pce                  # crontab -e, and the rest
pce .                              # a directory: Peter Commander itself, there
```

- Given a directory, as tools that run `$EDITOR .` do (expecting nvim's file
  browser), it starts the whole file manager with its left pane there, just
  like `peter-commander DIR`.
- Esc, F10 or Ctrl+Q close it, asking first about unsaved changes.
- `peter-commander --edit [+N] [FILE]` is the same thing.
- It comes with `cargo install peter-commander` (a small launcher for the
  main binary), the Arch and Debian packages, the Windows release
  (`pce.exe`) and `scripts/install.sh`. See [Installing](install.md) for a
  clash with another crate's `pce`.
