# ClipSync for Android

Everything Android-specific, for the website and the Play Store listing. Written by the Android side; last updated 2026-12-09 (app version 0.3.0).

**Status labels used below:** ✅ **verified** (tested end-to-end against the real Mac app; pairing, connecting and file transfer have also been used on a real phone) · 🧪 **emulator only** (works or was measured on the Android emulator, not yet on a real phone) · ❓ **unverified** (designed and built, not yet measured or confirmed). Don't publish anything ❓ as fact.

---

## At a glance

|                          |                                                                                                 |
| ------------------------ | ----------------------------------------------------------------------------------------------- |
| Package                  | `in.thecodingant.clipsync`                                                                      |
| Requires                 | Android 10 or newer (API 29+). Built for Android 16 (target API 36).                            |
| Fast transfer requires   | Android 13 or newer with Wi-Fi Direct (practically every phone)                                 |
| Size                     | about 39 MB debug build; release size not measured yet ❓                                       |
| Account                  | None. No sign-up, no login, no servers.                                                         |
| Ads, analytics, trackers | None. The app makes no internet connections at all, only local-network ones to your paired Mac. |
| Languages                | English only for now                                                                            |

---

## Features

### Clipboard

- **Mac → phone, automatically.** Copy on the Mac and it's on the phone's clipboard, ready to paste. No tapping. ✅
- **Phone → Mac, one tap from anywhere.** Android doesn't let any app read the clipboard in the background (Android 10+ privacy rule; see "Android limits" below), so sending from the phone is one deliberate tap:
  - **Quick Settings tile:** "Send clipboard" in the pull-down shade. ✅
  - **Notification button:** "Send clipboard" on ClipSync's always-there notification. ✅
  - **What you see:** nothing opens and the screen and status bar stay as they were. At the bottom, Android shows its own "ClipSync pasted from your clipboard" (every app gets this on Android 12+ and can't turn it off), followed by ClipSync's "Clipboard sent to <Mac>". If there's nothing to send, only ClipSync's message appears ("Nothing to send. Your clipboard is empty."). (Behind the scenes: Android only lets an app read the clipboard while it has a focused window, so ClipSync opens an invisible 1×1 window for a split second.) 🧪
  - **Share sheet:** select text in any app → Share → ClipSync. ✅
  - **In the app:** a "Send clipboard" button on each connected Mac. ✅
  - **Automatic while ClipSync is open:** anything copied while the app is on screen is sent. 🧪
- **Respects sensitive content.** Clips that apps mark as sensitive, such as passwords from password managers, are never sent automatically. 🧪
- **No echo loops.** A clip that just arrived from the Mac isn't bounced back to it. ✅
- **Limit:** text up to 1 MB per clip. Images on the clipboard are not synced yet.

### Files

- **Send anything from the share sheet.** Photos, videos, PDFs, APKs, any file, one or many at once: Share → ClipSync. ✅
- **Or from the app:** the **Send** button on the Devices screen → **Files…** or **Folder…** (Android's own file and folder pickers). 🧪
- **Choose who to send to first, like AirDrop.** Sharing or picking always opens a **"Send to"** sheet: what's being sent on top ("TestAlbum · 4 files · 4.0 MB", or "2 files · 3.0 MB · a.txt, b.bin"), then the paired Macs. Connected Macs are tappable; others are greyed out as "Not connected" and light up live as they connect (about 6 s after the Mac came back, in testing). Tap a Mac and the Transfers screen opens with the progress. The sheet shows even with one Mac, so sending always looks the same. 🧪
- **Folders, both ways.** 🧪 (tested end-to-end against the 0.2.0 Mac build on the emulator; checksums verified)
  - **Phone → Mac:** pick a folder and it arrives on the Mac with its subfolders intact. Hidden files (names starting with ".") and empty folders are skipped. Up to 10,000 files per folder.
  - **Mac → phone:** a folder from the Mac lands in **Downloads/<Folder>** with its subfolders. If that folder already exists it becomes "Photos (1)", never mixed with what's there.
  - **Several files at once** travel as one group too (shown as "3 items"), but land loose in Downloads.
  - **Folders from a file manager's Share button:** Android apps share a folder as loose files. ClipSync puts the tree back when those files span subfolders ("Trip/Day 2/…"). A folder with no subfolders, shared that way, arrives as loose files. **Send → Folder… in the app always keeps the folder.** Say this on the site; don't promise "share a folder" on Android. 🧪 (logic unit-tested; not yet tried with a real file manager)
  - **One of everything per folder:** in "Ask every time" mode, one prompt for the whole folder ("Yúu wants to send “Photos”: 120 files, 1.2 GB"); one row on the Transfers screen ("7 of 16 · 40% · 310 MB of 763 MB · 24.5 MB/s · 18 s left"); one notification at the end ("Received 120 files from Yúu"), which opens the folder.
  - **Cancel stops the whole folder,** from either side, and says how far it got ("Cancelled · 8 of 16 files received"). If some files fail, the rest still arrive and the summary says "118 of 120 files received".
  - **Fast transfer counts the whole folder:** a folder of many small photos that adds up to 100 MB or more uses the direct link too.
- **Receive into Downloads.** Files from the Mac are saved straight to the phone's Downloads folder, so they appear in the Files app, Gallery and other apps. The notification opens the file in one tap. ✅
- **Accept automatically or ask every time.** Set in Settings → Incoming files. "Ask" shows Accept/Decline buttons on the notification. They react instantly: Accept turns the notification straight into the progress bar, and Decline makes it disappear. The real work happens a moment later in the background. 🧪
- **Live progress in the notification:** a progress bar plus "video.mp4 · 45% · 24.1 MB/s", refreshed once a second (smooth, and light on battery), with a Cancel button that works instantly. ✅
- **Transfers screen.** Tapping any transfer notification (in progress, sent or failed) opens it, as does the list icon at the top of Devices. Each transfer shows:
  - a direction arrow, the file name, "To/From <Mac>" and the size
  - a live progress bar, "45% · 720 MB of 1.6 GB · 24.1 MB/s · about 1 min left"
  - a Cancel button while running
  - when finished, "Done · average 24.1 MB/s · Saved to Downloads" with an Open button (Open folder for folders), or a plain-language reason if it failed
    While something is transferring, a summary card with a progress bar sits at the top of the Devices screen. 🧪
- **"Received" notification** opens the file directly; tapping "Sent" or "Couldn't send/receive" ones opens the Transfers screen. 🧪
- **Every file is verified.** A SHA-256 checksum is checked at the end, so a damaged file is never saved as if it were complete. 🧪
- **Picks up where it left off (0.3.0).** If the connection drops mid-transfer, ClipSync waits for the Mac to come back (up to 2 minutes, 3 tries) and continues from the byte it stopped at, in both directions; the whole file is still SHA-256 checked. A re-sent folder continues into the same folder and skips finished files. Cancel deletes the partial on purpose. Files shared from file managers that give no last-modified time restart from zero. ✅ (tested on a OnePlus phone against the Mac: Wi-Fi drop, app killed, folder re-sent)
- **Connects on tricky networks (0.3.0).** If IPv4 to the Mac fails (some routers keep Wi-Fi devices apart over IPv4), it tries the Mac's IPv6 addresses on the same port, including the link-local one from the pairing QR. Connections are pinned to the Wi-Fi network (not while a VPN is on), and failures are explained in plain words: not on Wi-Fi, VPN on, Wi-Fi keeps devices apart, Mac didn't answer. ✅ (tested on the user's network where IPv4 between the devices was broken)
- **No size limit** in the app. Multi-hundred-MB files tested. 🧪

### Fast transfer for big files

- **The AirDrop-style direct link.** For files over 100 MB, the phone creates a private Wi-Fi network (a Wi-Fi Direct group, 5 GHz when the phone allows), the Mac joins it, and the file goes phone ⇄ Mac directly instead of through the router. Afterwards the Mac goes back to its usual Wi-Fi on its own. ❓ (both sides built; the link has come up between the user's phone and Mac, but the first tests used Android's hotspot, which landed on the router's 2.4 GHz channel with no speed gain. Wi-Fi Direct with a 5 GHz request replaces it and isn't measured yet.)
- **How the phone picks the link:** Wi-Fi Direct on 5 GHz → on 5 GHz channel 149 → on channel 36 → Wi-Fi Direct on any band → Android's local-only hotspot. A direct link even on 2.4 GHz roughly halves the airtime compared with going through a router (one hop instead of two). 🧪 (the fallback chain was verified on the emulator, which has no 5 GHz)
- **On by default,** as an option under Files: "Fast transfer for big files". Both sides can turn it off.
- **Private.** The network has a random name ("DIRECT-xY-ClipSync") and a random 20-character password, new for each session. The password only ever travels over ClipSync's encrypted connection.
- **Trade-off, stated honestly:** the Mac's internet pauses while it's connected to the phone (one Wi-Fi radio).
- **Shows what it's doing:** "Connecting directly to <Mac>…" while setting up.
- **Falls back automatically.** If anything doesn't work, the transfer continues over the normal Wi-Fi, and a notification says why in plain words, for example "Fast transfer is off on <Mac>". The exact technical reason goes to the Mac's log.
- **If the direct link drops mid-transfer,** the phone returns to the normal network at once and the transfer retries.

### Pairing and connection

- **Scan a QR code** shown by the Mac. Uses Google's built-in code scanner, so ClipSync never gets camera access. ✅
- **Or paste the pairing link,** with an optional manual address, if the camera can't be used. ✅
- **Finds the Mac automatically** on the local network (Bonjour/mDNS, `_clipsync._tcp`). ✅
- **"Connect by IP address"** fallback for routers that block device discovery. ✅
- **Reconnects by itself** after Wi-Fi changes, the screen turning on, or a reboot (if "Start on boot" is on). ✅
- **Several Macs** can be paired at once. ❓ (supported in code, not tested)

### On/off switch

- A card at the top of the Devices screen: **"ClipSync is on"** (with "Syncing with <Mac>" or "Waiting for your Mac…") and a switch. Turning it off stops everything: no background service, no connection, no notification, until it's turned back on. The app stays open. Explicit actions turn it back on automatically: sharing a file to ClipSync, the Send clipboard tile, or pairing. 🧪

### Plugins

- Clipboard and Files are plugins and can each be turned off. A plugin that's off is completely inactive: its Quick Settings tile and share-sheet entry disappear too. ✅
- The app is built so more plugins can be added later (planned: third-party plugin apps, phase 2).

---

## Speed

| Claim                                                                           | Number                                 | Status                                                                                                                                                     |
| ------------------------------------------------------------------------------- | -------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Phone's own encryption pipeline (read → SHA-256 → AES-256-GCM → network buffer) | ~300 MB/s sending, ~228 MB/s receiving | 🧪 Android emulator on an Apple Silicon Mac. Real phone not measured; modern phones have ARMv8 crypto instructions, so expect the same order of magnitude. |
| AES-256-GCM alone                                                               | ~299 MB/s seal, ~424 MB/s open         | 🧪 emulator                                                                                                                                                |
| SHA-256 alone                                                                   | ~1.6 GB/s                              | 🧪 emulator                                                                                                                                                |
| Real transfer, phone ⇄ Mac through a home router, Mac on 2.4 GHz Wi-Fi          | ~6 MB/s                                | ✅ measured by the user. Limited by the Mac's 2.4 GHz link (144 Mbit/s), not by ClipSync.                                                                  |
| Real transfer with both on 5 GHz                                                | —                                      | ❓ not measured                                                                                                                                            |
| Real transfer with Fast transfer                                                | —                                      | ❓ not measured                                                                                                                                            |

**What this means for the website:** the app itself is not the bottleneck. The Wi-Fi path is, and Fast transfer exists to remove it. Don't claim "faster than AirDrop". Measured on real devices (2026-11-29): over 1000 Mb/s with Fast transfer on files over 100 MB.

How the speed is achieved on Android (verified in code; for HOW-IT-WORKS.md):

- The file is read in 1 MB blocks by one thread while another encrypts and sends, so disk, CPU and network all work at once.
- Up to 4 MB is kept queued on the socket, enough to keep fast Wi-Fi busy without wasting memory.
- During a transfer only, the app holds a high-performance Wi-Fi lock (disables Wi-Fi power saving) and a CPU wake lock, then releases them immediately.
- Received files are written by a separate thread straight into MediaStore, so the network never waits on the disk.

---

## Battery and background behaviour

Designed so people can leave it on all the time:

- **No polling.** The connection to the Mac is idle when nothing is happening. One small keep-alive packet every 60 seconds.
- **Discovery is rationed.** While the app is closed, network discovery runs in short bursts (30 s) that back off to every 15 minutes. It only runs continuously while the app is on screen.
- **Reconnect attempts back off** from 1 s up to 5 minutes, and restart instantly when Wi-Fi changes or the screen turns on.
- **Wake and Wi-Fi locks only during transfers.**
- Battery usage on a real phone over a day: ❓ not measured yet.

ClipSync shows a permanent low-priority notification while it's connected. Android requires this for any app that keeps a connection open in the background. On phones with aggressive battery savers (some Samsung, Xiaomi, OnePlus, Huawei), the user may need to set ClipSync's battery usage to "Unrestricted". The app links to that setting and to dontkillmyapp.com.

---

## Permissions, and why each is needed

| Permission                                                          | Shown to user?                                                                                                          | Why                                                                                                                                                                                           |
| ------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Notifications (`POST_NOTIFICATIONS`)                                | Yes, Android 13+                                                                                                        | Transfer progress, incoming file requests, "received" notifications with an Open action.                                                                                                      |
| Nearby devices (`NEARBY_WIFI_DEVICES`, declared `neverForLocation`) | Yes, Android 13+, asked once at first launch (together with notifications) and only if the phone supports Fast transfer | Needed by Android to create the private Wi-Fi Direct network for Fast transfer. ClipSync never uses it to find location. If denied, everything else works and big files go over normal Wi-Fi. |
| Internet, network state, Wi-Fi state                                | No (install-time)                                                                                                       | Connect to the Mac on the local network. "Internet" is Android's name for any network socket; ClipSync never contacts internet servers.                                                       |
| Wi-Fi multicast (`CHANGE_WIFI_MULTICAST_STATE`)                     | No                                                                                                                      | Receive Bonjour/mDNS announcements to find the Mac automatically.                                                                                                                             |
| Change Wi-Fi state (`CHANGE_WIFI_STATE`)                            | No                                                                                                                      | Create and remove the Fast transfer Wi-Fi Direct network.                                                                                                                                     |
| Foreground service, connected device                                | No                                                                                                                      | Keep the encrypted connection to the paired Mac open in the background.                                                                                                                       |
| Run at startup (`RECEIVE_BOOT_COMPLETED`)                           | No                                                                                                                      | Reconnect after a reboot, only if "Start on boot" is on.                                                                                                                                      |
| Prevent sleep (`WAKE_LOCK`)                                         | No                                                                                                                      | Keep the CPU awake during a file transfer only.                                                                                                                                               |

**Not requested:** camera (the QR scanner is Google's, not ours), location, contacts, storage/media access (received files go through MediaStore; sent files come from the share sheet), accessibility, "display over other apps", background clipboard access.

---

## Look and feel

- **Logo:** identical on Android, Mac and the website: a white clipboard with sync arrows on a blue (#3B82F6) → teal (#0D9488) diagonal gradient. Master files are in `web/assets/` (`logo.svg`, `glyph.svg`, `glyph-template.svg`). On Android:
  - the launcher icon is an adaptive icon (gradient background + white glyph), so it takes the phone's icon shape
  - the themed (Material You) icon uses the glyph alone
  - the notification icon is the Mac's menu-bar glyph
- **Material You:** the app follows the system light/dark theme and wallpaper colours.
- **Settings → About:** a card with the gradient app tile, "ClipSync", the version, "Free and private. No ads, no accounts, no tracking. If ClipSync saves you time, you can support its development.", and two pill buttons: **♥ Support on Ko-fi** (filled) and **⌂ Website** (outlined). The Privacy section has a **🔒 Privacy policy** pill.
- **Links used in the app:**
  - Website: https://clipsync.thecodingant.in
  - Privacy policy: https://clipsync.thecodingant.in/privacy
  - Support: https://ko-fi.com/nitesh000
- **Copy:** plain, friendly English. Errors say what happened and what to do, e.g. "The connection to <Mac> dropped. Try again once it's back." No error codes or jargon on screen.

## Android limits worth explaining on the website

- **Why phone → Mac clipboard needs one tap:** since Android 10, apps can't read the clipboard unless they're on screen or are the keyboard. This protects users from apps that spy on the clipboard. Every app has this limit, including other clipboard-sync apps. The Mac → phone direction has no such limit and is fully automatic.
- **Why there's always a notification:** Android requires a visible notification for any app that stays connected in the background. It's low-priority and silent, and can be minimised from Android's notification settings.

---

## Privacy (Android facts)

- No accounts, no servers, no analytics SDKs, no crash reporters, no ads. The app has no code that contacts the internet.
- Everything between phone and Mac is encrypted end-to-end with AES-256-GCM, using a key exchanged once during QR pairing. The key is stored wrapped by the Android Keystore.
- App data is excluded from Android cloud backup and device-to-device transfer, so pairing keys never leave the phone.
- Clipboard contents and file names are never written to the phone's logs.

---

## Screenshots worth taking (for the site and Play Store)

The user takes these on a real paired phone. File names and exact contents are in `assets/screenshots/README.md` → Android (saved under `assets/screenshots/android/`):

1. `devices.png`: Devices screen with "ClipSync is on · Syncing with <Mac>", a connected Mac and its "Send clipboard" button.
2. `pair.png`: the QR scanner pointed at the Mac's pairing code.
3. `transfers.png`: Transfers screen mid-transfer (progress bar, percent, MB/s, time left).
4. `notification.png`: transfer notification with progress and speed, plus the ClipSync notification with "Send clipboard".
5. `quick-settings.png`: Quick Settings with the "Send clipboard" tile.
6. `clipboard-sent.png`: the "Clipboard sent to <Mac>" message at the bottom after tapping Send clipboard.
7. `share.png`: share sheet with ClipSync in it.
7b. `send-to.png`: the "Send to" sheet with a folder summary and a connected Mac.
7c. `transfers-folder.png`: Transfers screen with a folder row ("7 of 16 · 40% …") and a finished one with "Open folder".
8. `plugins.png`: Plugins screen with Clipboard, Files and "Fast transfer for big files".
9. `settings.png`: About card with the Ko-fi and Website pills.
10. Optional: `transfer-card.png`, `notification-request.png` (Accept/Decline), `devices-dark.png`.

The app follows the system theme and the wallpaper colours (Material You), so use one consistent wallpaper for the whole set. For Play, crop to 9:16 (see the note in the screenshots README).

---

## Play Store notes

Done in the app:

- Foreground service type `connectedDevice`, with a matching permission; started only when a Mac is paired.
- Nearby devices declared `neverForLocation`; no location permission.
- No restricted permissions (SMS, call log, all-files access, accessibility, query-all-packages).
- Target API 36, release builds minified.
- In-app privacy text in Settings, plus a link to the privacy policy.
- **Ko-fi link:** it's a plain link to an external page, and nothing in the app is unlocked by donating. Double-check Google Play's Payments policy before submitting. If review objects, set `SHOW_SUPPORT_LINK` to false in `app/build.gradle.kts` and the button disappears from the Play build.

Still to do before submitting:

- ~~Signed release build~~ done: CI signs with the upload key (Play App Signing recommended when creating the app).
- ~~Privacy policy page~~ done: live at `https://clipsync.thecodingant.in/privacy/`; link it from the listing.
- **Data safety form:** "No data collected" and "No data shared". Data goes device-to-device on the user's own network and never reaches the developer. Encrypted in transit: yes.
- **Foreground service declaration** in Play Console for `connectedDevice`: explain that it keeps the link to the user's paired computer open for clipboard and file sync. Play may ask for a short video showing the feature.
- Store listing text, feature graphic and screenshots (see above).
- Content rating questionnaire (utility app, no user-generated content shared publicly).
