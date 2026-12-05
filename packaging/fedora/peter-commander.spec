# COPR spec, not for official Fedora packaging: crates come from crates.io
# at build time (pinned by Cargo.lock), so the COPR project needs
# "Enable internet access during builds" switched on.

# The binary is stripped (see %%build): nothing for a debuginfo package.
%global debug_package %{nil}

Name:           peter-commander
Version:        0.15.0
Release:        1%{?dist}
Summary:        Norton Commander-style dual-pane file manager for the terminal

License:        MIT
URL:            https://github.com/piotrsrodka/peter-commander
Source0:        %{url}/archive/refs/tags/v%{version}/%{name}-%{version}.tar.gz

ExclusiveArch:  x86_64 aarch64

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc

%description
Peter Commander is a dual-pane file manager for the terminal in the style
of Norton Commander: two panes, F-keys and a command line at the bottom.
It includes a viewer and an editor (also available alone as pce).

%prep
%autosetup

%build
# Keep cargo's registry and cache inside the build tree, not in $HOME.
export CARGO_HOME="$PWD/.cargo-home"
# Fedora's RUSTFLAGS (set by %%build) ask for debuginfo and no stripping,
# overriding the release profile; without a debuginfo package, strip as
# the profile does. Later flags win.
export RUSTFLAGS="${RUSTFLAGS:-} -Cdebuginfo=0 -Cstrip=symbols"
cargo build --release --locked

%install
install -Dm755 target/release/%{name} %{buildroot}%{_bindir}/%{name}
# pce, the editor alone: the same binary, which notices the name it was
# run under (the separate pce launcher is only for `cargo install`).
ln -s %{name} %{buildroot}%{_bindir}/pce

%files
%license LICENSE
%doc README.md
%{_bindir}/%{name}
%{_bindir}/pce

%changelog
* Sat Dec 05 2026 Piotr Śródka <piotr.srodka@hey.com> - 0.15.0-1
- Update to 0.15.0

* Fri Dec 04 2026 Piotr Śródka <piotr.srodka@hey.com> - 0.14.0-1
- First COPR build
