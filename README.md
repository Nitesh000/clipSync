<div align="center">

<img src="web/assets/logo.svg" width="120" alt="ClipSync logo">

# ClipSync

**Your Android phone and your Mac, finally on speaking terms.**

Copy on one, paste on the other. Send files and folders either way at the full speed of your network.<br>
Private, encrypted end to end, no account.

[![Mac release](https://img.shields.io/github/v/release/Nitesh000/clipSync?filter=v*&label=Mac&logo=apple&color=3b82f6)](https://github.com/Nitesh000/clipSync/releases)
[![Android release](https://img.shields.io/github/v/release/Nitesh000/clipSync?filter=android-v*&label=Android&logo=android&color=0d9488)](https://github.com/Nitesh000/clipSync/releases)
![macOS 13+](https://img.shields.io/badge/macOS-13%2B-555)
![Android 10+](https://img.shields.io/badge/Android-10%2B-555)

[**Website**](https://clipsync.thecodingant.in) · [**Download**](https://github.com/Nitesh000/clipSync/releases) · [How it works](https://clipsync.thecodingant.in/how-it-works/) · [Privacy](https://clipsync.thecodingant.in/privacy)

</div>

<br>

<table>
<tr>
<td width="50%" valign="top">

### 📋 Instant clipboard
Copy on your Mac and it's on your phone, no tap needed. From the phone it's one tap: the Quick Settings tile, the notification button or Share → ClipSync. Password-manager copies are never sent.

</td>
<td width="50%" valign="top">

### ⚡ Fast files and folders
Any file or folder, any size, either way. Pick the device first, like AirDrop. Every file is checked with SHA-256, and big transfers take a direct Wi-Fi link that skips your router.

</td>
</tr>
<tr>
<td width="50%" valign="top">

### 🔒 Private by design
Local network only. AES-256-GCM with a key unique to each paired device. No servers, no accounts, no analytics, no ads.

</td>
<td width="50%" valign="top">

### 🛠️ Power-user friendly
A `clipsync` command-line tool for scripts and build pipelines, and drop-in extensions in any language.

</td>
</tr>
</table>

## 📦 Install

### Mac

Homebrew keeps ClipSync updated and adds the `clipsync` command:

```sh
brew tap nitesh000/tap
brew install --cask clipsync
```

Or download `ClipSync_<version>_universal.dmg` from [Releases](https://github.com/Nitesh000/clipSync/releases) and drag ClipSync to Applications.

<details>
<summary><b>macOS says “ClipSync Not Opened”?</b></summary>

<br>

ClipSync isn't notarized by Apple yet, so macOS asks the first time. Click **Done**, then either:

- open **System Settings → Privacy & Security** and click **Open Anyway**, or
- run this in Terminal:

  ```sh
  xattr -dr com.apple.quarantine /Applications/ClipSync.app
  ```

You may need to do this again after an update. If your firewall asks whether ClipSync can accept incoming connections, click **Allow**, or your phone can't reach your Mac.

</details>

### Android

Download `ClipSync-<version>.apk` from [Releases](https://github.com/Nitesh000/clipSync/releases) and open it on your phone. Requires Android 10 or newer.

## 🚀 Get started

1. **Pair:** on the Mac, choose **Pair New Device…** in the menu bar and scan the QR code with ClipSync on your phone.
2. **Allow** the pairing on the Mac. Your devices now reconnect on their own whenever they share a Wi-Fi network.
3. **Copy, paste and share.** Send files with **Share → ClipSync** on either device. On Android, send folders with **Send → Folder…** in the app.

> [!TIP]
> **Sending your phone's clipboard to the Mac:** pull down your notifications and tap **Send clipboard** on the ClipSync notification. Don't see the button? Tap the arrow to expand the notification. You can also add the **Send clipboard** tile to Quick Settings. Mac → phone needs no tap at all.

## 🧑‍💻 For developers

| | |
|---|---|
| [`mac/`](mac/) | Menu-bar app: Rust core, Tauri 2 shell, `clipsync` CLI, Homebrew cask |
| [`app/`](app/) | Android app: Kotlin and Jetpack Compose |
| [`web/`](web/) | Website, brand assets and product docs |

Building, signing and releasing both apps: [`web/instructions/BUILD.md`](web/instructions/BUILD.md) · Wire protocol: [`mac/PROTOCOL-NOTES.md`](mac/PROTOCOL-NOTES.md)

---

<div align="center">

ClipSync is free, with no ads, accounts or tracking.<br>
If it saves you time, you can [**support its development on Ko-fi ♥**](https://ko-fi.com/nitesh000)

</div>
