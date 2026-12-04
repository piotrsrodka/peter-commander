# Installing

[← Documentation](README.md)

Every way to install Peter Commander and `pce`, its editor on its own, with
the details the main README leaves out.

Peter Commander is a TUI app and needs a real interactive terminal: it
won't run under a non-interactive script or with piped output.

## With Cargo (Linux, macOS, Windows)

Already have Rust? This works everywhere:

```sh
cargo install peter-commander
```

- It installs `pce` (a small launcher for the main binary) in
  `~/.cargo/bin` too. If another crate's `pce` is already there, use
  `cargo install --force peter-commander`, or
  `cargo install peter-commander --bin peter-commander` to skip it.
- Syntax highlighting is the default `syntax` feature;
  `--no-default-features` builds a smaller binary without it.

## Arch Linux / Omarchy

```sh
git clone https://github.com/piotrsrodka/peter-commander.git
cd peter-commander/packaging/arch
makepkg -si
```

Installs `peter-commander` system-wide as `/usr/bin/peter-commander`, with
`pce`. Requires sudo.

## Debian / Ubuntu

Download the `.deb` for your machine (`amd64` or `arm64`) from the
[latest release](https://github.com/piotrsrodka/peter-commander/releases/latest)
and install it:

```sh
sudo apt install ./peter-commander_*.deb
```

Installs `peter-commander` and `pce` system-wide in `/usr/bin`. Works on
Debian 12, Ubuntu 22.04 and newer.

<!-- TODO: uncomment once the apt repo is live (packaging/debian/README.md)
### From the APT repository

Updates then come with `sudo apt update && sudo apt upgrade`. Needs `curl`
(`sudo apt install curl`).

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

To remove it later: `sudo apt remove peter-commander`, then delete
`/etc/apt/sources.list.d/peter-commander.sources` and
`/etc/apt/keyrings/peter-commander.gpg`.
-->

## Fedora

```sh
sudo dnf copr enable piotrsrodka/peter-commander
sudo dnf install peter-commander
```

Installs `peter-commander` and `pce` system-wide in `/usr/bin`. Fedora 43
and newer, `x86_64` and `aarch64`.

## Other Linux

**Step 1: install Rust** (skip if `cargo --version` already works):

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

**Step 2: build and install:**

```sh
git clone https://github.com/piotrsrodka/peter-commander.git
cd peter-commander
./scripts/install.sh
```

No sudo needed. See [the install script](#the-install-script) below for
what it does.

## macOS

**Step 1: install Rust** (skip if `cargo --version` already works):

```sh
brew install rust
```

**Step 2: build and install:**

```sh
git clone https://github.com/piotrsrodka/peter-commander.git
cd peter-commander
./scripts/install.sh
```

No sudo needed. `cargo install peter-commander` works as well.

## Windows

Download `peter-commander.exe` from the
[latest release](https://github.com/piotrsrodka/peter-commander/releases/latest)
and run it: no installer needed. For `pce`, put `pce.exe` from the same
release in the same folder.

## The install script

`scripts/install.sh` (Linux and macOS):

- builds a release binary with Cargo (if `cargo` isn't found, it says how
  to install Rust and stops);
- copies it to `~/.local/bin/peter-commander`, safely even while it's
  running (as `$EDITOR`, say);
- links `~/.local/bin/pce` to it, unless a `pce` there is another program,
  which it leaves alone;
- tells you to add `~/.local/bin` to your `PATH` if it isn't there;
- runs `scripts/setup-alias.sh`, which adds `alias pc=peter-commander` to
  `~/.zshrc` or `~/.bashrc`, unless `pc` is already a command, the rc file
  already has a `pc` alias, or the shell is neither zsh nor bash (then it
  prints the line to add yourself).

With the alias, `pc ~/projects` works the same as
`peter-commander ~/projects`.

## On a bare Linux console

On a Linux text console (a tty, no desktop) Peter Commander still draws
proper frames and colours, and shows images full-screen by itself, with F3
or Enter (←/→ for the next image, Esc to return). See
[Quick view](quick-view.md#images).
