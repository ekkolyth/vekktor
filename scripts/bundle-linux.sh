#!/bin/sh
set -eu
release=$1
version=$2
out=$3
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/DEBIAN" "$stage/usr/lib/vekktor" "$stage/usr/bin" "$stage/usr/share/applications" "$out"
for bin in vekktor vktr vekktord; do
    install -m755 "$release/$bin" "$stage/usr/lib/vekktor/$bin"
done
ln -s ../lib/vekktor/vekktor "$stage/usr/bin/vekktor"
cat > "$stage/usr/share/applications/vekktor.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Vekktor
Exec=/usr/bin/vekktor
Categories=Development;
Terminal=false
DESKTOP
cat > "$stage/DEBIAN/control" <<CONTROL
Package: vekktor
Version: $version
Architecture: amd64
Maintainer: Ekkolyth <ekkolyth@users.noreply.github.com>
Depends: bubblewrap, git, libasound2t64, libfontconfig1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libvulkan1, libssl3t64, libxcb1, libx11-6
Description: Vekktor desktop with local runner
CONTROL
dpkg-deb --root-owner-group -Zgzip -z2 --build "$stage" "$out/Vekktor-$version-amd64.deb"
