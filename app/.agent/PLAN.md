# ClipSync — Android plan (Kotlin)

Working name: **ClipSync**. Rename freely; it only shows up in the mDNS service type, URI scheme and package name.

Goal: share files and clipboard with paired devices on the same Wi-Fi. The core stays tiny, and every feature is a **plugin** the user can turn on or off. In phase 2, plugins can also be separate APKs that talk to the app through an open API.

Android is the **client**. It discovers the Mac (the server), connects to it and keeps the connection alive in a foreground service.

---

## 1. Shared protocol v1 (identical in PLAN-mac.md)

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

| Thing       | Choice                                                                                                |
| ----------- | ----------------------------------------------------------------------------------------------------- |
| Language/UI | Kotlin, Jetpack Compose (Material 3)                                                                  |
| SDK         | minSdk 29 (Android 10), target/compile 35                                                             |
| WebSocket   | OkHttp 4.x (`newWebSocket`, `pingInterval(20s)`)                                                      |
| Discovery   | `NsdManager`, plus `WifiManager.MulticastLock` while browsing                                         |
| Crypto      | `javax.crypto` `AES/GCM/NoPadding`, `SecureRandom`                                                    |
| QR scan     | `com.google.android.gms:play-services-code-scanner` (needs no camera permission)                      |
| JSON        | `org.json` (built in, no serialization plugin)                                                        |
| Storage     | DataStore (or SharedPreferences) for settings. Device keys encrypted with an Android Keystore AES key |
| Async       | Kotlin coroutines + `StateFlow`                                                                       |

---

## 3. Project layout

```
android/
  app/src/main/java/dev/clipsync/
    App.kt                    // notification channels, PluginRegistry init
    core/
      Crypto.kt               // seal/open frames
      Frame.kt                // kind 0x01/0x02 encode/decode, Envelope data class
      Identity.kt             // own deviceId/name, Keystore-wrapped peer keys
      Discovery.kt            // NSD browse + resolve queue → Flow<ServerInfo>
      PeerConnection.kt       // OkHttp WS, hello, replay window, backpressure
      PairingClient.kt        // QR → pair_request → store deviceKey
      SyncService.kt          // foreground service (type connectedDevice), owns everything
      SyncState.kt            // StateFlow<List<PeerStatus>> for the UI
    plugin/
      Plugin.kt               // Plugin + PluginHost interfaces (below)
      PluginRegistry.kt       // built-ins + enabled set; computes hello list
      external/               // phase 2: ExternalPluginProxy (AIDL bridge)
    plugins/
      clipboard/ClipboardPlugin.kt
      clipboard/ClipSendActivity.kt   // translucent, reads clipboard on focus
      clipboard/SendClipTile.kt       // Quick Settings tile
      files/FilesPlugin.kt
      files/ShareActivity.kt          // ACTION_SEND / SEND_MULTIPLE target
      files/DownloadsWriter.kt        // MediaStore.Downloads, IS_PENDING
    ui/
      MainActivity.kt         // devices, pair button, plugin toggles
      PairScreen.kt, DevicesScreen.kt, PluginsScreen.kt
```

---

## 4. Plugin system

### Internal API (phase 1: built-in plugins, toggleable)

```kotlin
interface Plugin {
    val id: String                 // "clipboard" == protocol ns
    val version: Int               // protocol major version
    val title: String
    val requiredPermissions: List<String> get() = emptyList()

    fun onAttach(host: PluginHost) {}
    fun onPeerConnected(peer: Peer) {}
    fun onMessage(peer: Peer, type: String, body: JSONObject)
    fun onChunk(peer: Peer, streamId: UUID, seq: Int, data: ByteArray) {}
    fun onPeerDisconnected(peer: Peer) {}
    fun onDetach() {}
}

interface PluginHost {
    val context: Context
    fun peers(): List<Peer>                           // connected peers that have this plugin active
    fun send(peer: Peer, type: String, body: JSONObject)   // ns = this plugin's id
    suspend fun sendChunk(peer: Peer, streamId: UUID, seq: Int, data: ByteArray) // suspends on backpressure
    fun notify(title: String, text: String)
}
```

- `PluginRegistry` holds every built-in plugin. The user's enabled set is saved in settings.
- Only enabled plugins are attached, and only they go into `core.hello`.
- Disabled plugins cost nothing: they aren't attached and their components (tile, share target) are turned off with `PackageManager.setComponentEnabledSetting`. That way a disabled plugin's tile and share entry disappear from the system UI too.
- Routing: `PeerConnection` → `envelope.ns` → `registry.active[ns]?.onMessage(...)`.

### "Install only what you want"

- **Phase 1 (do this now):** plugins are compiled in and toggled on or off at runtime. Each one disables its own Android components. For the user this already feels like installing and uninstalling.
- **Phase 2 (open API):** plugins as **separate APKs**.
  - The host exports a bound service `PluginBridgeService`, protected by the custom permission `dev.clipsync.permission.PLUGIN`, which is granted after the user approves the plugin in the host UI.
  - Each plugin APK declares a service with intent action `dev.clipsync.PLUGIN` and meta-data pointing to `plugin.json` (`id`, `version`, `title`, `ns`).
  - The host finds plugins with `queryIntentServices`. That needs a `<queries>` entry for package visibility on Android 11+.
  - IPC is AIDL: `IPluginHost` (send, sendChunk, peers) and `IPlugin` (onMessage, onPeerConnected...). Large data goes over `ParcelFileDescriptor` pipes, not Binder (Binder caps out around 1 MB).
  - `ExternalPluginProxy` wraps each one as a normal `Plugin`, so the core doesn't care whether a plugin is built in or external.
  - Don't download and load code (DexClassLoader). It's fragile and against Play policy. Separate APKs are the Android-native way.
- Optional later: Gradle product flavors for a "lite" build.

---

## 5. Milestones

Each milestone ends with something you can run.

**M0 — Project setup**

- New Empty Compose project. Package `dev.clipsync`, minSdk 29.
- Add OkHttp, coroutines and code-scanner dependencies.
- ✅ The app launches.

**M1 — Crypto + frames**

- Write `Crypto.kt` and `Frame.kt`.
- Unit test against the test vector in §1: decrypt the given frame and re-encrypt with the fixed nonce.
- ✅ `./gradlew test` passes.

**M2 — Discovery**

- `Discovery.kt` emits resolved servers. Show them in a debug list.
- Before API 34, `NsdManager.resolveService` handles one request at a time, so queue them. On 34+, use `registerServiceInfoCallback`.
- Hold a `MulticastLock` only while browsing.
- ✅ Shows the Mac (or `dns-sd -R test _clipsync._tcp local 9999` run on the Mac).

**M3 — Pairing**

- Code scanner → parse the `clipsync://` URI → `PairingClient` → store the device key in the Keystore.
- Fallback for the emulator: a "paste pair link" text field.
- ✅ The phone appears in the Mac's device list.

**M4 — Connection + foreground service**

- `SyncService`:
  - `foregroundServiceType="connectedDevice"`
  - permissions: `FOREGROUND_SERVICE`, `FOREGROUND_SERVICE_CONNECTED_DEVICE`, `CHANGE_WIFI_MULTICAST_STATE`, `INTERNET`, `ACCESS_NETWORK_STATE`, `ACCESS_WIFI_STATE`, `POST_NOTIFICATIONS`
- `PeerConnection`: hello exchange, replay window, reconnect with backoff (1, 2, 5, 10, 30s).
- Stop discovery once every paired peer is connected. Restart it on disconnect or Wi-Fi change (`ConnectivityManager.NetworkCallback`).
- ✅ The notification shows "Connected to MacBook". Turning Mac Wi-Fi off and on reconnects automatically.

**M5 — Plugin host**

- Write `Plugin`, `PluginHost` and `PluginRegistry`, plus a toggles screen.
- Hello carries the enabled plugins. Renegotiate when a toggle changes.
- ✅ Toggling a plugin changes the hello the Mac logs.

**M6 — Clipboard plugin**

- **Receive:** `setPrimaryClip` (allowed in the background). Store the hash to prevent echo.
- **Send** (Android 10+ blocks background reads, so the user triggers it):
  - **Quick Settings tile** → starts `ClipSendActivity`. On API 34+ that's `startActivityAndCollapse(PendingIntent)`; below 34, the Intent overload.
  - **Notification action** "Send clipboard" → `PendingIntent.getActivity(ClipSendActivity)`.
  - `ClipSendActivity`: translucent theme, no UI. It reads the clipboard in `onWindowFocusChanged(true)`, sends, then calls `finish()`.
  - While the app UI is open, also listen with `addPrimaryClipChangedListener`.
- ✅ Copy on Mac → paste on phone with no taps. Copy on phone → tap the tile → paste on Mac.

**M7 — Files plugin**

- **Send:** `ShareActivity` takes ACTION_SEND / SEND_MULTIPLE for `*/*`.
  - Shared plain text goes to the clipboard plugin instead.
  - Hand the URIs to the service with `FLAG_GRANT_READ_URI_PERMISSION`, and open the streams right away.
  - Chunk at 64 KB. Backpressure: wait while `webSocket.queueSize() > 4 MB`, because OkHttp fails the socket past 16 MB.
- **Receive:** after `files.offer`, auto-accept (setting: ask or auto). Write through `MediaStore.Downloads` with `IS_PENDING=1`, verify the sha256, then set `IS_PENDING=0`. Show a progress notification.
- ✅ Share a 500 MB video from Gallery to the Mac, and drag a file Mac → phone into Downloads.

**M8 — Polish**

- Start on boot (`RECEIVE_BOOT_COMPLETED`; connectedDevice is allowed from boot).
- A "Disable battery optimization" helper screen.
- Unpair, rename device, a Settings screen.
- ✅ Survives a night idle.

**M9 — Phase 2: external plugin API**

- AIDL bridge as described in §4.
- Build one sample plugin APK, e.g. `ping` or `battery`, which sends battery level to the Mac.
- ✅ Installing the sample APK makes it appear in the toggles. Uninstalling removes it.

---

## 6. Gotchas

- **OEM battery killers** (Xiaomi, OnePlus, Realme, Vivo, Samsung) kill foreground services anyway. Link users to dontkillmyapp.com and the app's battery settings.
- **Background clipboard reads** are only possible with focus or as the default keyboard. Don't fight it. The tile and notification are the UX.
- **Android 13+ clipboard toast:** the system shows "copied" when you `setPrimaryClip`. It's unavoidable and fine.
- **Local-network permission:** newer Android versions are adding a local-network access permission. When you bump targetSdk past 35, check the current requirement.
- **NSD flakiness:** some routers block multicast. Add "connect by IP" as a fallback (store the last host/port for each peer and try it first).
- **Keys:** never log keys or clipboard contents. Wrap peer keys with a Keystore key (`KeyGenParameterSpec`, AES/GCM).
