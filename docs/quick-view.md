# Quick view

[← Documentation](README.md)

F3 shows the file under the cursor in the other pane: text with syntax
colours, a hex view, images, directories and diffs.

## Basics

- F3 opens the quick view for text, directories, binaries and images; Esc
  closes it (or Tab back and F3, as it opened). Settings can send F3 to
  your `$PAGER` instead.
- Tab gives it the keyboard: arrows, PgUp/PgDn and Home/End scroll it, ←/→
  scroll sideways when lines aren't wrapped (Options > Wrap Lines, shared
  with the [editor](editor.md)).
- F4 edits the file shown.
- Ctrl+G goes to a line (in hex: an offset, as F5).
- Its status bar, as the panes' (or with Plain panes its bottom border),
  says what's shown: `312 lines · 1,845 words · 12.4 KB · UTF-8`, a diff's
  `+12 −3`. Counts with `n+` are of the first 1 MB only.
- A click on the path in its title copies the path; a click on the view
  gives it the keyboard.

## Selecting and copying text

In the text of a file (not in hex, a diff or a picture) the mouse selects,
as in the editor:

- a drag selects from where it started to the pointer;
- a double click selects a word;
- Shift+click stretches the selection to there;
- a plain click, Esc, or another file lets go of it; scrolling keeps it.

With the keyboard on the quick view, Ctrl+A selects all the text (of a big
file, the first 1 MB it shows) and Ctrl+C copies the selection the way the
editor's Ctrl+C does (the desktop's clipboard on Wayland, through
`wl-copy`), with a flash on the bottom row: `Copied 12 lines`, or within
one line `Copied 34 chars`; with nothing selected, `Nothing selected`.
A selection running to the end of a file that ends with a line break
copies that line break too, as the editor does (not for a big file's
first 1 MB, which isn't its end).
The selection is only of the text: never the line numbers, the other pane
or the find bar, and wrapped lines and tabs count as the text they show.
There's no keyboard cursor; while the find bar is open the mouse doesn't
select (the match is the selection there). The terminal's own Shift+drag
selection works as always.

## Find

With the keyboard on the quick view, Ctrl+F finds in the text:
F3/Shift+F3 go to the next/previous match, Esc clears.
In big files find covers the first 1 MB. There is no search in hex yet.

## Syntax highlighting

Code is coloured in the quick view, in diffs and in the built-in editor:
68 languages bundled with syntect (Rust, C/C++, C#, Python, JavaScript,
JSON, shell, Markdown…). Close relatives such as TypeScript, Vue, TOML,
Kotlin or a Dockerfile borrow a related syntax. The syntax is known from
the file's name or its first line.

- It's coloured in the background, so big files open at once and typing in
  the editor stays instant; lines over 16 KB stay plain.
- Works with both colour schemes.
- Settings: Syntax highlighting, on by default. A build with
  `--no-default-features` leaves it out (see [Installing](install.md)).

## Line numbers

Settings: Line numbers (off by default) shows them down the left of the
quick view, the editor and diffs, either by a line or on a shade of their
own (Settings: line number shading). In the editor the cursor's line is
lit up too.

## Hex view

Norton Commander style: a binary file shows as the offset, the bytes in
UPPERCASE hex and their code page 437 characters, as in DOS. 16 bytes a
row; 8 in a narrow pane; 8 without characters on an 80-column terminal.

With the keyboard on the quick view:

| Key | Does |
|---|---|
| F3 | Switches a text file between text and hex (a binary one stays hex) |
| F5 | Goto: `0x1A40`, `1A40h`, `6720` or `50%` |
| Ctrl+G | Goto, as F5 |

- Options > Hex View turns hex on and off too. Another file starts as it
  comes again. The status bar shows where you are.
- A file on disk is read a window at a time, so gigabyte files scroll to
  their end. In an archive or a `.xz`/`.gz` the hex view covers the first
  1 MB.
- No search in hex yet.

## Changed files: diffs

In a git repository, F3 on a changed file (in the listing or in Git
Changes) opens its diff. With the keyboard on the quick view, F3 then goes
Diff, Text, Hex and back, the key bar naming the next. A changed binary
file shows as binaries do, with `modified (binary)` on the status bar.
Ctrl+D switches between the readable diff and git's own. See
[Git](git.md#diffs).

## Compressed files

F3 on a single compressed file (`data.json.xz`, `notes.txt.gz`) shows it
decompressed, read-only: the first 1 MB of what it unpacks to. See
[Archives](archives.md#single-compressed-files).

## Images

Images show in the quick view with Sixel, Kitty or iTerm2 graphics, or in
coloured half blocks elsewhere.

On a bare Linux console (tty), Peter Commander shows images full-screen
itself, with F3 or Enter: ←/→ for the next or previous image, Esc (or `q`)
to return.
