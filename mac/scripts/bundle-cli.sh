#!/bin/sh
# Tauri `beforeBundleCommand`: build the `clipsync` CLI for the target being
# bundled and stage it, signed, at target/cli-bundle/clipsync.
# tauri.conf.json (`bundle.macOS.files`) copies it to Contents/MacOS/clipsync.
#
# Explicit on purpose: tauri-cli up to 2.11 also bundled every workspace
# binary by itself (from target/<triple>/release, so those builds stay too),
# but 2.13 doesn't. Staging makes both behave the same.
set -eu
cd "$(dirname "$0")/.."   # mac/

triple="${TAURI_ENV_TARGET_TRIPLE:-}"
case "$triple" in
  universal-apple-darwin)
    cargo build --release -p clipsync-cli --target aarch64-apple-darwin
    cargo build --release -p clipsync-cli --target x86_64-apple-darwin
    mkdir -p target/universal-apple-darwin/release
    lipo -create -output target/universal-apple-darwin/release/clipsync \
      target/aarch64-apple-darwin/release/clipsync \
      target/x86_64-apple-darwin/release/clipsync
    built=target/universal-apple-darwin/release/clipsync
    ;;
  "")
    cargo build --release -p clipsync-cli
    built=target/release/clipsync
    ;;
  *)
    # Covers both `cargo tauri build` (target/release) and an explicit
    # `--target <triple>` (target/<triple>/release). The CLI is small.
    cargo build --release -p clipsync-cli
    cargo build --release -p clipsync-cli --target "$triple"
    built=target/$triple/release/clipsync
    ;;
esac

mkdir -p target/cli-bundle
cp "$built" target/cli-bundle/clipsync
# Every executable in Contents/MacOS must be signed for the app's signature
# to hold. With a Developer ID (CI), use it plus the hardened runtime.
IDENTITY="${APPLE_SIGNING_IDENTITY:--}"
if [ "$IDENTITY" = "-" ]; then
  codesign --force --sign - target/cli-bundle/clipsync
else
  codesign --force --sign "$IDENTITY" --options runtime --timestamp target/cli-bundle/clipsync
fi
echo "staged target/cli-bundle/clipsync ($(lipo -archs target/cli-bundle/clipsync))"
