# Screenshots

Real screenshots from both apps, for the repo README, the website and the stores. Use the file names below so links don't break.

**Tips:**
- Take them on a real paired setup, with device names you're happy to publish.
- Use light mode unless the name says `-dark`.
- On the Mac, ⌘⇧4 then Space captures one window with its shadow. Hold ⌥ while clicking to drop the shadow.
- Speeds shown in a screenshot are real measurements, so it's fine if they're modest.

## Mac: `mac/`

| File | What to capture |
|---|---|
| `menu.png` | The menu-bar menu open, showing "Connected to <phone>" and "Send Files or Folders…" |
| `pair.png` | Pair New Device window with the QR code |
| `devices.png` | Devices window with at least one connected phone |
| `send-to.png` | The "Send to…" picker after Share → ClipSync on a folder: the folder summary on top ("248 files · 1.8 GB"), one connected (blue) and one not-connected (grey) device |
| `transfers.png` | Transfers window mid-transfer (progress bar, percent, speed) plus a finished one |
| `transfers-folder.png` | Transfers window with a folder row mid-transfer ("96 of 248 files · IMG_2041.HEIC", bytes and speed) |
| `settings.png` | Settings: features, Files options (Fast transfer on) and the About card |
| `settings-dark.png` | The same in dark mode |
| `notification-receiving.png` | The "Receiving from <phone>… Click to see progress" notification |
| `notification-fast.png` | The "Fast transfer on" notification (optional) |

## Android: `android/`

The same list is in `../../instructions/ANDROID.md` → "Screenshots worth taking". Take them on the phone (Power + Volume down), in portrait.

| File | What to capture |
|---|---|
| `devices.png` | Devices screen: "ClipSync is on · Syncing with <Mac>" card, the connected Mac with its "Send clipboard" button |
| `pair.png` | Pair New Device: the QR scanner pointed at the Mac's pairing code |
| `send-to.png` | The "Send to" sheet: a folder summary on top ("TestAlbum · 4 files · 4.0 MB") and a connected Mac |
| `transfers.png` | Transfers screen mid-transfer: progress bar, "45% · X of Y · MB/s · time left", Cancel; ideally a finished one below with Open |
| `transfers-folder.png` | Transfers screen with a folder row ("7 of 16 · 40% …") and a finished one with "Open folder" |
| `transfer-card.png` | *(optional)* Devices screen with the "transfer in progress" card at the top |
| `notification.png` | Notification shade: a transfer notification with progress bar, percent and speed, plus the always-on ClipSync notification with its "Send clipboard" button |
| `notification-request.png` | *(optional)* Incoming file request with Accept / Decline (Settings → Incoming files → Ask) |
| `quick-settings.png` | Quick Settings with the ClipSync "Send clipboard" tile |
| `clipboard-sent.png` | Right after tapping Send clipboard: the "Clipboard sent to <Mac>" message at the bottom of the screen |
| `share.png` | Android share sheet with ClipSync in it, sharing a photo or video |
| `plugins.png` | Plugins screen: Clipboard and Files, with "Fast transfer for big files" under Files |
| `settings.png` | Settings scrolled to the About card with the Ko-fi and Website pills, and the Privacy policy pill |
| `devices-dark.png` | Devices screen in dark mode |

**Google Play:** a full-screen shot from most modern phones (e.g. 1080×2400) is taller than Play allows, because the long side can be at most twice the short side. Before uploading to Play, crop to 9:16 (e.g. 1080×1920 or 1080×2160 → 1080×1920). Use the uncropped originals for the website and README. Play needs 2–8 phone screenshots; `devices`, `transfers`, `notification`, `quick-settings`, `share` and `settings` make a good set.

## In the README

```md
<p align="center">
  <img src="web/assets/screenshots/mac/transfers.png" width="360" alt="ClipSync for Mac: transfers">
  <img src="web/assets/screenshots/android/transfers.png" width="240" alt="ClipSync for Android: transfers">
</p>
```
