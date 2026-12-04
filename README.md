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

## Why Peter Commander?

The NC muscle memory works unchanged: F3 view, F4 edit, F5 copy, F6 move, F7 mkdir, F8 delete,
Tab, Ctrl+O. It looks like the rest of your desktop instead of a 1990s time capsule (unless you
want the time capsule), and it's safe by default: delete goes to the trash. One small binary,
no Python, no plugins to set up.

## Highlights

- **Norton Commander look and keys:** two panes, F-key bar, menus; Omarchy theme or classic blue.
- **Quick view (F3):** syntax colours for 68 languages, NC-style hex, images, diffs; select and copy text with the mouse.
- **Built-in editor (F4)** with Notepad keys and bracket matching; alone as `pce`, a fine `$EDITOR`.
- **Git Changes (Ctrl+G):** stage with F2, discard with F8, readable coloured diffs, unpushed commits, history.
- **Git Fetch, Pull, Commit and Push** in the Command menu: in the background, pull fast-forward only, commit what's staged.
- **Git status in the listing:** changed files lettered, ignored ones dimmed, branch with ahead/behind.
- **Tree view** in either pane; copy, move and delete work on nested files.
- **Archives:** browse zip and tar like directories, unpack, compress; peek into `.gz`/`.xz`.
- **Mouse everywhere:** click, double click, right click to mark, wheel, drag to resize panes.
- **Safe by default:** F8 goes to the trash; bulk rename in `$EDITOR` warns before overwriting.
- **Full info or Minimum info:** one switch for headers, status bars, line numbers and more.
- **Runs anywhere:** one small binary for Linux, macOS, Windows, even a bare Linux console.

## Install

**Arch Linux / Omarchy** (needs sudo):

```sh
git clone https://github.com/piotrsrodka/peter-commander.git
cd peter-commander/packaging/arch && makepkg -si
```

**Debian 12, Ubuntu 22.04 and newer:** get the `.deb` (`amd64` or `arm64`) from the
[latest release](https://github.com/piotrsrodka/peter-commander/releases/latest), then
`sudo apt install ./peter-commander_*.deb`.

Or add the APT repository, so `apt upgrade` brings new versions:

```sh
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://piotrsrodka.github.io/peter-commander/apt/peter-commander.gpg | sudo tee /etc/apt/keyrings/peter-commander.gpg > /dev/null
sudo tee /etc/apt/sources.list.d/peter-commander.sources > /dev/null <<'EOF'
Types: deb
URIs: https://piotrsrodka.github.io/peter-commander/apt
Suites: stable
Components: main
Signed-By: /etc/apt/keyrings/peter-commander.gpg
EOF
sudo apt update
sudo apt install peter-commander
```

**Fedora** (43 and newer, `x86_64` and `aarch64`):

```sh
sudo dnf copr enable piotrsrodka/peter-commander
sudo dnf install peter-commander
```

**Cargo** (Linux, macOS, Windows): `cargo install peter-commander`

**Other Linux, macOS** (without root): install Rust (`brew install rust` on macOS), then run
`./scripts/install.sh` from a clone: it installs to `~/.local/bin` and sets up a `pc` alias.

**Windows:** download `peter-commander.exe` (and `pce.exe`) from the
[latest release](https://github.com/piotrsrodka/peter-commander/releases/latest); no installer.

All packages include `pce`. Details: [docs/install.md](https://github.com/piotrsrodka/peter-commander/blob/master/docs/install.md).

## Quick start

`peter-commander [LEFT_DIR [RIGHT_DIR]]`, or `pc`; `pce FILE` for the editor alone.

| Key | Does |
|---|---|
| F1 | Help (←/→ flip the pages) |
| F2 / F7 | Rename / new directory (Shift+F4: new file) |
| F3 | Quick view in the other pane; Tab gives it the keyboard |
| F4 | Edit in the other pane; F4 again: full screen |
| F5 / F6 | Copy / move to the other pane |
| F8 | Delete to the trash (Shift+F8: for good) |
| F9 / F10 | Menu / quit |
| Tab | Switch panes |
| Enter | Open: a directory, an archive, a text file in the editor; run a program |
| Insert | Mark a file |
| Ctrl+F | Quick search by name |
| Ctrl+G | Git Changes |
| Ctrl+O | Show the terminal and the last command's output |
| Ctrl+U | Swap the left and right panels |
| Alt+L / Alt+R | Left / Right pane menu: Full, Brief, Two Columns, Tree, columns, sort |
| Typing | Goes to the command line; Enter runs it |

## Documentation

The full manual is in [docs/](https://github.com/piotrsrodka/peter-commander/blob/master/docs/README.md):
[Installing](https://github.com/piotrsrodka/peter-commander/blob/master/docs/install.md) · [Starting](https://github.com/piotrsrodka/peter-commander/blob/master/docs/usage.md) ·
[Keys](https://github.com/piotrsrodka/peter-commander/blob/master/docs/keys.md) · [Panes and files](https://github.com/piotrsrodka/peter-commander/blob/master/docs/panes.md) ·
[Quick view](https://github.com/piotrsrodka/peter-commander/blob/master/docs/quick-view.md) · [Editor and pce](https://github.com/piotrsrodka/peter-commander/blob/master/docs/editor.md) ·
[Git](https://github.com/piotrsrodka/peter-commander/blob/master/docs/git.md) · [Archives](https://github.com/piotrsrodka/peter-commander/blob/master/docs/archives.md) ·
[Mouse](https://github.com/piotrsrodka/peter-commander/blob/master/docs/mouse.md) · [Settings](https://github.com/piotrsrodka/peter-commander/blob/master/docs/settings.md)

## License

MIT — see [LICENSE](https://github.com/piotrsrodka/peter-commander/blob/master/LICENSE).
