# Peter Commander

[![Rust](https://github.com/piotrsrodka/peter-commander/actions/workflows/rust.yml/badge.svg)](https://github.com/piotrsrodka/peter-commander/actions/workflows/rust.yml)

**Norton Commander, reborn for the modern terminal.** Two panes, F-keys,
a command line at the bottom: the file manager you remember from DOS,
written in Rust with [Ratatui](https://ratatui.rs). Made for
[Omarchy](https://omarchy.org) and follows its theme, and runs on any
Linux, macOS, or Windows.

![Peter Commander: quick view, copy, new directory, delete to trash](https://raw.githubusercontent.com/piotrsrodka/peter-commander/master/docs/demo.gif)

Miss the blue? Switch on the classic Norton Commander colors in
Options > Settings:

![Peter Commander in classic Norton Commander colors](https://raw.githubusercontent.com/piotrsrodka/peter-commander/master/docs/nc.jpeg)

```sh
cargo install peter-commander
```

## Why Peter Commander?

- **The NC muscle memory, unchanged.** F3 view, F4 edit, F5 copy, F6 move,
  F7 mkdir, F8 delete, Tab to switch panes, Ctrl+O for command output.
- **Matches your desktop.** Picks up the current Omarchy theme, so it
  looks like the rest of your system instead of a 1990s time capsule
  (unless you want the time capsule).
- **Safe by default.** Delete goes to the desktop trash; Shift+F8 when you
  really mean it. Bulk renames warn before anything is overwritten.
- **Works without a desktop.** On a bare Linux text console it still
  draws proper frames and colors, and shows images full-screen by itself.
- **One small binary.** No Python, no plugins to set up. `cargo install`,
  `makepkg` on Arch, or a single `.exe` on Windows.

## Features

- Dual-pane file browsing; the panes (and the F3 preview) follow changes
  made on disk by other programs
- File operations: rename, copy, move, mkdir, new file, delete
- Delete to the desktop trash (optional, on by default); Shift+F8 deletes permanently
- Copy/move with a progress bar, cancellable, can be sent to the background
- Left and Right menus, as in Norton Commander, for that pane: Full or Brief (names only, in one
  column), Tree, the Size, Date and Time columns each on or off, sort by name, extension (type), time
  or size (the same again reverses it), Re-read; each pane keeps its own, remembered for the next
  start. Brief is Full with no column: ticking a column in Brief switches to Full with just that one,
  unticking the last one is Brief, and Full brings back the columns there were. Space on an item
  applies it and keeps the menu open (so does Space on any menu switch, e.g. Options > Wrap Lines);
  Enter after that only closes it
- Tree view (Left/Right > Tree, with Full or Brief): directories open below themselves, indented,
  with `▸`/`▾` before them. → opens a directory (on an open one: to its first entry), ← closes it
  (elsewhere: up to the directory it's in), a click on the triangle toggles it; Enter still goes into
  a directory, and `..` goes up keeping it open. With text typed on the command line, ←/→ are the
  command line's. Copy, move, delete, view, edit, rename and marks work on nested files where they
  are, marks from several levels at once; MkDir and New File create in the directory of the row
  under the cursor. Open directories stay open across reloads; archives are always listed flat
- A click on a column header sorts by it, and again the other way; sorted by type, the Name header
  says `Type ↑` and a click there reverses that sort
- Quick search: jump to a file by typing part of its name (Command menu)
- Rename selected files together in your `$EDITOR`, with a warning before anything is overwritten
- Browse zip, tar, tar.gz and tar.xz archives like directories (read-only): F3 views a file in one, F5 copies files out, File > Decompress unpacks a whole archive beside it, into a directory named after it (or, for an archive of a single directory or file, just that)
- F3 on a single compressed file (`data.json.xz`, `notes.txt.gz`) shows it decompressed, read-only (the first 1 MB of what it unpacks to); File > Decompress writes it out beside it as `data.json`, keeping the original, in the background with a progress bar
- Compress files and directories into a new zip or tar.gz beside them (File > Compress...), in the background with a progress bar
- Respects theme selection in Omarchy
- Quick preview (F3) for text, directories, binaries and images (Sixel, Kitty or iTerm2 graphics, colored half blocks elsewhere);
  Tab onto it and Ctrl+F finds in the text (F3/Shift+F3 next/previous, first 1 MB of big files),
  F4 edits the file shown, Ctrl+G goes to a line; Esc closes it; its status bar, as the panes' (or
  with Plain panes its bottom border), says what's shown
  (`312 lines · 1,845 words · 12.4 KB · UTF-8`, a diff's `+12 −3`)
- Line numbers down the left of the quick view, the editor and diffs (Settings: Line numbers, off
  by default; by a line or on a shade of their own); in the editor the cursor's line is lit up too
- Syntax highlighting in the F3 preview, diffs' code and the built-in editor (68 languages bundled
  with syntect: Rust, C/C++, C#, Python, JavaScript, JSON, shell, Markdown…; close relatives such
  as TypeScript, Vue, TOML, Kotlin or a Dockerfile borrow a related syntax), coloured in the
  background so big files open at once and typing stays instant;
  works with both colour schemes (Settings: Syntax highlighting, on by default)
- Hex view in the quick view, Norton Commander style: a binary file shows as offset, bytes in
  UPPERCASE hex and their code page 437 characters (16 bytes a row, 8 in a narrow pane, 8 without
  characters on an 80-column terminal); with the preview's keyboard (Tab) F3 switches a text file
  between text and hex (also Options > Hex View; a binary one stays hex), a changed text file
  (in a git repo, the listing or Git Changes) round Diff, Text and Hex, the key naming the next
  (a changed binary file shows as binaries do, `modified (binary)` on the status bar), and F5 Goto jumps to `0x1A40`, `1A40h`, `6720`
  or `50%`. A file on disk is read a window at a time, so gigabyte files scroll to their end; in
  an archive or a `.xz`/`.gz` the hex view covers the first 1 MB. No search in hex yet
- Built-in text editor (F4) in the other pane, or full screen with F4 again:
  Notepad keys (Shift to select, Ctrl+arrows by word, Ctrl+S/Z/Y/A/C/X/V,
  Ctrl+F find with F3/Shift+F3 for the next/previous match, Ctrl+G go to
  line, `12` or `12:5`), the bracket at the cursor marked with its partner
  (`()`, `[]`, `{}`, and `<>` in HTML/XML-like files), optional
  line wrap (Edit or Options menu, shared with the F3 preview, which is
  scrolled sideways with ←/→ when unwrapped), keeps line endings and tabs
  as they are, F2 renames the file being edited, File > Save As, Command >
  Open Editor starts an untitled text, Tab switches the keyboard
  between the editor and the file list beside it, asks before unsaved
  changes are lost, and Esc goes back to the quick view you came from; full screen can
  hide the menu bar (focus mode, Settings); or edit in your `$EDITOR`
  instead (Settings)
- Enter on a text file edits it, as F4 does
- Runs executable scripts and binaries directly
- Opens images, PDFs, audio, video, and HTML in your system's default app
- On a bare Linux console (tty), shows images full-screen itself, with F3 or Enter (←/→ next image, Esc to return)
- Built-in command-line prompt, with `cd` support and a cursor (←/→, Ctrl+arrows by word,
  Home/End, Delete, a click) once something is typed; pasting into it never
  runs anything (only the first line goes in). The prompt shows the active pane's folder
  name (`~` at home), or its full path with the Full path prompt setting
- Ctrl+O shows previous command output
- Git status in a repository: a marker beside each changed name (M modified,
  A added, R renamed, ? untracked, U conflict; a directory shows what changed
  under it), ignored files dimmed, and in the pane's status row the branch
  with ahead/behind counts and the repo's changes (`git: master ↑2 · 5 modified ·
  2 untracked`) (Settings, on by default; needs `git` in `PATH`, and without it
  the git features are greyed out); kept up to
  date when you `git add`, commit or check out elsewhere, e.g. in a terminal
- Git Changes (Ctrl+G, or Command > Git Changes): the pane lists the repo's
  changed files, as VS Code's Source Control does, under Staged, Changes and
  Untracked, then the commits not pushed yet (Unpushed: Enter opens a commit's
  files, F3 a file's diff in it); F3 shows a row's diff in colour (staged, unstaged, or a new file
  in full), Enter goes to the file in its directory (the next Ctrl+G brings the
  view back as it was), Esc goes back. F2 stages
  the file under the cursor (or unstages a staged one) at once; a conflict
  whose file still has conflict markers asks first, as staging marks it
  resolved. The key bar and File menu name View, Rename and Delete after what F3, F2 and F8 do
  there. F8 asks, then
  discards: a change in the work tree goes back as staged, a staged file goes
  back to HEAD, and an untracked or newly added file goes to the trash
  (Shift+F8, or with the trash setting off: deleted for good). F8 leaves
  conflicts and `git add -N` files alone, saying why. F3 on a
  changed file in the normal listing shows its diff with HEAD; with the
  preview's keyboard F3 goes on to the file's text and hex, and back. Diffs are
  readable by default: no `+`/`-` or git's headers, added and removed lines in
  green and red text, unchanged ones with their code coloured, hunks parted by `line N`; Ctrl+D switches to git's own (Settings
  picks the one to start with). Works with the
  Git status setting off too
- Mouse (Settings: App mouse clicks, on by default): a click puts the cursor on a row and gives
  that pane (or the quick view, or the editor) the keyboard, a double click opens the row as Enter
  does (a text file in the editor), a right click marks a file without moving the cursor, the
  wheel scrolls what's under it without moving the cursor or the focus; menus, the F-key bar,
  column headers, dialog buttons and fields and the Settings switches take clicks; a click on a
  path in a title copies it (said on the menu bar, by the titles); in the editor a click places the cursor and Shift+click or a drag
  selects. Drag the border between the panes to resize them (kept for the next start; Options >
  Equal Panes puts it back), and the pointer turns to a hand or a resize arrow over what takes
  it, in terminals that support OSC 22
- Sizes in decimal units, as the desktop shows them (1 KB = 1000 B)
- Fits a tiny terminal: as it gets shorter, the F-key bar, menu bar, status
  row, column names and command line give their rows to the files one by one
  (F9 still opens the menu, and a long menu scrolls)
- Configurable settings: a Full info / Minimum info preset (column headers, status bars, the
  command line's full path or folder name prompt, git status, line numbers, the diff style, hidden files, the editor's focus mode) and each of those
  on its own; Appearance: colours, syntax highlighting, line number shading; Behaviour: F3
  preview, F4 editor, mouse, trash, the start directory, waiting after a command

## Usage

```sh
peter-commander                    # current dir, or last session (see Settings)
peter-commander ~/projects         # left pane in ~/projects
peter-commander ~/projects ~/tmp   # left and right pane
peter-commander --version          # also -v, -V, -version
peter-commander --help
```

A directory given on the command line wins over where that pane would
otherwise start (including the "Restore last session" setting). With the
`pc` alias from the install script, `pc ~/projects` works the same.

## pce — the editor alone

`pce` is Peter Commander's built-in editor on its own, full screen, with the
same keys (F1 shows them), theme and settings — for quick edits from the
shell, and as `$EDITOR`:

```sh
pce notes.txt                      # edit a file (one not there yet is made on the first save)
pce +12 src/main.rs                # starting at line 12
pce                                # an untitled text; Save asks for a name
git config --global core.editor pce
export EDITOR=pce                  # crontab -e, and the rest
pce .                              # a directory: Peter Commander itself, there
```

Given a directory, as tools that run `$EDITOR .` do (expecting nvim's
file browser), it starts the whole file manager with its left pane there,
just like `peter-commander DIR`.

Esc, F10 or Ctrl+Q close it, asking first about unsaved changes. It
comes with `cargo install peter-commander` (a small launcher for the
main binary), the Arch package and `scripts/install.sh`;
`peter-commander --edit [+N] [FILE]` is the same thing. (`cargo install`
puts `pce` in `~/.cargo/bin` too; if another crate's `pce` is already
there, use `cargo install --force peter-commander`, or
`cargo install peter-commander --bin peter-commander` to skip it.)

## Installing

Already have Rust? This works on Linux, macOS, and Windows:

```sh
cargo install peter-commander
```

Syntax highlighting is the default `syntax` feature; `--no-default-features` builds a
smaller binary without it.

### Arch Linux / Omarchy

```sh
git clone https://github.com/piotrsrodka/peter-commander.git
cd peter-commander/packaging/arch
makepkg -si
```

Installs `peter-commander` system-wide as `/usr/bin/peter-commander`.
Requires sudo.

### Other Linux

**Step 1 — install Rust** (skip if `cargo --version` already works):

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

**Step 2 — build and install:**

```sh
git clone https://github.com/piotrsrodka/peter-commander.git
cd peter-commander
./scripts/install.sh
```

No sudo needed. Installs to `~/.local/bin` and sets up a `pc` alias.

### macOS

**Step 1 — install Rust** (skip if `cargo --version` already works):

```sh
brew install rust
```

**Step 2 — build and install:**

```sh
git clone https://github.com/piotrsrodka/peter-commander.git
cd peter-commander
./scripts/install.sh
```

No sudo needed. Installs to `~/.local/bin` and sets up a `pc` alias.

### Windows

Download `peter-commander.exe` from the
[latest release](https://github.com/piotrsrodka/peter-commander/releases/latest)
and run it — no installer needed. For `pce`, put `pce.exe` from the same
release in the same folder.

---

Peter Commander is a TUI app and needs a real interactive terminal — it
won't run under a non-interactive script or with piped output.

## License

MIT — see [LICENSE](LICENSE).
