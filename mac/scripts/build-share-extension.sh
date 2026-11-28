#!/bin/sh
# Builds the Share extension (share-extension/) into
# target/share-extension/ClipSyncShare.appex: universal, signed with its
# sandbox entitlement. tauri.conf.json copies it into
# ClipSync.app/Contents/PlugIns/. Needs only the Xcode Command Line Tools.
set -eu
cd "$(dirname "$0")/.."   # mac/

SRC=share-extension
WORK=target/share-extension
OUT="$WORK/ClipSyncShare.appex"
VERSION=$(sed -n 's/^  "version": "\(.*\)",$/\1/p' src-tauri/tauri.conf.json)
SDK=$(xcrun --show-sdk-path)

rm -rf "$OUT"
mkdir -p "$OUT/Contents/MacOS" "$OUT/Contents/Resources"
for arch in arm64 x86_64; do
  swiftc -O -swift-version 5 -target "$arch-apple-macos13.0" -sdk "$SDK" \
    -module-name ClipSyncShare -parse-as-library \
    -Xlinker -e -Xlinker _NSExtensionMain \
    -framework Cocoa \
    -o "$WORK/ClipSyncShare-$arch" "$SRC/ShareViewController.swift"
done
lipo -create -output "$OUT/Contents/MacOS/ClipSyncShare" "$WORK/ClipSyncShare-arm64" "$WORK/ClipSyncShare-x86_64"
sed "s/__VERSION__/$VERSION/g" "$SRC/Info.plist" > "$OUT/Contents/Info.plist"
cp src-tauri/icons/icon.icns "$OUT/Contents/Resources/icon.icns"

# Sign it now, with its entitlements: the app's own signature (by Tauri)
# then seals it as a nested component. CI with a Developer ID passes
# APPLE_SIGNING_IDENTITY; hardened runtime is required for notarization.
IDENTITY="${APPLE_SIGNING_IDENTITY:--}"
if [ "$IDENTITY" = "-" ]; then
  codesign --force --sign - --entitlements "$SRC/ClipSyncShare.entitlements" "$OUT"
else
  codesign --force --sign "$IDENTITY" --options runtime --timestamp \
    --entitlements "$SRC/ClipSyncShare.entitlements" "$OUT"
fi
echo "built $OUT ($VERSION)"
