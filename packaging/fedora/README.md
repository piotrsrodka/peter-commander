# Fedora COPR

`peter-commander.spec` builds the release tarball from GitHub with
`cargo build --release --locked`. The crates are downloaded during the build,
so the COPR project needs internet access during builds (off by default).

COPR docs: https://docs.copr.fedorainfracloud.org/user_documentation.html

## One-time setup

1. Create a Fedora account: https://accounts.fedoraproject.org
   (the user name becomes the COPR owner: `dnf copr enable <user>/peter-commander`).
2. Log in at https://copr.fedorainfracloud.org, then copy the API token from
   https://copr.fedorainfracloud.org/api/ into `~/.config/copr`.
3. Install the client: `sudo dnf install copr-cli`.
4. Create the project, with network on:

   ```sh
   copr-cli create peter-commander --enable-net on \
     --chroot fedora-43-x86_64 --chroot fedora-43-aarch64 \
     --chroot fedora-44-x86_64 --chroot fedora-44-aarch64 \
     --chroot fedora-45-x86_64 --chroot fedora-45-aarch64 \
     --chroot fedora-rawhide-x86_64 --chroot fedora-rawhide-aarch64 \
     --description "Norton Commander-style dual-pane file manager for the terminal" \
     --instructions "dnf copr enable <user>/peter-commander && dnf install peter-commander"
   ```

   Or on the web: New Project, tick the chroots and
   "Enable internet access during builds".

## Each release

After the release tag `vX.Y.Z` is pushed:

1. In `peter-commander.spec`: set `Version`, reset `Release` to 1, add a
   `%changelog` entry on top.
2. Commit and push the spec.
3. Build from the spec (COPR downloads the tarball by itself):

   ```sh
   copr-cli build peter-commander packaging/fedora/peter-commander.spec
   ```

Test locally first, without installing anything:

```sh
spectool -g -C ~/rpmbuild/SOURCES packaging/fedora/peter-commander.spec
rpmbuild -ba packaging/fedora/peter-commander.spec
```

Users then install it with:

```sh
sudo dnf copr enable <user>/peter-commander
sudo dnf install peter-commander
```
