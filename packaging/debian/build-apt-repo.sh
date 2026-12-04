#!/usr/bin/env bash
# Builds a signed APT repository from a directory of .deb files.
#
#   build-apt-repo.sh DEBS_DIR OUT_DIR
#
# OUT_DIR gets the standard layout:
#   pool/main/p/peter-commander/*.deb
#   dists/stable/main/binary-{amd64,arm64}/Packages{,.gz}
#   dists/stable/{Release,InRelease,Release.gpg}
#   peter-commander.gpg (binary public key), peter-commander.asc (armored)
#
# The signing key comes from the environment, never from arguments:
#   APT_GPG_PRIVATE_KEY  armored private key (required)
#   APT_GPG_PASSPHRASE   its passphrase (optional)
#
# Needs apt-ftparchive (package apt-utils) and gpg.
set -euo pipefail

if [ $# -ne 2 ]; then
  echo "usage: $0 DEBS_DIR OUT_DIR" >&2
  exit 2
fi
debs=$1
out=$2

if [ -z "${APT_GPG_PRIVATE_KEY:-}" ]; then
  echo "APT_GPG_PRIVATE_KEY is empty: add the signing key as a repository secret (see packaging/debian/README.md)" >&2
  exit 1
fi

shopt -s nullglob
files=("$debs"/*.deb)
if [ ${#files[@]} -eq 0 ]; then
  echo "no .deb files in $debs" >&2
  exit 1
fi

suite=stable
archs=(amd64 arm64)

rm -rf "$out"
mkdir -p "$out/pool/main/p/peter-commander"
cp "${files[@]}" "$out/pool/main/p/peter-commander/"

cd "$out"
for arch in "${archs[@]}"; do
  dir="dists/$suite/main/binary-$arch"
  mkdir -p "$dir"
  # Run from the repo root so Filename: comes out as pool/...
  apt-ftparchive --arch "$arch" packages pool/main > "$dir/Packages"
  gzip -9nk "$dir/Packages"
done

# Release is written outside dists/ while it is generated, so it does not
# list itself. No Valid-Until: the repo is only rebuilt at releases.
apt-ftparchive \
  -o APT::FTPArchive::Release::Origin=peter-commander \
  -o APT::FTPArchive::Release::Label=peter-commander \
  -o APT::FTPArchive::Release::Suite="$suite" \
  -o APT::FTPArchive::Release::Codename="$suite" \
  -o APT::FTPArchive::Release::Architectures="${archs[*]}" \
  -o APT::FTPArchive::Release::Components=main \
  -o APT::FTPArchive::Release::Description="peter-commander, a Norton Commander-style file manager" \
  release "dists/$suite" > Release.tmp
mv Release.tmp "dists/$suite/Release"

GNUPGHOME=$(mktemp -d)
export GNUPGHOME
trap 'rm -rf "$GNUPGHOME"' EXIT

printf '%s\n' "$APT_GPG_PRIVATE_KEY" | gpg --batch --quiet --import
fpr=$(gpg --batch --with-colons --list-secret-keys | awk -F: '$1 == "fpr" { print $10; exit }')

sign() {
  if [ -n "${APT_GPG_PASSPHRASE:-}" ]; then
    printf '%s' "$APT_GPG_PASSPHRASE" \
      | gpg --batch --yes --pinentry-mode loopback --passphrase-fd 0 \
            --local-user "$fpr" --digest-algo SHA512 "$@"
  else
    gpg --batch --yes --pinentry-mode loopback --local-user "$fpr" --digest-algo SHA512 "$@"
  fi
}
sign --clearsign -o "dists/$suite/InRelease" "dists/$suite/Release"
sign --armor --detach-sign -o "dists/$suite/Release.gpg" "dists/$suite/Release"

gpg --batch --export "$fpr" > peter-commander.gpg
gpg --batch --armor --export "$fpr" > peter-commander.asc

# Check the signatures with the public key alone, as apt will.
gpgv --keyring "$PWD/peter-commander.gpg" "dists/$suite/InRelease"
gpgv --keyring "$PWD/peter-commander.gpg" "dists/$suite/Release.gpg" "dists/$suite/Release"

echo "APT repository built in $out from ${#files[@]} package(s), signed by $fpr"
