# ClipSync protocol v1: implementation notes (Mac ↔ Android)

These pin down the details that PLAN.md §1 leaves open. Both implementations must follow them. When anything changes, update this file and tell the other side.

Status: **agreed** by Mac and Android on 2026-11-28.

Identifiers use the user's domain:
- Mac bundle id and Android applicationId: `in.thecodingant.clipsync`. Android debug builds use `….debug`.
- The Mac Keychain service is also `in.thecodingant.clipsync`.
- Phase-2 Android names: `in.thecodingant.clipsync.permission.PLUGIN` and action `in.thecodingant.clipsync.PLUGIN`.
- Privacy policy: https://thecodingant.in/clipsync/privacy

These stay the same on the wire: `_clipsync._tcp`, `clipsync://pair`, and the `ns` names.

## Transport

| Situation                                                                 | Mac behaviour                                                                    |
| ------------------------------------------------------------------------- | -------------------------------------------------------------------------------- |
| Path is not `/v1`, or the query is neither `device=<id>` nor `pair=1`     | close **4400**                                                                   |
| Unknown device id; `?pair=1` with no pairing window open; pairing declined | close **4401**                                                                   |
| A frame fails to decrypt                                                  | close **4403**                                                                   |
| After `pair_ok`, after unpair, or replaced by a newer connection          | close **1000**. If the same device id connects twice, the latest connection wins |

- Every frame is binary. Text frames are ignored. The max WS message size is 8 MB.
- Keepalive: a ping every **60 s**, and the connection drops after 2 missed pongs, so a dead link is detected in about 2–3 min. Both sides auto-pong. This was changed from PLAN.md's 20 s for battery life.
- An envelope with `ts` (ms since the epoch) more than ±120 s off is dropped silently.
- The last 256 envelope `id`s are remembered per connection, and replays are dropped.

## Pairing

- QR: `clipsync://pair?v=1&id=<serverId>&n=<name>&k=<key>[&h=<host>&p=<port>][&h6=<ipv6>]`.
  - `h`/`p` are optional. When present, the phone connects directly and skips mDNS, which helps the emulator and networks that block multicast.
  - The Mac includes `h` = its primary LAN IPv4 (or an override such as `10.0.2.2`) and `p` = its port.
  - `h6` (optional, added 2026-12-09): the Mac's IPv6 link-local address on Wi-Fi/Ethernet, **without** a zone (`fe80::141f:e0e8:48fe:ffd9`), on the same port `p`. See "IPv6 fallback" under Discovery.
  - Values are RFC 3986 percent-encoded: a space is `%20`, never `+`.
  - `k` is base64url with **no padding** (32 bytes).
- The window is 2 min. The pairing key is single-use: it is consumed on success or decline, but not on a failed decrypt.
- The first binary frame on `?pair=1` must be `core.pair_request {deviceId, name, platform}`, sealed with the pairing key, and must arrive within 30 s.
  - `deviceId` is at most 128 chars. `name` is truncated to 64.
- The user confirms on the Mac, with a timeout of 90 s.
  - Declined: the Mac sends `core.error {code:"declined", message}`, then closes 4401.
  - Accepted: the Mac sends `core.pair_ok {deviceKey}` (base64url, no padding, 32 bytes), then closes 1000.
- After `pair_ok`, the phone reconnects with `?device=<deviceId>`. The pairing socket never becomes a session.

## Hello

- Both sides send `core.hello` immediately on connect, without waiting for the other side's.
- Body: `{deviceId, name, platform, protocol: 1, plugins: [{id, v}]}`. `platform` is `"macos"` or `"android"`.
- Until a peer's hello arrives, its plugin messages are dropped.
- Hello validation, on both sides:
  - `deviceId` must equal the paired peer's id, otherwise close **4403**.
  - `protocol` must be 1, otherwise close **4400**.
- Active plugins are those with the same `id` **and** the same `v`.
- When a plugin is toggled, re-send hello. On receiving a hello, recompute the active set.
- `core.unpair {}`: the sender then closes 1000. The receiver deletes the key and closes 1000.
- Unknown `core.*` types: the Mac ignores them. Android replies `core.error {code:"unknown_type"}`, which the Mac logs and ignores. Both ignore `core.ping` silently.
- Replay window: per connection on the Mac. Android keeps it per peer, across reconnects. That is stricter, and compatible with UUID ids.

## clipboard v1

- `hash` is the lowercase hex SHA-256 of the UTF-8 bytes. The receiver recomputes it.
- The max size is 1 MB, counted in UTF-8 bytes.
- Echo rule: remember the last hash applied or sent. Never re-apply it, and never re-send it.
- The Mac relays text from phone A to every other peer, never back to A.
- Concealed or transient copies (from password managers) are never sent.

## files v1

- `streamId` in JSON is a canonical lowercase hyphenated UUID string.
- In kind-0x02 frames, the stream id is the 16 raw bytes in RFC 4122 order (Java: msb big-endian, then lsb big-endian).
- `seq` is a u32 big-endian. It starts at 0 and goes up by 1 per chunk. The order is **strict**: a gap means the receiver sends `files.cancel`.
- `offer {streamId, name, size, mime}`. `size` (u64) is required. The receiver sanitizes `name`.
- Chunks: senders use 64 KB of data. Receivers accept any size up to the message limit.
- `done {streamId, sha256}` carries lowercase hex.
  - If verification fails, the receiver sends `files.cancel {streamId, reason: "checksum mismatch"}` and deletes the partial file.
- `reject` / `cancel` bodies carry an optional `reason`: `"busy" | "declined" | "missing size" | "invalid size" | "timed out" | "cannot write file" | "checksum mismatch" | …`.
- In ask-mode, both sides time out after 120 s. Android rejects with `"timed out"`.
- A second concurrent offer from the same peer is rejected with `"busy"`.
- The sender waits up to 120 s for `accept` or `reject`. Each direction has one stream per connection; later sends queue.

### files v1 additions: folders and batches (app 0.2.0, 2026-11-29)

Additive and optional, so `files` stays `v: 1`. An older receiver ignores the new fields: it asks once per file and saves every file flat in its download folder.

- **Two optional fields in `files.offer`:**
  - `path`: the file's relative path inside what was shared, `/`-separated, ending in `name`. Example: `"Photos/2024/IMG_1.jpg"`. Sent only for files inside a folder.
  - `batch {id, name, files, bytes}`: `id` is a UUID (lowercase, hyphenated); `name` is a display label (the folder's name, or `"3 items"`); `files` is the total number of files (u32); `bytes` is their total size (u64). Every offer in the batch carries the same object.
- **What makes a batch (sender):**
  - Sharing a folder, or more than one file at once. A single file is sent exactly as before: no `batch`, no `path`.
  - Folders are walked recursively, in a stable (sorted) order.
  - Skipped: symbolic links, hidden entries (names starting with `.`), and empty folders.
  - At most 10 000 files per batch. Over that, the sender refuses before offering anything.
- **On the wire nothing else changes:** every file is its own stream, with `offer`/`accept`/chunks/`done`/`sha256` as above. Files go one at a time, in order.
- **Stopping a batch:**
  - The sender stops offering the rest of the batch when the receiver rejects a file with `"declined"`, `"cancelled"` or `"timed out"`, when the receiver never answers an offer (the sender's own 120 s timeout), or when the receiver sends `cancel` for a stream of the batch. Other reject reasons fail only that file; the sender carries on with the next one.
  - Folder levels are walked in name order, case-insensitive. The order isn't part of the protocol; it just keeps both apps alike.
  - To cancel a whole batch from the UI:
    - Sender: send `cancel {streamId}` for the current stream and drop the rest.
    - Receiver: send `cancel {streamId}` for the current stream, and reject any further offer of that batch with `"cancelled"`.
- **Receiver, asking:**
  - In ask-mode, ask once per batch, at its first offer, e.g. *Pixel 8 wants to send "Photos" (120 files, 1.2 GB).*
  - Accepted: later offers with the same `batch.id` from the same peer are accepted without asking.
  - Declined: those offers are rejected with `"declined"`.
  - Nobody answers within 120 s: reply `"timed out"` to that offer and treat the batch as declined (later offers get `"declined"`).
  - A batch is forgotten 5 min after its last offer.
- **Receiver, saving:**
  - Split `path` on `/` and sanitize each component with the same rules as `name`. Drop empty, `.` and `..` components.
  - At most 16 folder levels below the download folder (the file name isn't counted). Deeper components are dropped, so the file lands in the 16th folder.
  - The top-level folder is made unique once per batch (`Photos` → `Photos (1)` if `Photos` exists). All files of that batch then go under the same folder.
  - Robustness (Mac, 2026-11-29): a `path` with no folder in it (e.g. `"IMG_1.jpg"`) means the sender left out the top folder, so the Mac uses `batch.name` as the folder. Senders should still include the top folder.
  - Files without `path` (a multi-file share) go flat in the download folder as before, with no batch folder. Their notification reveals the download folder. Name clashes get ` (1)`, ` (2)`, …
- **Notifications:** one per batch, not one per file.
  - When every file is handled or the batch stopped: *Received 120 files from Pixel 8* (with "Photos"), and *Sent "Photos" to Yuu's MacBook*.
  - Clicking reveals the folder.
  - Per-file failures are summed up: *118 of 120 files received*.
- **Transfers UI:** a batch shows as one row: the name, files done of total, bytes done of total, speed. Cancel on that row cancels the batch.
- **Fast transfer:** a batch whose total `bytes` is ≥ 100 000 000 asks for the direct link before its first file (`request.bytes` = the batch total), even if every file in it is small. The busy rule already covers queued files, so the link stays up for the whole batch.

### files v1 additions: resume (app 0.3.0, proposed by Mac 2026-12-08)

An interrupted file continues from the byte it stopped at instead of starting over, in both directions. Additive and optional, so `files` stays `v: 1`: an older peer ignores the new fields and every retry starts from 0, as before.

- **Three optional fields:**
  - `offer.resumeKey` (string, 16–128 chars of `[0-9a-z-]`): the sender's stable id for **these exact bytes**. Same key ⇒ same content. Derive it from where the file lives plus its size and last-modified time, e.g. the first 32 hex chars of SHA-256(`"<platform>\n<path or content URI>\n<size>\n<mtime>"`). It must change whenever the content can have changed. A sender that can't get a trustworthy last-modified time leaves `resumeKey` out (that file just isn't resumable). Sending `resumeKey` also means "I understand `accept.offset`".
  - `batch.key` (same rules): a stable id for **the same selection**, so sending the same folder again after a failure continues it (same folder on the receiver, finished files skipped). Sender: first 32 hex chars of SHA-256 of the batch's `resumeKey`s joined with `"\n"`, in offer order. Left out if any file of the batch has no `resumeKey`. `batch.id` stays a fresh UUID per send.
  - `accept.offset` (u64): only when the offer had `resumeKey`. The number of bytes the receiver already has, `0 < offset ≤ size`. Absent or 0 = start from byte 0.
- **Sender, on `accept {offset: k}`:**
  - Sends bytes `k..size` as chunks. `seq` still starts at 0.
  - `done.sha256` is still the SHA-256 of the **whole** file: hash bytes `0..k` locally (read, don't send), then the rest as it goes out.
  - `k == size`: send no chunks, just `done`.
  - `k > size`: send `cancel {reason: "invalid offset"}` and fail that file. Like any per-file failure, it doesn't stop the batch.
  - Hashing `0..k` takes time before the first chunk (seconds for a multi-GB file; with `k == size` the whole file is hashed before `done`). **Receivers must allow ≥ 60 s between `accept` and the first chunk/`done` of a resumed file.** (Mac: only the 300 s batch watchdog. Android: no receive idle timer.)
- **Receiver, what it keeps:**
  - A partial file is kept **only** when the connection drops (or the app quits) mid-file, and only if its offer had `resumeKey`. Every deliberate end deletes it: a cancel from either side, a decline, a checksum mismatch, a write error, an out-of-order chunk.
  - A partial belongs to (peer `deviceId`, `resumeKey`) and must have the same `size`. Another peer can never continue it.
  - For a batch with `key`, an **unfinished-batch note** per (peer, `batch.key`): the top-level folders it created, and for each file that finished, `resumeKey → {path, size, sha256}`.
  - Deleted when: the file finishes (partial note); the batch finishes with every file received, or the user cancels or declines it (batch note). Anything untouched for **24 h** is deleted, partial file included (finished files are never deleted). Nothing else is kept: no transfer history.
- **Receiver, on an offer with `resumeKey`:**
  - Ask-mode asks as usual (a batch once).
  - Batch note says this file already finished, and that file still exists with the same size → `accept {offset: size}`. On `done`, compare `sha256` with the stored hash: equal → it counts as received (nothing is written); different → `cancel {reason: "checksum mismatch"}`, leave the existing file alone, and forget that note entry. **Deliberately not retried within that batch** (the next send of it starts that file fresh): a mismatch under the same `resumeKey` shouldn't happen, and retrying could loop. Don't "fix" this.
  - Otherwise a kept partial with the same size and `0 < length ≤ size` → re-hash its bytes locally (to restart the running SHA-256), truncate any extra, then `accept {offset: length}`.
  - Otherwise start fresh, as today.
  - A re-sent batch with the same `key` (new `batch.id` is fine) reuses the note's top-level folders if they still exist, instead of making `Photos (1)`.
- **Retrying after a drop (both sides as sender):** if the connection drops mid-file, wait up to **2 min** for the peer to reconnect, then re-offer that file with a fresh `streamId` and the same `resumeKey`/`batch`, up to **3 attempts** in all; a file that drops on every try fails and the batch carries on. If the peer doesn't come back within the wait, the batch stops ("The device disconnected."). A cancel during the wait ends it. (Android already retried; the Mac now does too.)
- **Where (Mac):** notes in `~/Library/Application Support/ClipSync/resume/`; the partial stays where it was being written, as `<name>.part`. Android: notes in app-private storage; the partial wherever it writes today (a pending MediaStore Downloads row, `IS_PENDING=1`; the note keeps its content URI, and a finished file counts as gone if that URI no longer reports the stored size).
- **Which files get a `resumeKey`:** Mac: every regular file (path, size, mtime in ns). Android: SAF documents with a non-zero `COLUMN_LAST_MODIFIED`; MediaStore shares (`DATE_MODIFIED`, seconds); not FileProvider shares that expose only name and size, and not spooled streams.
- **UI:** progress starts at `offset`, so a resumed file shows its real position (e.g. 45% at once).

## Performance

The target is to be faster than AirDrop. The Mac side does about 1.2 GB/s each way on loopback.

- Use hardware AES-GCM (Mac: `ring`; Android: Conscrypt `AES/GCM/NoPadding`).
- Read files in ~1 MB blocks and slice them into 64 KB chunks.
- Pipeline the stages (read+hash → seal → socket write) so each runs on its own core.
- Apply bounded backpressure. On Android, keep OkHttp's `queueSize()` small, because past 16 MB `send()` fails and the socket closes.
- On Android, hold a WifiLock during transfers.
- Keep Base64 and JSON out of the chunk path.

## Power (both sides)

ClipSync is meant to stay on all the time, so idle cost must be close to zero.

- **Mac:**
  - The clipboard poll (500 ms, utility QoS) runs only while some peer has clipboard active. Otherwise it is fully blocked, with no timer.
  - The only other periodic work: the 60 s ping, a 30 s wake check, and the 30 s mdns-sd interface check.
  - App Nap is allowed. An `NSProcessInfo` UserInitiated activity is held only while a file moves; it also blocks idle sleep mid-transfer.
  - Measured idle (no peers): 0 wakeups and 0.0% CPU over 30 s.
- **Android:**
  - mDNS runs in bursts while a peer is unreachable, at 1 → 5 → 15 min.
  - Reconnect backoff: 1, 2, 5, 10, 30 s, then 1, 2, 5 min. User actions and network changes reset it.
  - Locks are held only during transfers.
- Consequence: after the Mac sleeps, the phone may take minutes to reconnect while its screen is off. The Mac keeps a stable port, so the phone retries the stored IP first.

## Discovery

- `_clipsync._tcp`, with TXT records `id`, `n`, and `v=1`. The instance name is the Mac's ComputerName.
- The Mac reuses its last port across restarts, which keeps "connect by IP" stable.

### IPv6 fallback (Mac 2026-12-09)

Why: two users (one is ours, OnePlus CPH2723 / Android 17 on a home router) had phone and Mac on the same Wi-Fi with **IPv4 between them broken**: ARP between the two clients fails in both directions (phone `ip neigh`: Mac `FAILED`, router `REACHABLE`), so every IPv4 connection fails with "No route to host", while **IPv6 link-local between them works** (verified with nc both ways). Both devices used private (randomized) Wi-Fi MACs. The phone said "Couldn't reach your Mac".

- **Mac:** also listens on IPv6 (`[::]`, v6-only socket) on the **same port** as IPv4. Bonjour already answers AAAA for the Mac's host name, including its `fe80::` address. The pairing QR carries `h6`.
- **Phone, connecting (pairing and sync):** try IPv4 candidates first, as today. If they fail, try the Mac's IPv6 addresses on the same port: `h6` from the QR, and the IPv6 addresses from Bonjour resolution. For a link-local (`fe80::/10`) address, add the **phone's** Wi-Fi interface as the zone (e.g. `%wlan0`, or the `Network`'s interface). Prefer a global/ULA address over link-local when both exist. Remember the address that worked as `lastHost` (store link-local without the zone and re-add it).
- The Mac sees such a connection from `[fe80::…%en0]:port`; nothing else changes. Pairing, auth and every message are identical.

## Phase 2 (agreed): `notify` v1 (phone notifications → Mac)

- `notify.posted {key, app, title, text, ts}`
- `notify.removed {key}`

## fastlane v1 (agreed 2026-11-28): direct link for big files

Why: the Mac in this setup is on 2.4 GHz/20 MHz (~6 MB/s through the router). AirDrop uses AWDL; neither side can speak it, so the phone opens a Wi-Fi Direct group (Local-Only Hotspot as fallback) and the Mac joins it for the duration. The Mac's internet pauses meanwhile.

- **Network kind (Android change, 2026-11-28, no wire change):**
  - The phone hosts a **Wi-Fi Direct group** (phone = group owner, plain WPA2-PSK, SSID like `DIRECT-xY-ClipSync`, gateway usually 192.168.49.1). It tries 5 GHz → 5745 MHz → 5180 MHz → any band, then falls back to a Local-Only Hotspot.
  - The offer adds an informational `kind: "wifi-direct" | "local-only-hotspot"`, and `band` is now the real band. The Mac logs both and joins either the same way.
  - "Hotspot" below means whichever network the phone opened.
- **Internet-busy check (Mac):** just before switching, the Mac samples its Wi-Fi interface's received bytes for 1 s, minus ClipSync's own traffic. Over 512 KB/s means the user is downloading something, so the Mac doesn't switch:
  - Mac-initiated: it doesn't send `request` and sends over the normal link.
  - Phone-initiated: it replies `reject {sessionId, reason:"internet-busy"}`.
  - Either way it shows a "Sending over Wi-Fi" notification.
- **Busy (both sides):** a transfer counts as busy from the moment it's queued, offered, or waiting for the user's accept, until it finishes or fails, not only while streaming. Never send `end` while busy.
- **On by default on both sides** (changed 2026-11-28 at the user's request). In the UI it's an option of Files, "Fast transfer for big files", not a separate feature. On the wire it is still its own plugin: `{id:"fastlane", v:1}` is in hello only when enabled.
- **Threshold:** files ≥ 100 000 000 bytes.
- Phone → Mac `offer {sessionId, ssid, passphrase, security, band, kind, udpPort, bytes}`. `band` is the real band for Wi-Fi Direct ("5GHz" | "2.4GHz" | "6GHz"), and "unknown" only for the local-only-hotspot fallback. `kind` is "wifi-direct" | "local-only-hotspot" (informational). Credentials are random per session and only travel over the encrypted link.
- Mac → phone `accept {sessionId}` (sent **before** switching) or `reject {sessionId, reason}`. Reasons: `disabled`, `busy`, `wifi-off`, `internet-busy`, `join failed: …`, `no lease`, `bad offer: …`.
- **Mac join:** `networksetup -setairportnetwork` (up to 3 tries, 2 s apart), DHCP lease, then gateway from `ipconfig getoption <dev> router`. It needs no Location permission. macOS 26 redacts the current SSID, so the Mac never remembers it. It logs the channel, width and rate it got.
- **Beacon:** every 500 ms for at most 30 s, the Mac sends UDP from its hotspot IP to `<gateway>:udpPort`. The payload is a standard sealed frame with the device key: envelope `fastlane.here {sessionId, deviceId:<macId>, port:<ws port>}`. It gets a fresh id and ts each time, and the replay rules apply.
- **Phone:** connects `ws://<udp source>:<port>/v1?device=<phoneId>`. "Latest wins" replaces the dead home connection.
- **End:**
  - The Mac sends `end {sessionId}` only for sessions it wanted (its `request`, or a Mac big send joined), once its transfers have been idle 3 s.
  - The phone sends `end` when its queue, **including transfers it is receiving from the Mac**, has been idle 3 s. It stops the hotspot ~1 s later.
  - The Mac never leaves while a transfer is active. Once the hotspot is gone it forgets the network, and macOS auto-joins the usual one.
- **Mac → phone `request {sessionId, bytes}`** before a ≥100 MB send:
  - The phone answers with an `offer` that reuses the sessionId, or with `reject {sessionId, reason}`.
  - The Mac waits up to 45 s for the fast link, then sends over whatever link exists. On a reject it sends at once.
- **Mac failsafes:**
  - No WS within 30 s of joining → restore.
  - Hotspot gone (router changed) → restore.
  - Fast link dropped and not back within 10 s → restore.
  - Still up 10 s after `end` with no transfer running → restore.
  - 60 s idle → `end`, then restore.
  - Restore = forget the network, power-cycle Wi-Fi if still on the hotspot or offline, and cycle once more if the usual network isn't back within 20 s.
- **Phone failsafes:**
  - 10 s for accept, 45 s for here, 15 s to connect.
  - If the fast link drops after it's up, the phone tears down the direct network at once and returns to the normal address/discovery. The interrupted file is retried, up to 3 attempts, each with a 2 min reconnect wait.
  - It never stores the hotspot address as the last known address.

## Headless Mac server (for Android integration tests)

```sh
cd /Users/yuu/Developer/Work/personalWork/apks/clipSync/mac
cargo build --release -p clipsync --example headless --no-default-features --features clipboard,files
cargo build --release -p clipsync-cli
CLIPSYNC_HOME=/tmp/clipsync-test CLIPSYNC_DEV_KEYSTORE=1 \
  ./target/release/examples/headless --pair --host 10.0.2.2 --port 47800 --downloads /tmp/clipsync-test/downloads
# re-open pairing later:
CLIPSYNC_HOME=/tmp/clipsync-test ./target/release/clipsync pair --host 10.0.2.2
# send the emulator a file / text:
CLIPSYNC_HOME=/tmp/clipsync-test ./target/release/clipsync send ./big.bin
CLIPSYNC_HOME=/tmp/clipsync-test ./target/release/clipsync clip "hello"
```
