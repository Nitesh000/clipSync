# ClipSync for Mac

## At a glance

- Menu-bar app (no Dock icon), about 9 MB, macOS 13 Ventura or later.
- Built with Rust + Tauri 2.
- Bundle id: `in.thecodingant.clipsync`.

## Menu bar

| Item | What it does |
|---|---|
| Status line | "No devices connected" / "Connected to Pixel 8" / "2 devices connected" |
| Warning line (only when needed) | For example, when macOS blocks clipboard access. Click it for the fix. |
| Send File… | Pick files and send them to connected devices |
| Send Clipboard | Push the current clipboard text right now |
| Transfers… | The Send Files window: drop zone, target picker, live transfers |
| Show Last Received File | Reveals it in Finder |
| Pair New Device… | QR pairing window |
| Devices… | Paired devices, rename, unpair, connect-by-IP addresses |
| Settings… | Features, options, About |
| ClipSync Website / Support on Ko-fi ♥ | Open in the browser |
| Open at Login | Checkbox |
| Quit ClipSync | ⌘Q |

## Windows

- **Pair New Device:**
  - a QR code with a 2-minute countdown and "Show a New Code" once it expires
  - this Mac's addresses for manual connection
  - a success check mark that closes itself
- **Devices:**
  - this Mac's name, which you can rename
  - each paired device: connection dot, name, platform, active features as chips, and Send… / Rename / Unpair (with a confirm step)
- **Send Files:**
  - a target picker ("All connected devices" or one device)
  - a drop zone with Choose Files…
  - a transfer list with direction, progress bar, live speed, Cancel, and Show in Finder
- **Settings:**
  - Features: Clipboard, Files, and any extensions
  - Files:
    - Fast transfer for big files (on by default)
    - Accept files automatically (on by default)
    - Save received files in… (default Downloads)
  - About: app icon, version, the "Free and private…" line, and pill buttons "♥ Support on Ko-fi" (filled), "⌂ Website" and "🔒 Privacy Policy"
  - General: Open at login
  - A link to the extensions folder
- Light and dark mode follow the system.

## Share menu

- Finder, and any app with a Share button, lists **ClipSync** in its Share menu. Choosing it sends the selected files to the connected phone and opens Transfers.
- "Open With → ClipSync" does the same.
- If the phone isn't connected yet, ClipSync waits up to 10 s for it, then explains.
- The first time, it may need switching on in System Settings → General → Login Items & Extensions → Sharing.
- It handles files only. Photos from the Photos app aren't supported yet.

## Notifications

- "Receiving from Pixel 8" / "Sending to Pixel 8": shown for files of 20 MB or more as they start. Click either one to open Transfers with live progress (percent, bytes, speed). The window also shows transfers that started before it was opened.
- "Received from Pixel 8": click it to show the file in Finder.
- "Sent to Pixel 8", or "File not sent" with a plain-language reason.
- "Fast transfer on: connected directly to Pixel 8. This Mac's internet is paused until the transfer finishes." (click to open Transfers) and "Fast transfer finished: reconnecting to your usual Wi-Fi."
- "Device unpaired" when a phone removes this Mac.

## Dialogs

- "Pair with “Pixel 8”?" with Allow / Deny, shown when a phone scans the code.
- "Receive file?" with Allow / Deny, only if automatic accept is off.

## Permissions macOS may ask for

| Prompt | Why | When |
|---|---|---|
| Local Network | To find your phone and accept its connection on your Wi-Fi | First launch |
| Incoming connections (firewall) | Phones connect to the Mac | First launch, if the firewall is on |
| Notifications | Transfer and pairing notices | First notification |
| Paste from Other Apps (privacy setting on recent macOS) | Reading the clipboard to sync it | If set to Deny, ClipSync shows a warning in its menu |
| Keychain | Stores each device's key | Only in unsigned/dev builds; signed builds use it silently |

## Command line

The `clipsync` CLI ships inside the app at `ClipSync.app/Contents/MacOS/clipsync`:

```
clipsync status
clipsync devices
clipsync send <files…> [--to <device>]
clipsync clip [text]          # or pipe text in
clipsync pair [--host <ip>]   # pairing QR in the terminal
clipsync plugins [enable|disable <id>]
```

It talks to the running app over a private local socket (permissions 0600).

## Extensions

- Put a folder with a `plugin.json` in `~/Library/Application Support/ClipSync/plugins/`. It appears in Settings without a restart.
- They can be written in any language. The TypeScript sample runs directly on Node 22.6+.
- The sample `notify` extension shows phone notifications on the Mac.

## Release status (internal)

- Currently ad-hoc signed. A public release needs a Developer ID, notarization, and a DMG (the bundler already produces one).
- Still to verify on real hardware:
  - the Local Network prompt on a clean machine
  - Fast transfer speed and the macOS network-join flow
  - the Keychain in a signed build
