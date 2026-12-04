# APT repository

`.github/workflows/apt-repo.yml` publishes a signed APT repository on GitHub
Pages: https://piotrsrodka.github.io/peter-commander/apt/

It runs after the "Release Assets" workflow (which builds the `.deb` files)
and by hand. Each run downloads the `.deb` files of every published release,
builds the repository with `build-apt-repo.sh` and deploys it. Nothing is
committed to git; the site is replaced as a whole on each deploy.

## One-time setup

1. Create a dedicated signing key in a throwaway keyring (Ed25519, sign only,
   no passphrase, no expiry):

   ```sh
   export GNUPGHOME=$(mktemp -d)
   gpg --batch --passphrase '' --quick-gen-key "peter-commander APT repository" ed25519 sign never
   gpg --armor --export-secret-keys "peter-commander APT repository" > "$GNUPGHOME/apt-signing-key.asc"
   ```

   Everything stays in `$GNUPGHOME` (under `/tmp`), not in the working tree.

   With a passphrase instead: replace `--passphrase ''` with
   `--pinentry-mode loopback --passphrase 'PASSPHRASE'`, add the same two
   options to the export, and store the passphrase as the secret
   `APT_GPG_PASSPHRASE` (`gh secret set APT_GPG_PASSPHRASE`).

   With an expiry (e.g. `3y` instead of `never`): before it expires, extend it
   (`gpg --quick-set-expire FINGERPRINT 3y`, which needs the backup from
   step 5; without it, see "Changing the key"), update the secret and re-run
   the workflow; users must then download the key again (the `curl` line), or
   `apt update` fails once the old copy expires.

2. Add the private key as a repository secret:

   ```sh
   gh secret set APT_GPG_PRIVATE_KEY -R piotrsrodka/peter-commander < "$GNUPGHOME/apt-signing-key.asc"
   ```

3. Set the Pages source to GitHub Actions: Settings → Pages → Build and
   deployment → Source: **GitHub Actions**. Or:

   ```sh
   gh api -X POST repos/piotrsrodka/peter-commander/pages -f build_type=workflow
   ```

4. Push `apt-repo.yml` to master, then run it once (for v0.14.0):

   ```sh
   gh workflow run apt-repo.yml
   gh run watch
   ```

   Check: `curl -fsSI https://piotrsrodka.github.io/peter-commander/apt/dists/stable/InRelease`

5. Delete the local copy of the private key. The secret cannot be read back,
   so without a backup (e.g. `apt-signing-key.asc` in a password manager) the
   key can only be replaced, not extended:

   ```sh
   rm -rf "$GNUPGHOME"; unset GNUPGHOME
   ```

6. Uncomment the APT instructions in `README.md` and `docs/install.md`.

## Each release

Nothing: publishing a release runs "Release Assets", and when it finishes,
this workflow rebuilds the repository with the new `.deb` files.

## Test locally

```sh
export APT_GPG_PRIVATE_KEY="$(cat "$GNUPGHOME/apt-signing-key.asc")"   # a test key
packaging/debian/build-apt-repo.sh DIR_WITH_DEBS /tmp/site/apt
cd /tmp/site && python3 -m http.server 8765
```

Then in a `debian:12` container (`podman run --network host`), follow the
install steps with `http://127.0.0.1:8765` in place of
`https://piotrsrodka.github.io/peter-commander`.

## Changing the key

Generate a new one (step 1), replace the secret, run the workflow. Users who
added the repository must download the key again (the `curl` line from the
install steps); until then `apt update` reports `NO_PUBKEY`.
