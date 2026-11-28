#!/bin/sh
# Tauri `beforeBundleCommand`: build the `clipsync` CLI for the target being
# bundled, at the path the bundler copies it from. Tauri bundles every binary
# in the workspace, but it only compiles the app binary itself; without this
# the bundle step fails on a clean checkout and on universal builds.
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
    ;;
  "")
    cargo build --release -p clipsync-cli
    ;;
  *)
    # Covers both `cargo tauri build` (target/release) and an explicit
    # `--target <triple>` (target/<triple>/release). The CLI is small.
    cargo build --release -p clipsync-cli
    cargo build --release -p clipsync-cli --target "$triple"
    ;;
esac
