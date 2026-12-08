#!/bin/sh
# Wraps the built binaries in Vekktor.app and packs that into a .dmg.
#
#   scripts/bundle-macos.sh <release-dir> <version> <output-dir>
#
# <release-dir> holds `vekktor`, `vktr` and `vekktord`. All three go in the
# bundle: the app runs the `vktr` and `vekktord` beside it, so a local runner
# needs nothing else installed.
#
# The bundle is ad-hoc signed: enough for Apple Silicon to run it, not enough
# for Gatekeeper on a Mac that downloaded it. Developer ID signing and
# notarization are not done here.
set -eu

release=$1
version=$2
out=$3

app="$out/Vekktor.app"
dmg="$out/Vekktor-$version-aarch64.dmg"

rm -rf "$app" "$dmg"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
for program in vekktor vktr vekktord; do
    cp "$release/$program" "$app/Contents/MacOS/$program"
    chmod 755 "$app/Contents/MacOS/$program"
done

cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>Vekktor</string>
    <key>CFBundleDisplayName</key>
    <string>Vekktor</string>
    <key>CFBundleIdentifier</key>
    <string>com.ekkolyth.vekktor</string>
    <key>CFBundleExecutable</key>
    <string>vekktor</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.developer-tools</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key>
    <true/>
</dict>
</plist>
PLIST

codesign --force --deep --sign - "$app"

# The dmg holds the app beside a link to /Applications, so installing is a drag.
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
hdiutil create -quiet -volname "Vekktor" -srcfolder "$stage" -ov -format UDZO "$dmg"

echo "$dmg"
