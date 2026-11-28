# ClipSync for Mac

A menu-bar app that shares your clipboard and files with paired phones on the same Wi-Fi. The Mac is the server: it advertises over Bonjour, accepts encrypted WebSocket connections, and handles pairing. The Android app lives in `../app`.

- **Plan:** `.agent/PLAN.md`.
- **Wire contract:** [`PROTOCOL-NOTES.md`](PROTOCOL-NOTES.md). It was agreed with the Android side, so change it only together with them.

## Run

```sh
cd src-tauri
cargo tauri dev                    # tray app, logs to the terminal
cargo tauri build                  # → target/release/bundle/macos/ClipSync.app (+ .dmg), ad-hoc signed
```

Test the Local Network permission and the firewall prompt from the built `.app`, not from `tauri dev` (see PLAN.md §6).

Dev tips:

- `CLIPSYNC_HOME=/tmp/cs` uses a scratch config dir instead of `~/Library/Application Support/ClipSync`.
- `CLIPSYNC_DEV_KEYSTORE=1` keeps keys in a 0600 file instead of the Keychain. Unsigned rebuilds change the code signature, and the Keychain re-prompts on every one. Dev only.
- Logs go to `~/Library/Logs/ClipSync.log` when the app runs without a terminal.

## Test

```sh
cd src-tauri
cargo test --no-default-features --features clipboard,files      # 33 tests, no Tauri needed
cargo test --release --no-default-features --features clipboard,files \
  --test e2e -- --ignored --nocapture throughput                  # transfer benchmark
```

`tests/e2e.rs` plays the phone over real WebSockets. It covers:

- pairing, and the 4400 / 4401 / 4403 close codes
- hello negotiation and renegotiation, and replay/clock-skew rejection
- clipboard both ways, with no echo and concealed copies skipped
- files both ways: queueing, checksum failure, and path-traversal names

The benchmark measures **~1.2 GB/s each way** on loopback, including crypto. Wi-Fi is always the bottleneck.

### Headless server (for testing the Android app)

The real core with no UI. Pairing is auto-accepted, and the QR prints in the terminal.

```sh
cargo build --release -p clipsync --example headless --no-default-features --features clipboard,files
CLIPSYNC_HOME=/tmp/clipsync-test CLIPSYNC_DEV_KEYSTORE=1 \
  ./target/release/examples/headless --pair --host 10.0.2.2 --port 47800 --downloads /tmp/clipsync-test/downloads
```

`--host 10.0.2.2` makes the QR point the Android emulator at this Mac.

## CLI

The CLI ships inside the app at `ClipSync.app/Contents/MacOS/clipsync`. The app binary itself is `clipsync-app`; the two must never share a name, or they overwrite each other in `target/`.

```sh
ln -s /Applications/ClipSync.app/Contents/MacOS/clipsync ~/.local/bin/clipsync   # or: cargo build --release -p clipsync-cli
clipsync status | devices | pair
clipsync send ./build.apk --to pixel
echo hi | clipsync clip
clipsync plugins disable clipboard
clipsync call plugin.command '{"id":"notify","cmd":"status"}'
```

It talks newline-delimited JSON-RPC to `~/Library/Application Support/ClipSync/api.sock` (mode 0600). See `src-tauri/src/api/mod.rs` for the method list.

## Layout

```
src-tauri/src/
  core/       crypto (ring AES-GCM), frame, identity (config + Keychain), discovery (mdns-sd),
              pairing, peer, server (WS I/O + dispatcher), power (App Nap / transfer assertion)
  plugin/     Plugin + PluginHost traits, Registry, external.rs (subprocess plugins, JSON-RPC over stdio)
  plugins/    clipboard (NSPasteboard watcher), files (pipelined, sha256-verified), fastlane (direct Wi-Fi Direct link)
  api/        local Unix-socket API
  app/        Tauri shell: tray, windows, dialogs, notifications (Cargo feature `app`)
src/          the windows: pair, devices, plugins & settings, drop zone (plain HTML/JS, no build step)
cli/          `clipsync` CLI
share-extension/  Share menu extension (Swift; built by scripts/build-share-extension.sh)
plugins-examples/notify/   sample external plugin in TypeScript (run by Node ≥ 22.6, no build)
```

`core`, `plugin`, `plugins` and `api` don't depend on Tauri. A lite build can drop plugins with Cargo features: `--no-default-features --features app,files`.

## Plugins

Built-ins can be toggled in **Plugins & Settings**. Disabling one stops its threads.

To add an external plugin, drop a folder containing a `plugin.json` into `~/Library/Application Support/ClipSync/plugins/`. It appears in the toggles without a rebuild. The protocol is described in `src-tauri/src/plugin/external.rs`, and `plugins-examples/notify/clipsync.ts` is a small SDK to copy from.

```sh
cp -R plugins-examples/notify ~/Library/Application\ Support/ClipSync/plugins/
clipsync plugins enable notify
```

## Speed and power

- **Speed:**
  - `ring` AES-GCM, which uses the ARMv8 AES instructions. RustCrypto's `aes-gcm` needs `--cfg` flags for that and ran at only 63 MB/s.
  - A three-stage pipeline: reader thread (1 MB reads + SHA-256) → sealing → batched socket writes.
  - Bounded queues for backpressure.
  - With both devices on Wi-Fi, every byte crosses the air twice. Put the Mac on Ethernet, or join the phone's hotspot, for a single hop. That's how a LAN transfer beats AirDrop.
  - **Fast transfer** (`plugins/fastlane.rs`, on by default, under Files in Settings): for files ≥ 100 MB, the Mac joins a temporary Wi-Fi Direct network from the phone (5 GHz preferred) for a direct link, then goes back to its usual Wi-Fi. Its internet pauses meanwhile. `cargo run --example wifi_probe --no-default-features --features clipboard,files` shows what the Mac can see (read-only).
- **Power:**
  - Idle measured at **0 wakeups and 0.0% CPU**.
  - The clipboard poll runs only while a clipboard peer is connected.
  - Pings are every 60 s.
  - App Nap is allowed, except during transfers, when an activity assertion keeps them at full speed and stops idle sleep.

## Signing

`signingIdentity: "-"` (ad-hoc) is fine for personal use, and keeps firewall and Local Network approvals more stable across rebuilds. To distribute, set a Developer ID in `tauri.conf.json` and the `APPLE_*` notarization variables.
