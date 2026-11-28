# ClipSync — Mac plan (Tauri 2 + Rust)

Working name: **ClipSync**. Rename freely; it only shows up in the mDNS service type, URI scheme and bundle id.

Goal: a tiny menu-bar app that shares files and clipboard with paired devices on the same Wi-Fi. The core stays small, and every feature is a **plugin** the user can turn on or off. In phase 2, plugins can be external programs, in any language, that talk to the app through an open local API.

The Mac is the **server**. It advertises over Bonjour, accepts WebSocket connections and handles pairing.

---

## 1. Shared protocol v1 (identical in PLAN-android.md)

### Discovery

- The Mac advertises `_clipsync._tcp.local.`.
- TXT records: `id=<serverDeviceId>`, `n=<display name>`, `v=1`.
- Android browses with `NsdManager` and connects only to servers whose `id` it has paired with.

### Transport

- WebSocket at `ws://<host>:<port>/v1?device=<clientDeviceId>`.
- The server looks up that device's key and closes with code 4401 if the device is unknown.
- While pairing, use `ws://<host>:<port>/v1?pair=1`.
- Every WS message is **binary** and **encrypted**:

```
frame     = nonce(12 bytes, random) || AES-256-GCM(plaintext) || tag(16)
plaintext = kind(1 byte) || payload
  kind 0x01 → payload = UTF-8 JSON envelope
  kind 0x02 → payload = streamId(16 bytes, UUID) || seq(u32 big-endian) || data
```

- Keepalive: WebSocket ping every 20s. Drop the connection after 2 missed pongs.
- If a frame fails to decrypt, close with code 4403.

### Envelope (kind 0x01)

```json
{
  "id": "<uuid>",
  "ns": "clipboard",
  "type": "text",
  "ts": 1700000000000,
  "body": {}
}
```

- `ns` is the plugin id. `core` is reserved.
- Drop the message if `ts` is more than ±120s off.
- Remember the last ~256 `id`s to reject replays.
- Unknown `ns` or `type`: ignore it, or reply `core.error`.

### Pairing

1. The Mac generates a one-time **pairing key** (32 random bytes, valid for 2 minutes) and shows a QR code:
   `clipsync://pair?v=1&id=<serverId>&n=<name>&k=<base64url(pairingKey)>`
2. Android scans it and connects with `?pair=1`. It sends `core.pair_request {deviceId, name, platform}`, encrypted with the pairing key.
3. The Mac asks the user to confirm, then replies with `core.pair_ok {deviceKey: base64url(32 random bytes)}`, still encrypted with the pairing key.
4. Both sides store `{peerId → deviceKey}`. The pairing key is thrown away. From now on, connect with `?device=`.
5. Unpairing: either side deletes the key. Optionally send `core.unpair` first.

### Handshake (right after connecting)

Both sides send:

```json
{
  "ns": "core",
  "type": "hello",
  "body": {
    "deviceId": "…",
    "name": "Pixel 8",
    "platform": "android",
    "protocol": 1,
    "plugins": [
      { "id": "clipboard", "v": 1 },
      { "id": "files", "v": 1 }
    ]
  }
}
```

- **Active plugins = the intersection** of both lists (same id, same major `v`). Messages for inactive plugins are dropped.
- If a plugin is toggled on or off at runtime, re-send `core.hello` (a renegotiation).

### Core messages

`core.hello`, `core.pair_request`, `core.pair_ok`, `core.unpair`, `core.error {code, message}`

### Plugin: `clipboard` v1

- `clipboard.text { "text": "…", "hash": "<sha256 hex>" }`
- When a receiver applies incoming text, it stores the hash. If its own clipboard watcher then sees that hash, it ignores it. This prevents echo loops.
- Max 1 MB of text. Text only in v1; images are planned for v2.

### Plugin: `files` v1

1. Sender: `files.offer { streamId, name, size, mime }`
2. Receiver: `files.accept { streamId }` or `files.reject { streamId, reason }`
3. Sender streams kind-0x02 chunks: 64 KB of data each, `seq` starting at 0.
4. Sender: `files.done { streamId, sha256 }`. The receiver verifies the hash, then finalizes the file.
5. Either side can send `files.cancel { streamId }`.
6. One active stream per direction per connection in v1, so transfers are queued.

### Test vector (check your crypto against this first)

```
key       = 000102…1f          (bytes 0x00..0x1f)
nonce     = 000102030405060708090a0b
plaintext = 01 + {"id":"m1","ns":"core","type":"ping","ts":1700000000000,"body":{}}
frame hex = 000102030405060708090a0b4679f472a1c7f839e070b5a793870b4fb9f4e45b821e7d501a139cf5784b3a907179c09b8ded30ec078645dcbfb71808de6950bd6ae693ea13b548767c9ad7d48b41bb0a85a6f48b1867c0e195b3a94dbfd63b
(95 bytes)
```

---

## 2. Stack

| Thing            | Choice                                                                                                     |
| ---------------- | ---------------------------------------------------------------------------------------------------------- |
| Shell            | Tauri 2: `tray-icon` feature, no Dock icon (`ActivationPolicy::Accessory`)                                 |
| Runtime          | `tokio`                                                                                                    |
| WebSocket server | `tokio-tungstenite` (or `axum` with `ws` if you want HTTP routes later)                                    |
| Discovery        | `mdns-sd` (advertise `_clipsync._tcp`)                                                                     |
| Crypto           | `aes-gcm`, `rand`, `sha2`, `base64` (URL-safe, no padding)                                                 |
| Clipboard        | `objc2-app-kit` `NSPasteboard` (`changeCount` + `stringForType`); `arboard` is fine for writing            |
| QR               | `qrcode` crate → SVG string → shown in the pairing window                                                  |
| Storage          | `keyring` crate (macOS Keychain) for device keys; JSON config in `~/Library/Application Support/ClipSync/` |
| Autostart        | `tauri-plugin-autostart`                                                                                   |
| Notifications    | `tauri-plugin-notification`                                                                                |
| Logging          | `tracing` + `tracing-subscriber` (never log keys or clipboard text)                                        |
| UI               | Plain HTML/TS, Vite optional: tray menu + 3 small windows (Pair, Devices, Plugins)                         |

---

## 3. Project layout

```
mac/
  src-tauri/
    Cargo.toml                // [features] default = ["clipboard","files"]
    tauri.conf.json           // windows hidden by default, tray only
    Info.plist                // NSLocalNetworkUsageDescription, NSBonjourServices
    src/
      main.rs                 // tauri builder, tray menu, spawn core
      core/
        mod.rs                // Core { peers, registry, server }
        crypto.rs             // seal/open frames
        frame.rs              // kind 0x01/0x02, Envelope (serde)
        identity.rs           // own deviceId/name, Keychain peer keys
        discovery.rs          // mdns-sd ServiceDaemon register
        server.rs             // WS listener, /v1?device= | ?pair=1, per-connection task
        pairing.rs            // one-time key, QR URI, confirm prompt, issue deviceKey
        peer.rs               // Peer handle: send(), send_chunk(), replay window
      plugin/
        mod.rs                // Plugin trait, PluginHost, Registry
        external.rs           // phase 2: subprocess plugins over stdio JSON-RPC
      plugins/
        clipboard.rs          // changeCount watcher + apply
        files.rs              // offer/accept/stream; save to ~/Downloads
      api/
        mod.rs                // phase 2: local control socket + CLI
  src/                        // UI
    pair.html, devices.html, plugins.html, main.ts
  cli/                        // phase 2: `clipsync` CLI talking to the api socket
```

---

## 4. Plugin system

### Internal API (phase 1: built-in plugins, toggleable)

```rust
#[async_trait]
pub trait Plugin: Send + Sync {
    fn id(&self) -> &'static str;          // == protocol ns
    fn version(&self) -> u32;              // protocol major
    fn title(&self) -> &'static str;

    async fn on_attach(&self, host: Arc<dyn PluginHost>) {}
    async fn on_peer_connected(&self, peer: &PeerRef) {}
    async fn on_message(&self, peer: &PeerRef, ty: &str, body: serde_json::Value);
    async fn on_chunk(&self, peer: &PeerRef, stream: Uuid, seq: u32, data: Bytes) {}
    async fn on_peer_disconnected(&self, peer: &PeerRef) {}
    async fn on_detach(&self) {}
}

#[async_trait]
pub trait PluginHost: Send + Sync {
    fn peers(&self, plugin_id: &str) -> Vec<PeerRef>;           // peers where plugin is active
    async fn send(&self, peer: &PeerRef, ns: &str, ty: &str, body: serde_json::Value) -> Result<()>;
    async fn send_chunk(&self, peer: &PeerRef, stream: Uuid, seq: u32, data: Bytes) -> Result<()>; // awaits backpressure
    fn notify(&self, title: &str, body: &str);
}
```

- `Registry` holds the plugins compiled into this build. The enabled set is saved in config.
- Only enabled plugins are attached, and only they go into `core.hello`.
- Toggling a plugin → `on_detach`/`on_attach` → renegotiate hello with every peer. A disabled plugin's watcher tasks are stopped, so it costs no CPU.
- Routing: `server.rs` decodes the frame → `envelope.ns` → `registry.active(ns)?.on_message(..)`.
- **Cargo features** (`clipboard`, `files`, ...) let you build a lite binary that leaves plugins out entirely.

### "Install only what you want"

- **Phase 1 (do this now):** built-in plugins with runtime toggles, plus Cargo features.
- **Phase 2 (open API): external plugins as subprocesses**, LSP-style, so they can be written in any language. That includes TypeScript/Node, which you know well.
  - Install location: `~/Library/Application Support/ClipSync/plugins/<id>/plugin.json`
    ```json
    {
      "id": "battery",
      "version": 1,
      "title": "Battery",
      "exec": "./battery",
      "args": []
    }
    ```
  - The host spawns `exec` and talks newline-delimited JSON-RPC 2.0 over stdin/stdout:
    - host → plugin: `attach`, `peerConnected`, `message {peer, type, body}`, `chunk {peer, stream, seq, data(base64)}`, `detach`
    - plugin → host: `send {peer, type, body}`, `sendChunk {...}`, `notify {...}`, `peers`
    - Large files: pass a file path instead of chunks over stdio.
  - `ExternalPlugin` implements `Plugin` by proxying to the subprocess. The core can't tell it apart from a built-in.
  - Crash isolation: if the process dies, it's marked inactive and restarted with backoff.
  - Not Rust dylibs: no stable ABI, crashes take down the host, and they're painful to build. Use WASM (`extism`) only if you later need sandboxed third-party plugins.
- **Open local API + CLI** (fits a Neovim/tmux workflow):
  - Unix socket `~/Library/Application Support/ClipSync/api.sock` (mode 0600), JSON-RPC.
  - Methods: `devices.list`, `files.send {peer?, path}`, `clipboard.send {text}`, `plugins.list`, `plugins.enable/disable`.
  - The `clipsync` CLI is a thin client: `clipsync send ./build.apk`, `echo hi | clipsync clip`.

---

## 5. Milestones

Each milestone ends with something you can run. Build the Mac side first, since it's the server.

**M0 — Project setup**

- `npm create tauri-app@latest`, vanilla TS template.
- Tray icon with a Quit item, no Dock icon, windows hidden by default.
- ✅ A menu-bar icon appears, and idle CPU is about 0%.

**M1 — Crypto + frames**

- Write `crypto.rs` and `frame.rs`.
- `cargo test` against the test vector in §1.
- ✅ Tests pass.

**M2 — Discovery + WS server**

- Bind `0.0.0.0:0` (a random port) and advertise that port with TXT `id`, `n` and `v`.
- Add to `Info.plist`:
  - `NSLocalNetworkUsageDescription`
  - `NSBonjourServices = ["_clipsync._tcp"]`
    macOS 15+ prompts for local network access, and without these keys the prompt fails silently.
- ✅ `dns-sd -B _clipsync._tcp` lists it. A raw WS connect to an unknown device gets close code 4401.

**M3 — Pairing**

- Tray → "Pair new device" → window with the QR code (`clipsync://pair?...`) and a 2-minute countdown.
- On `pair_request`, show a confirm dialog with the device name, then issue the `deviceKey` and save it to the Keychain.
- ✅ The phone scans, you confirm, and it shows under Devices.

**M4 — Connection lifecycle**

- Per-connection task: hello exchange, replay window, ping every 20s.
- Peer state goes to the UI through Tauri events. The tray tooltip shows "2 devices connected".
- ✅ The phone reconnects after you toggle its Wi-Fi.

**M5 — Plugin host**

- Write the `Plugin` and `PluginHost` traits and the `Registry`, plus a Plugins window with toggles.
- ✅ Toggling a plugin changes the hello the phone logs.

**M6 — Clipboard plugin**

- Watcher: a tokio interval every 500ms reads `NSPasteboard.generalPasteboard.changeCount`. Read the text only when the count changes, then send `clipboard.text` to every active peer.
  - Do pasteboard calls on the main thread, or a dedicated thread with an autorelease pool.
- Skip sensitive copies: when the pasteboard contains `org.nspasteboard.ConcealedType` or `org.nspasteboard.TransientType`, which password managers set.
- Apply incoming text: write it, store the hash, and ignore it when the watcher sees that hash (prevents echo).
- With multiple phones, the Mac relays a clip from phone A to the other phones.
- Newer macOS versions add pasteboard privacy controls (`NSPasteboard.accessBehavior`, macOS 15.4+). Check the behavior, and if reading is denied, show a hint in the tray.
- ✅ Copy on Mac → instantly on the phone. Tap the tile on the phone → on the Mac.

**M7 — Files plugin**

- **Receive:** `files.offer` → auto-accept (setting: ask or auto). Write to `~/Downloads/<name>.part`, verify the sha256 on `files.done`, rename, notify. Clicking the notification reveals the file in Finder.
- **Send:** tray → "Send file..." (file dialog), plus drag and drop onto a small drop window. Stream 64 KB chunks with bounded-channel backpressure.
- ✅ A 500 MB file goes both ways with progress shown.

**M8 — Polish**

- Autostart at login. Device rename and unpair. "Connect by IP" fallback.
- Code-sign: ad-hoc (`codesign -s -`) for personal use; Developer ID + notarization to distribute.
- ✅ Survives sleep/wake: re-advertise and reconnect after wake.

**M9 — Phase 2: open API**

- `api.sock` and the `clipsync` CLI.
- External plugin loader (stdio JSON-RPC).
- One sample plugin written in TypeScript/Node, e.g. `notify`, which shows the phone's notifications on the Mac.
- ✅ Dropping a folder into `plugins/` makes it appear in the toggles without rebuilding the app.

---

## 6. Gotchas

- **Local Network permission** (macOS 15+): Bonjour or LAN traffic without the plist keys fails silently. Test from a signed build, not only `tauri dev`.
- **Firewall:** the first incoming connection triggers the "accept incoming connections" prompt. Ad-hoc signing keeps the approval stable across rebuilds better than unsigned builds do.
- **No pasteboard change event:** polling `changeCount` is the standard approach and essentially free. Use a timer with leeway; don't tighten the interval below ~250ms.
- **Sleep/wake:** mdns-sd may need to re-register after wake or a network change. Listen for wake via `NSWorkspace.didWakeNotification`, or just re-register on interface change.
- **Main thread:** AppKit (pasteboard, notifications) must run on the main thread. Use `app.run_on_main_thread` or a dedicated thread.
- **Keys:** keep everything in the Keychain, never in the JSON config. Never log clipboard contents.
