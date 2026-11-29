<p align="center">
  <img src="web/assets/logo.svg" width="112" alt="ClipSync">
</p>

<h1 align="center">ClipSync</h1>

<p align="center">
  Shared clipboard and fast file transfer between your Android phone and your Mac.<br>
  Private, encrypted end to end, no account.<br>
  <a href="https://clipsync.thecodingant.in">Website</a> ·
  <a href="https://github.com/Nitesh000/clipsync/releases">Download</a> ·
  <a href="https://clipsync.thecodingant.in/privacy">Privacy</a> ·
  <a href="https://ko-fi.com/nitesh000">Support on Ko-fi ♥</a>
</p>

---

- **Instant clipboard.** Copy on your Mac and it's on your phone. From the phone it's one tap: a Quick Settings tile, the notification button or Share → ClipSync.
- **Fast files and folders.** Any file or folder, any size, either way, verified with SHA-256. Like AirDrop, you pick the device first, then watch the progress. For files over 100 MB, Fast transfer opens a direct Wi-Fi Direct link so data skips your router.
- **Private by design.** Local network only, AES-256-GCM with a key per paired device, no servers, no analytics.
- **For power users.** A `clipsync` CLI and drop-in extensions in any language.

## Install

### Mac

macOS 13 or later, Apple silicon and Intel.

**With Homebrew** (recommended: it keeps ClipSync updated and puts the `clipsync` CLI on your PATH):

1. Add the ClipSync tap. A tap is a third-party package source, here [Nitesh000/homebrew-tap](https://github.com/Nitesh000/homebrew-tap). You only do this once.

   ```sh
   brew tap nitesh000/tap
   ```

2. Install ClipSync:

   ```sh
   brew install --cask clipsync
   ```

Later, `brew upgrade --cask clipsync` updates it and `brew uninstall --cask clipsync` removes it.

**Or download it:** get `ClipSync_<version>_universal.dmg` from [Releases](https://github.com/Nitesh000/clipsync/releases), open it and drag ClipSync to Applications.

#### "ClipSync Not Opened" on first launch

ClipSync isn't notarized by Apple yet, so the first time you open it macOS says *Apple could not verify "ClipSync" is free of malware*. Click **Done**, then allow it with either option:

- **System Settings:** open **System Settings → Privacy & Security**, scroll down to *"ClipSync" was blocked to protect your Mac*, click **Open Anyway** and confirm with your password.
- **Terminal:**

  ```sh
  xattr -dr com.apple.quarantine /Applications/ClipSync.app
  ```

After that ClipSync opens normally. You may need to do this again after installing a new version.

### Android

Android 10 or later: download `ClipSync-<version>.apk` from [Releases](https://github.com/Nitesh000/clipsync/releases).

## Repository layout

| Path | What |
|---|---|
| [`mac/`](mac/) | Mac menu-bar app: Rust core + Tauri 2 shell, the `clipsync` CLI, the Homebrew cask. Start with [`mac/README.md`](mac/README.md). |
| [`app/`](app/) | Android app: Kotlin + Jetpack Compose (Gradle project root). |
| [`web/`](web/) | Product and brand docs, the website (`web/site/`) and shared assets (`web/assets/`). |
| [`.github/workflows/`](.github/workflows/) | Release and deploy automation. |

The wire protocol is documented in [`mac/PROTOCOL-NOTES.md`](mac/PROTOCOL-NOTES.md). Build, signing and store details are in [`web/instructions/BUILD.md`](web/instructions/BUILD.md).

## Releasing

| What | How | Workflow |
|---|---|---|
| Mac app + Homebrew | Bump `version` in `mac/src-tauri/tauri.conf.json` (and both `Cargo.toml`s), then push tag `vX.Y.Z` | [`release-mac.yml`](.github/workflows/release-mac.yml): tests, universal DMG, GitHub Release, updates `Casks/clipsync.rb` in [Nitesh000/homebrew-tap](https://github.com/Nitesh000/homebrew-tap) |
| Android app | Bump `versionName`/`versionCode` in `app/app/build.gradle.kts`, then push tag `android-vX.Y.Z` | [`release-android.yml`](.github/workflows/release-android.yml): tests, lint, signed APK + AAB, GitHub Release, optional Play internal track |
| Website | Push changes under `web/site/` or `web/assets/` to `main` | Netlify rebuilds on push; [`pages.yml`](.github/workflows/pages.yml) deploys to GitHub Pages |

```sh
git tag v0.2.0 && git push origin v0.2.0                  # Mac
git tag android-v0.2.0 && git push origin android-v0.2.0  # Android
```

### Repository secrets

| Secret | Needed for |
|---|---|
| `TAP_GITHUB_TOKEN` | Updating the Homebrew tap (fine-grained PAT, Contents read/write on `Nitesh000/homebrew-tap`) |
| `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID` | *Optional.* Developer ID signing and notarization. Without them the Mac app is ad-hoc signed. |
| `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD` | Signing the Android release. Without them the APK is unsigned. |
| `PLAY_SERVICE_ACCOUNT_JSON` | *Optional.* Uploading the AAB to Google Play's internal track |

## Website

```sh
sh web/scripts/build-site.sh --serve   # http://localhost:8000
```

The site is hosted in two places, built from the same files:

| Host | URL | Setup |
|---|---|---|
| Netlify | https://clipsync.thecodingant.in (the custom domain) | Build command `sh web/scripts/build-site.sh`, publish directory `web/_site`. Add the domain in Netlify and point DNS at it. |
| GitHub Pages | https://nitesh000.github.io/clipsync/ | Settings → Pages → Source **GitHub Actions**. Deployed by [`pages.yml`](.github/workflows/pages.yml). |

All links in the site are relative, so it works at a domain root and in a subfolder. Canonical and share (Open Graph) URLs point at the custom domain.

## Support

ClipSync is free, with no ads, accounts or tracking. If it saves you time, you can [support its development on Ko-fi](https://ko-fi.com/nitesh000).
