#!/bin/sh
# Wraps the built binaries in Vekktor.app and packs that into a .dmg.
#
#   scripts/bundle-macos.sh <release-dir> <version> <output-dir>
#
# <release-dir> holds `vekktor`, `vktr` and `vekktord`. All three go in the
# bundle: the app runs the `vktr` and `vekktord` beside it, so a local runner
# needs nothing else installed.
#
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

stage=$(mktemp -d)
cleanup() {
    if [ -e "$stage/build.keychain-db" ]; then security delete-keychain "$stage/build.keychain-db"; fi
    rm -rf "$stage"
}
trap cleanup EXIT
if [ -n "${APPLE_P12:-}" ]; then
    keychain="$stage/build.keychain-db"
    password=$(openssl rand -hex 32)
    security create-keychain -p "$password" "$keychain"
    security unlock-keychain -p "$password" "$keychain"
    printf %s "$APPLE_P12" | base64 -D > "$stage/developer.p12"
    security import "$stage/developer.p12" -k "$keychain" -P "$APPLE_P12_PASSWORD" -T /usr/bin/codesign
    security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain"
    for file in "$app"/Contents/MacOS/* "$app"; do
        codesign --keychain "$keychain" --force --timestamp --options runtime --sign "$APPLE_IDENTITY" "$file"
    done
    codesign --verify --deep --strict "$app"
else
    codesign --force --deep --sign - "$app"
fi

# The dmg holds the app beside a link to /Applications, so installing is a drag.
mkdir "$stage/image"
cp -R "$app" "$stage/image/"
ln -s /Applications "$stage/image/Applications"
hdiutil create -quiet -volname "Vekktor" -srcfolder "$stage/image" -ov -format UDZO "$dmg"

if [ -n "${APPLE_P12:-}" ]; then
    codesign --keychain "$keychain" --timestamp --sign "$APPLE_IDENTITY" "$dmg"
    xcrun notarytool submit "$dmg" --apple-id "$APPLE_ACCOUNT" --team-id "$APPLE_TEAM" --password "$APPLE_APP_PASSWORD" --wait
    xcrun stapler staple "$dmg"
    xcrun stapler validate "$dmg"
fi
echo "$dmg"
