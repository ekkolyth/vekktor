#!/bin/sh
set -eu
umask 077
case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) target=x86_64-unknown-linux-musl ;;
    Darwin-arm64) target=aarch64-apple-darwin ;;
    *) echo 'Use the Windows installer or a supported Linux or macOS host.' >&2; exit 1 ;;
esac
repo=ekkolyth/vekktor
gh auth status --hostname github.com >/dev/null
tag=$(gh release view --repo "$repo" --json tagName --jq .tagName)
bin="${VKTR_HOME:-$HOME/.vktr}/bin"
mkdir -p "$bin"
stage=$(mktemp -d "$bin/.install.XXXXXX")
trap 'rm -rf "$stage"' EXIT
asset=vktr-$target
gh release download "$tag" --repo "$repo" --dir "$stage" --pattern "$asset" --pattern checksums.txt
(
    cd "$stage"
    awk -v asset="$asset" '$2==asset {print $1 "  " asset}' checksums.txt > selected
    test -s selected
    if command -v sha256sum >/dev/null; then sha256sum -c selected; else shasum -a 256 -c selected; fi
)
chmod 700 "$stage/$asset"
"$stage/$asset" install
mv -f "$stage/$asset" "$bin/vktr"
printf 'Installed vktr in %s. Add this directory to PATH.\n' "$bin"
