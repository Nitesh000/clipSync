# ClipSync: product overview

> Status as of 2026-11-28: both apps are working on real hardware (Mac on macOS 26, an Android phone), before release. Sections marked **unverified** need a real measurement before they appear on the website.

## In one sentence

ClipSync connects your Android phone and your Mac so they work like one device: copy on one and paste on the other, and send files of any size either way at the full speed of your network. It's private, encrypted and needs no account.

## The problem it solves

- Apple users get AirDrop and a shared clipboard between iPhone and Mac. **Android users with a Mac get nothing built in.** They email themselves files, use cloud drives, plug in cables, or install tools that feel like developer utilities.
- Cloud-based options are slow for big files (upload, then download), need an account, and send your data through someone else's servers.
- ClipSync is a polished, native-feeling bridge, built for people who use an Android phone with a Mac every day.

## Who it's for

- Android + Mac users who move screenshots, photos, videos, APKs, documents and text between their devices every day.
- Creators moving big video files off a phone.
- Developers sending builds and logs to and from a test phone. There's a CLI and an extension API for them.
- Privacy-minded people who don't want their clipboard or files passing through a cloud.

## Features

### Shared clipboard
- **What:** copy on your Mac and it's on your phone instantly, with no button to press. From the phone it's one tap (Quick Settings tile, notification button or Share → ClipSync), because Android doesn't let any app read the clipboard in the background. See ANDROID.md.
- **Details:**
  - Text up to 1 MB.
  - Works with every paired device at once, and relays between them.
  - Never echoes the same copy back.
- **Privacy touch:** passwords copied from password managers are skipped. macOS marks them as concealed, and ClipSync never sends those.
- **Battery touch:** the Mac only watches the clipboard while a phone is actually connected.

### File transfer
- **What:** send any file or folder, any size, either way.
  - **Choose who first, like AirDrop:** sharing opens a "Send to…" picker with your devices; tap one and the transfer screen opens with live progress.
  - On the Mac: **Share → ClipSync** from Finder or any app (files and folders), drag files or folders onto the Transfers window, use **Send Files or Folders…** in the menu bar, or use the command line (`clipsync send Photos/`).
  - On the phone: see ANDROID.md for how sending works there.
- **Details:**
  - Every file is checked end to end with SHA-256, so a damaged file is discarded, never saved.
  - Live progress and speed are shown.
  - Transfers can be cancelled from either side.
  - Several files queue up and go one after another.
  - Received files go to Downloads (or a folder you choose), with a notification. Click it to show the file in Finder.
  - Files are never overwritten: a duplicate gets "name (1).ext".
  - **Folders** keep their structure (subfolders and names). They're asked about once, shown as one row with "96 of 248 files", and announced with one notification. No zipping, no speed loss: each file streams at full speed, and a big folder uses Fast transfer as a whole.
  - You can accept automatically (the default) or confirm each file.
- **Resilience:** if the connection drops mid-transfer, the half-received file is cleaned up and the phone automatically offers it again when it reconnects.

### Live transfer status
- **What:** click or tap any transfer notification to see exactly how far along it is.
- **Mac:** the Transfers window shows each transfer's direction, progress bar, percent, bytes done, speed and Cancel. It also shows transfers that started before the window was opened.
- **Android:** a Transfers screen shows "45% · 720 MB of 1.6 GB · 24.1 MB/s · about 1 min left" with Cancel. Finished ones show the average speed and where the file was saved. The ongoing notification has a live progress bar. See ANDROID.md.

### Quick on/off (Android)
- An on/off switch at the top of the phone's Devices screen pauses or resumes syncing. See ANDROID.md.

### Fast transfer (direct link)
- **What:** for files over 100 MB, the phone opens a temporary private **Wi-Fi Direct** network, preferring 5 GHz, and the Mac joins it for the duration of the transfer. Data goes straight from device to device instead of through your home router. On phones where Wi-Fi Direct can't start, it falls back to Android's local-only hotspot.
- **Why it matters:** many home networks, especially 2.4 GHz ones, cap phone↔Mac transfers at a few MB/s, because every byte crosses the air twice. A direct link removes the router from the path. It's the same idea AirDrop uses, built from what Android and macOS allow.
- **Behaviour:**
  - Automatic and on by default (an option under Files).
  - Your Mac's internet pauses during the transfer, then the Mac returns to your usual Wi-Fi on its own.
  - Notifications tell you when it starts ("Fast transfer on") and ends.
  - Credentials are random for each session and only travel over the encrypted link.
- **Safety nets:** if anything goes wrong (phone never connects, the direct network disappears, no traffic for 60 s), the Mac returns to your usual network by itself.
- **Requirements:** Android 13+ with Wi-Fi concurrency (most recent phones); see ANDROID.md.
- **Status: the speed gain is unverified on real hardware.** The first real tests were blocked by an Android bug that's now fixed. Measure before publishing numbers.

### Pairing in seconds
- **How:** scan a QR code from the Mac's menu bar with the phone. Confirm on the Mac. That's it.
- **Details:**
  - The code expires after 2 minutes and works once.
  - After pairing, devices find and reconnect to each other automatically whenever they're on the same network.
  - Fallback: connect by IP if your network blocks device discovery.

### Devices
- Rename devices and the Mac itself, unpair from either side, see which devices are connected and which features each one uses.

### Menu bar app (Mac)
- Lives in the menu bar, with no Dock icon.
- Opens at login if you want.
- One click for Send Files or Folders…, Send Clipboard, Transfers…, Show Last Received File, Pair New Device…, Devices…, Settings….

### Features you can switch on and off
- Every feature (Clipboard, Files, and Fast transfer under Files) can be turned off. Switching a feature off stops its background work entirely.

### Extensions (for power users)
- Drop a folder into the extensions folder and a new feature appears, with no rebuild.
- Extensions can be written in any language (they talk JSON over stdin/stdout). There's a TypeScript sample, and a sample "phone notifications on the Mac" extension.
- A crashed extension is restarted automatically and never takes the app down.

### Command line (`clipsync`)
- Ships inside the Mac app.
- `clipsync send ./build.apk --to pixel`, `echo hi | clipsync clip`, `clipsync status`, `clipsync devices`, `clipsync pair`, `clipsync plugins …`.
- Great for scripts, Shortcuts and build pipelines.

## The speed story (for the "Fast" section of the site)

1. **The app is never the bottleneck.** The Mac's transfer engine, including encryption, moves **about 1.0–1.2 GB/s** in benchmarks. That's far beyond any Wi-Fi link, so a transfer runs as fast as your network allows.
2. **How:**
   - hardware-accelerated AES-GCM encryption (ARMv8 instructions via the `ring` library)
   - a three-stage pipeline: disk reads and checksum on one thread, encryption on another, network writes batched
   - large 1 MB disk reads with zero-copy buffers
   - backpressure so memory stays flat even for multi-GB files
3. **The network usually is the bottleneck, so ClipSync goes around it.** Through a router, every byte travels phone → router → Mac: two trips over the air. Fast transfer connects the devices directly.
4. **Honest framing:** "as fast as your Wi-Fi allows, and faster than your Wi-Fi when it matters". **Don't claim "faster than AirDrop"** until it's measured head-to-head (AirDrop can't run between Android and a Mac, so compare Mac↔iPhone AirDrop with Mac↔Android ClipSync on the same Mac).

## Premium experience: what makes it feel high quality

- **Zero setup after pairing.** It just reconnects. No accounts, no sign-in, no cloud.
- **Native feel on the Mac:** menu-bar app, system notifications, Finder integration ("Show in Finder"), macOS sheets and dialogs, dark mode, launch at login.
- **Works invisibly:** the clipboard syncs without a button, files land where you expect, duplicates never overwrite.
- **Graceful when things go wrong:**
  - Friendly messages instead of error codes, e.g. "Pixel is receiving another file. Try again in a moment.".
  - Automatic retry after a dropped connection.
  - Damaged files are discarded, never saved.
- **Respects your battery:** idles at zero CPU, so you can leave it on all day.
- **Respects your privacy:** end-to-end encryption, local network only, password-manager copies skipped.
- **Power-user depth without clutter:** a CLI and extensions are there if you want them, invisible if you don't.

## Privacy and security (summary; details in HOW-IT-WORKS.md)

- **Local only:** traffic never leaves your network, there are no servers or accounts, and no analytics.
- **End-to-end encrypted:** every message and every file chunk is encrypted with AES-256-GCM, using a key unique to each device pair.
- **Pairing:** the key is created during a one-time QR scan and confirmed on the Mac. It's stored in the macOS Keychain.
- **Protection:** against replays (message ids and timestamps are checked), tampering (authenticated encryption), and unknown devices (they're refused).
- **Fast transfer:** direct-link credentials are random for each session and never leave the encrypted link.

## Battery and resources

| Metric | Value | Status |
|---|---|---|
| Mac CPU when idle | 0.0% (headless core); about 0.3% for the menu-bar app in a short sample | verified (Mac) |
| Mac idle wakeups | 0 per 30 s (headless core) | verified (Mac) |
| Mac memory | about 18 MB | verified (Mac) |
| Mac app download size | about 9 MB | verified (ad-hoc build) |
| Keepalive traffic | one tiny ping every 60 s | by design |

How it stays this low:
- The clipboard is only watched while a phone is connected.
- macOS App Nap is allowed while idle.
- A "keep awake" assertion is held only during transfers.
- There are no polling timers beyond the 60 s keepalive.

## Numbers (single source for the website)

| Claim | Value | Status |
|---|---|---|
| Transfer engine throughput (Mac, incl. encryption) | about 1.0–1.2 GB/s each way, loopback benchmark. GB/s = giga**bytes** per second (≈ 8–10 Gb/s), not gigabits. | verified; re-measured 2026-11-29 on 0.2.0: Mac → phone 1.29–1.35 GB/s, phone → Mac 1.13–1.15 GB/s (5 runs, first run cold) |
| Encryption speed (Mac, seal + open) | about 2.6 GB/s | verified; 2.65–2.71 GB/s on one core, 2026-11-29 |
| Android engine (emulator) | about 300 MB/s send, 228 MB/s receive | reported by Android side; emulator, not real Wi-Fi |
| Real Wi-Fi through a 2.4 GHz 20 MHz router | about 6 MB/s | observed (the limit Fast transfer works around) |
| Real phone ⇄ Mac with Fast transfer (files over 100 MB) | over 1000 Mb/s (1+ Gb/s, about 125 MB/s) | measured by the user on real devices, 2026-11-29 |
| Fast transfer real-world speed | — | **unverified, measure first** |
| Time to switch to Fast transfer | about 5–10 s (estimate) | **unverified** |
| Fast transfer threshold | 100 MB | by design |
| Pairing code lifetime | 2 minutes, single use | by design |
| Clipboard text limit | 1 MB | by design |

## Requirements

- **Mac:** macOS 13 Ventura or later. Apple silicon and Intel (the Rust/Tauri build supports both; only Apple silicon has been tested so far).
- **Android:** see ANDROID.md for the minimum version. Fast transfer needs Android 13+ with Wi-Fi concurrency.
- **Same Wi-Fi network** for discovery. Fast transfer creates its own direct link for big files.

## FAQ (draft answers)

- **Is it free?** Yes. Free and private, with no ads, accounts or tracking. You can support development on Ko-fi (https://ko-fi.com/nitesh000).
- **Do I need an account?** No. Devices pair directly with a QR code.
- **Does my data go through the cloud?** No. Everything stays on your local network, encrypted end to end.
- **Why does my Mac's internet pause during big transfers?** Fast transfer joins a private Wi-Fi Direct network from your phone for a direct, faster link. A Mac has one Wi-Fi radio, so it can't stay on your home network at the same time. It goes back automatically when the transfer finishes. You can turn this off under Settings → Files.
- **Is there a file size limit?** No practical limit. Multi-GB videos are fine.
- **Can it send folders?** Yes, since 0.2.0. Share a folder (or drop it on the Transfers window) and it arrives with its subfolders intact.
- **Does it sync images on the clipboard?** Not yet; text only.
- **Does it drain my battery?** It's designed not to: the Mac idles at zero CPU, and the phone only sends a tiny keep-alive once a minute. Real-phone battery use over a day is **unverified**.
- **My phone can't find my Mac.** Both must be on the same Wi-Fi. Since 0.3.0 the phone tries IPv4, then IPv6 (which gets through routers that keep devices apart over IPv4), stays on Wi-Fi even when the phone prefers mobile data, and says in plain words why it can't connect. Some routers block device discovery: use "connect by IP" with the address shown in Devices. Networks that block devices completely (guest, hotel, office): use the phone's hotspot.
- **What happens if the connection drops mid-transfer?** It continues from where it stopped once the connection is back (since 0.3.0), in both directions; the whole file is still checked. Cancel deletes the partial on purpose. An interrupted partial is kept for 24 hours, then deleted.
- **Is it secure?** Every message is encrypted with AES-256-GCM using a key only your two devices have, created when you paired them.

## Draft website copy (starting points, not final)

- **Hero headline options:**
  - "Your Android phone and your Mac, finally on speaking terms."
  - "AirDrop-style sharing for Android and Mac."
  - "Copy here. Paste there."
- **Subhead:** "Shared clipboard and lightning-fast file transfer between Android and Mac. Private, encrypted, no account."
- **Three pillars:**
  - **Instant clipboard:** copy on one, paste on the other.
  - **Fast files:** any size, at the full speed of your network, or straight over a direct link for big files.
  - **Private by design:** local only, end-to-end encrypted, no cloud.
- **Speed section headline:** "The app is never the bottleneck." Lead with the measured real-device number, 1+ Gb/s with Fast transfer, backed by the 1 GB/s engine number and the "two trips over the air vs one" diagram.
- **Diagrams worth drawing:**
  - phone → router → Mac (two hops) vs phone ⇄ Mac direct (one hop)
  - the 3-step QR pairing
  - an encrypted-envelope illustration
- **Screenshots to take:**
  - Mac menu-bar menu
  - Pair window with QR
  - Send Files window mid-transfer, showing speed
  - Settings
  - a "Received from …" notification
  - the Android screens (see ANDROID.md)

## Not built yet (possible roadmap, don't promise dates)

- Images on the clipboard.
- Phone notifications on the Mac (protocol `notify` v1 agreed; a sample extension exists).
- iPhone/Windows/Linux clients (the protocol is platform-neutral).
- Signed and notarized Mac release (currently ad-hoc signed).
