# How ClipSync works (for a technical "How it works" / "Security" page)

This is written for curious visitors and reviewers. The exact wire contract is `../mac/PROTOCOL-NOTES.md`.

## The shape of it

- The **Mac is the hub**:
  - It advertises itself on the local network over Bonjour as `_clipsync._tcp`.
  - It accepts connections from paired phones over WebSocket.
  - It handles pairing.
- The **phone is the client**: it finds the Mac and connects, and reconnects automatically after sleep, network changes or app restarts.
- Everything is local: there's no relay server, no account and no internet requirement.

## Pairing (one time)

1. The Mac shows a QR code. It holds the Mac's id and name, and a **one-time 256-bit pairing key**. Optionally it also holds the Mac's address for networks where discovery is blocked. The code is valid for 2 minutes, for one use.
2. The phone scans it and connects in pairing mode. It sends a pairing request encrypted with that one-time key.
3. The Mac asks the user: "Pair with “Pixel 8”?"
4. On Allow, the Mac generates a fresh **256-bit device key** for this pair and sends it over the encrypted channel. Both sides store it; on the Mac it goes in the macOS Keychain. The pairing key is discarded.
5. From then on the phone connects as itself, and the Mac refuses any device it doesn't know (close code 4401).

## Encryption

- **Every frame** is encrypted with AES-256-GCM using the pair's device key. That covers both control messages (JSON) and file data (binary chunks).
- **Each frame:** random 96-bit nonce ‖ ciphertext ‖ 128-bit authentication tag.
  - A tampered frame fails authentication, and the connection is closed (code 4403).
- **Replay protection:** every message carries a unique id and a timestamp. Messages more than ±2 minutes off, or already seen (the last 256 ids), are dropped.
- **Hello check:** after connecting, both sides exchange a hello that names the device and protocol version. A mismatch is refused.
- **Crypto implementation (Mac):** `ring`, using the CPU's AES hardware instructions.

## Features are plugins

- Each feature is a plugin with an id and a version: `clipboard`, `files`, `fastlane`, and optional extensions.
- On connect, both sides list what they have enabled, and only the features **both** sides enabled are active.
- Turning a feature off on either side switches it off for that pair instantly, without reconnecting.
- Extensions are separate programs, in any language. They talk to the app through JSON over stdin/stdout. If one crashes, the app restarts it with backoff; it can never take the app down.

## Clipboard sync

- The Mac checks the system pasteboard's change counter. That check is cheap, and it only runs while a phone is connected.
- New text goes to every connected device, never back to where it came from.
- Text that apps mark as **concealed or transient** (password managers) is never read or sent.
- Limit: 1 MB of text.

## File transfer

1. **Offer:** the sender announces the name, size and type.
2. **Accept:** the receiver accepts automatically or after asking the user, and opens a temporary `.part` file.
3. **Stream:** the data flows as 64 KB encrypted chunks with strictly increasing sequence numbers.
4. **Done:** the sender sends the SHA-256 of the whole file. The receiver checks the size and hash, syncs to disk, and renames to the final name, never overwriting an existing file. A mismatch means the file is discarded and the user is told.
5. Either side can **cancel** at any time. A dropped connection cleans up the partial file, and the phone re-offers the file after reconnecting.

### Why it's fast

- **A pipeline:**
  - a reader thread does large 1 MB disk reads and the SHA-256
  - a sender stage encrypts
  - an I/O stage batches many frames into each network write
  - all three run at the same time
- **Zero-copy buffers** and **bounded queues**: memory stays flat for multi-GB files, and a slow receiver slows the sender down (backpressure) instead of piling up data.
- **Hardware-accelerated encryption.** The result is about 1.0–1.2 GB/s on a Mac in loopback benchmarks, so the network is always the limit, never the app.

## Fast transfer (direct link for big files)

- **The problem:** through a home router, each byte crosses the air twice (phone → router → Mac). On a 2.4 GHz network that can mean only a few MB/s.
- **Why not AirDrop's method:** AirDrop uses Apple's AWDL radio protocol, which Android can't speak. macOS doesn't offer Wi-Fi Direct or Wi-Fi Aware.
- **ClipSync's answer:** for files ≥ 100 MB:
  1. The phone starts a **Wi-Fi Direct group** (the phone is the group owner), a temporary private WPA2 network with random credentials. It tries 5 GHz first, then specific 5 GHz channels, then any band. If Wi-Fi Direct can't start, it falls back to an Android **Local-Only Hotspot**.
  2. The phone sends the credentials to the Mac **over the existing encrypted link**.
  3. The Mac joins it as a normal Wi-Fi client and announces itself with an **encrypted UDP beacon**, sealed with the pair's key, so only the paired phone can read it or trust it.
  4. The phone connects to the Mac over the direct link, and transfers run there.
  5. When both sides are idle, the phone closes the network. The Mac forgets that network and macOS reconnects to the usual Wi-Fi.
- **Safety nets on the Mac:**
  - The phone never connects within 30 s → back to the usual network.
  - The direct network vanishes → back.
  - The link drops for 10 s → back.
  - 60 s idle → back.
  - The usual network isn't back within 20 s → Wi-Fi is power-cycled once.
- **The trade-off:** a Mac has one Wi-Fi radio, so its internet pauses for the duration. This is shown in a notification, and the feature can be turned off.
- The Mac uses `networksetup` and `ipconfig`, which need no Location permission. That matters because macOS 26 hides Wi-Fi network names from apps without it.

## Discovery and reconnection

- Bonjour/mDNS advertisement with the Mac's id and name. The phone only connects to Macs it has paired with.
- Keepalive: one WebSocket ping every 60 s, chosen for battery. Two missed pongs means the connection is dead.
- The Mac notices sleep/wake and network changes, and re-announces itself.
- If two connections from the same phone overlap (e.g. after a network switch), the newest one wins.

## Low power by design

- No polling timers while idle, except the 60 s keepalive and a 30 s network check.
- The clipboard watcher only runs while a phone is connected, at low (utility) priority.
- macOS App Nap is allowed while idle. A "user-initiated activity" assertion is held only during transfers, so they run at full speed and the Mac doesn't sleep mid-transfer.

## Tech stack

- **Mac:** Rust core with no UI dependency, and a Tauri 2 shell (menu bar, windows in plain HTML/JS).
  - Libraries: tokio, tokio-tungstenite, ring, mdns-sd.
  - System APIs: AppKit's NSPasteboard via objc2, and the Keychain.
  - Size: about 9 MB app.
- **Android:** see ANDROID.md.
