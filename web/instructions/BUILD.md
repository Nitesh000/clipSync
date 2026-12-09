# Building and releasing ClipSync

Everything needed to build both apps by hand or in GitHub Actions. The workflows live in the repo's `.github/workflows/`:

- `release-mac.yml`: tests, builds the universal DMG, publishes the GitHub Release and updates the Homebrew tap
- `release-android.yml`: tests, lints, builds the signed APK and AAB, publishes the GitHub Release and (optionally) uploads to Play
- `pages.yml`: builds and deploys the website to GitHub Pages

## Release flow (both apps)

1. Bump the version everywhere listed below. Mac and Android don't need to share a version number.
2. Commit, then tag and push:
   - **Mac:** `vX.Y.Z`. It triggers `release-mac.yml`, and the Homebrew cask URL uses this tag.
   - **Android:** `android-vX.Y.Z`. It triggers `release-android.yml`. The Mac's `v*` filter doesn't match it, so the two never trigger each other.
3. CI tests, builds, and creates a GitHub Release with the artifacts. For the Mac it then updates the Homebrew tap.

---

## Mac

### Prerequisites

| Tool | Version | Install |
|---|---|---|
| macOS | 13+ to run; build on a recent macOS with Xcode Command Line Tools | `xcode-select --install` |
| Rust | stable (tested with 1.95), edition 2021 | `rustup` |
| Rust targets | `aarch64-apple-darwin`, `x86_64-apple-darwin` (for universal builds) | `rustup target add x86_64-apple-darwin aarch64-apple-darwin` |
| Tauri CLI | 2.13.x (pinned in CI; 2.11 also works) | `cargo install tauri-cli --version "~2.13.0" --locked` |

- No Node or npm is needed: the windows are plain HTML/JS in `mac/src/`.
- Optional: Node 22.6+, only to run the sample TypeScript extension.

### Layout

- `mac/` is a Cargo workspace with two members:
  - `src-tauri`: package `clipsync`, the app binary `clipsync-app`, and the library `clipsync_lib`.
  - `cli`: package `clipsync-cli`, the binary `clipsync`.
- The app binary and the CLI must have different names. Otherwise they overwrite each other in `target/`.

### Test

```sh
cd mac/src-tauri
cargo test --no-default-features --features clipboard,files   # 35 tests, no Tauri/GUI needed
cargo clippy --workspace --all-targets -- -D warnings          # must be clean
# transfer benchmark (release mode matters):
cargo test --release --no-default-features --features clipboard,files --test e2e -- --ignored --nocapture throughput
```

### Build

```sh
cd mac/src-tauri
cargo tauri build                                    # this Mac's arch → target/release/bundle/{macos,dmg}/
cargo tauri build --bundles app                      # .app only (faster)
cargo tauri build --target universal-apple-darwin    # Apple silicon + Intel → release build
```

**Universal build outputs** (paths relative to `mac/`):

- `target/universal-apple-darwin/release/bundle/macos/ClipSync.app`
- `target/universal-apple-darwin/release/bundle/dmg/ClipSync_<version>_universal.dmg`. This is the release artifact.

**The Share extension** (Share menu → ClipSync):
- Source is in `mac/share-extension/`: Swift, about 60 lines, Info.plist and entitlements.
- `mac/scripts/build-share-extension.sh` compiles it with `swiftc` for arm64 + x86_64. It only needs the Command Line Tools, no Xcode project.
- The script signs it with its sandbox entitlement. With a Developer ID, it uses `APPLE_SIGNING_IDENTITY` plus the hardened runtime.
- Tauri copies it to `ClipSync.app/Contents/PlugIns/ClipSyncShare.appex` (`bundle.macOS.files` in `tauri.conf.json`).
- It runs in the same `beforeBundleCommand` as the CLI build, and in CI it inherits the signing env vars from the build step.
- Check a build with:
  - `codesign --verify --deep --strict ClipSync.app`
  - `pluginkit -m -i in.thecodingant.clipsync.share`

**The CLI is bundled** at `ClipSync.app/Contents/MacOS/clipsync`, and the Homebrew cask links it onto `PATH`.
- `mac/scripts/bundle-cli.sh` runs as Tauri's `beforeBundleCommand`. It builds the CLI for the target being bundled (for universal builds, both architectures joined with `lipo`), signs it, and stages it at `target/cli-bundle/clipsync`.
- `tauri.conf.json` → `bundle.macOS.files` copies it to `Contents/MacOS/clipsync`.
- This is explicit on purpose. Tauri CLI ≤ 2.11 bundled every workspace binary on its own, but **2.13 doesn't**: the first CI release shipped without the CLI. The workflow pins `~2.13.0` and checks that the CLI and the Share extension are inside the app.

**Verified 2026-11-28:**
- `cargo tauri build --target universal-apple-darwin` produces `ClipSync_0.3.0_universal.dmg` (about 9 MB).
- Both `clipsync-app` and `clipsync` inside it are `x86_64 arm64`.
- The DMG step failed once and passed on the next run. It scripts Finder, and the workflow retries it.

### Versions to bump

- `mac/src-tauri/tauri.conf.json` → `"version"`. This is the version users see; CI reads it.
- `mac/src-tauri/Cargo.toml` → `version`
- `mac/cli/Cargo.toml` → `version`

### Signing and notarization

- **Default: ad-hoc signed.** `tauri.conf.json` has `"signingIdentity": "-"`. It runs fine locally.
- **Downloaded copies are blocked by Gatekeeper.** That includes copies installed through Homebrew. The user has to allow the app in System Settings → Privacy & Security → "Open Anyway".
- **For a public release, sign with a Developer ID and notarize.** This needs the Apple Developer Program ($99/year).

**Release-ready signing:**

1. In the Apple Developer portal, create a **Developer ID Application** certificate. Export it from Keychain Access as a `.p12` with a password.
2. Create an **app-specific password** for your Apple ID at appleid.apple.com.
3. Add these GitHub repository secrets. Tauri's bundler reads them, imports the certificate into a temporary keychain, signs, and notarizes.

| Secret | Value |
|---|---|
| `APPLE_CERTIFICATE` | `base64 -i cert.p12 \| pbcopy` |
| `APPLE_CERTIFICATE_PASSWORD` | the .p12 export password |
| `APPLE_SIGNING_IDENTITY` | e.g. `Developer ID Application: Your Name (TEAMID)` |
| `APPLE_ID` | your Apple ID email |
| `APPLE_PASSWORD` | the app-specific password |
| `APPLE_TEAM_ID` | 10-character team id |

- The workflow passes `--config` to replace the ad-hoc `"-"` with `APPLE_SIGNING_IDENTITY` when that secret is set.
- An App Store Connect API key (`APPLE_API_KEY`, `APPLE_API_ISSUER`, `APPLE_API_KEY_PATH`) can replace the Apple ID and password for notarization.

**Check a build:**

```sh
codesign -dv --verbose=2 ClipSync.app      # Authority=Developer ID Application… when signed
spctl -a -vv ClipSync.app                  # "accepted, source=Notarized Developer ID" when notarized
```

### Things the bundle must keep

`src-tauri/Info.plist` is merged into the app. It holds:

- `LSUIElement` (menu-bar only, no Dock icon)
- `NSLocalNetworkUsageDescription`
- `NSBonjourServices = [_clipsync._tcp]`

Without the last two, macOS blocks discovery.

### Homebrew

**Personal tap: github.com/Nitesh000/homebrew-tap**

- **Cask source:** `mac/packaging/homebrew/clipsync.rb`. Install with:

  ```sh
  brew install --cask nitesh000/tap/clipsync
  ```

- **What it installs:**
  - `ClipSync.app` into `/Applications`
  - the `clipsync` CLI on `PATH`
- **Uninstall:** quits the app and unloads its login item.
- **`brew uninstall --zap`:** also removes the settings, logs and the login item.
- **It's a cask, not a formula,** so it goes in **`Casks/clipsync.rb`** in the tap. Your tap's existing `wakey.rb` and `Formula/` are formulas.
- **The workflow's `tap` job** fills in `version` and `sha256` and pushes the file to the tap after every tagged release.
  - It needs the secret `TAP_GITHUB_TOKEN`: a fine-grained personal access token with **Contents: read and write** on `Nitesh000/homebrew-tap` only.
- **The cask assumes** the releases live at **github.com/Nitesh000/clipsync**, with tags `vX.Y.Z`. If the repo gets another name, change `url`, `verified` and `homepage` in the cask.
- **Manual release without CI:**

  ```sh
  shasum -a 256 ClipSync_0.3.0_universal.dmg      # put this in sha256, set version, copy to tap/Casks/clipsync.rb
  brew install --cask nitesh000/tap/clipsync         # test it
  brew audit --cask --online nitesh000/tap/clipsync  # Homebrew's checks
  ```

**Official Homebrew (`brew install --cask clipsync` with no tap)**

The cask has to be accepted into **homebrew/homebrew-cask**. As I understand their rules (check https://docs.brew.sh/Acceptable-Casks before submitting):

- **The app must be signed with a Developer ID and notarized.** Homebrew is phasing out casks that fail Gatekeeper, so an ad-hoc-signed build won't be accepted.
- **It needs notability.** For a project hosted on GitHub, roughly 30+ forks, 30+ watchers or 75+ stars. Self-submitted apps are held to this.
- **It needs a public, versioned download URL** (GitHub Releases is fine) and a stable homepage.

To submit, use the same cask file without the tap-specific comments:

```sh
brew bump-cask-pr --version X.Y.Z clipsync   # for updates, once it's in
# first submission: fork homebrew/homebrew-cask, add Casks/c/clipsync.rb, run
brew audit --cask --new --online clipsync
brew style --fix Casks/c/clipsync.rb
# then open a PR
```

Once it's accepted, Homebrew's autobump picks up new GitHub releases through `livecheck`.

---

## Android

Written by the Android side. Workflow: [`.github/workflows/release-android.yml`](../.github/workflows/release-android.yml).

### Prerequisites

| | Version | Notes |
|---|---|---|
| JDK | **17** (Temurin or Homebrew `openjdk@17`) | AGP 9 needs 17+ |
| Gradle | **9.9.3** | via the wrapper, `app/gradlew`; never install Gradle yourself |
| Android Gradle Plugin | **9.5.3** | has Kotlin built in |
| Kotlin | **2.4.21** | Compose compiler plugin, same version |
| Android SDK | platform **android-37.2** (`compileSdk 37`, minor 2), build-tools 37.0.0 | targetSdk **36**, minSdk **29** (Android 10) |

All library versions are in `app/gradle/libs.versions.toml`. The SDK location comes from `app/local.properties` (`sdk.dir=…`, git-ignored) or `ANDROID_HOME`.

### Layout

- `app/` is the Gradle project root: `settings.gradle.kts`, `gradlew`, `gradle/libs.versions.toml`.
- `app/app/` is the application module: sources in `src/main/java/dev/clipsync/…`, unit tests in `src/test`, device tests in `src/androidTest`.
- The package/applicationId is `in.thecodingant.clipsync`; debug builds add `.debug`, so both can be installed side by side. The Kotlin namespace is `dev.clipsync`, because `in` is a Kotlin keyword.

### Test and lint

```sh
cd app
./gradlew :app:testDebugUnitTest      # JVM unit tests: crypto test vectors, protocol parsing, replay window
./gradlew :app:lintRelease            # must be clean; warnings are treated as real issues
# On a connected device or emulator (not in CI by default):
./gradlew :app:connectedDebugAndroidTest   # pipeline benchmark + Wi-Fi Direct open/close
```

### Build

```sh
cd app
./gradlew :app:assembleDebug                         # app/build/outputs/apk/debug/app-debug.apk
./gradlew :app:assembleRelease :app:bundleRelease    # signed if keystore.properties exists (see below)
```

| Artifact | Path (from `app/`) | Use |
|---|---|---|
| Release APK | `app/build/outputs/apk/release/app-release.apk` (`app-release-unsigned.apk` without a keystore) | GitHub Release, for sideloading |
| Release AAB | `app/build/outputs/bundle/release/app-release.aab` | Google Play upload |
| R8 mapping | `app/build/outputs/mapping/release/mapping.txt` | Upload to Play to get readable crash traces. Keep one per release. |

Release builds are minified and resource-shrunk with R8. CI renames the artifacts to `ClipSync-<version>.apk` / `.aab`.

### Versions to bump

In `app/app/build.gradle.kts`, `defaultConfig`:
- `versionName = "0.3.0"`: shown to users; the release tag must match it (`android-v0.3.0`).
- `versionCode = 2`: an integer that **must increase on every Play upload**, even for a rebuild of the same version.

Android's version is independent of the Mac's.

### Signing

Release signing is read from `app/keystore.properties`. That file and `*.jks` are git-ignored, so nothing secret lives in the repo. Without the file, release builds come out unsigned. That's fine for CI checks, but they can't be installed.

```properties
# app/keystore.properties (local only, never commit)
storeFile=release.jks            # relative to app/
storePassword=…
keyAlias=upload
keyPassword=…
```

Create the **upload key** once and keep a safe backup (a password manager plus an offline copy). Losing it means asking Google for an upload-key reset:

```sh
keytool -genkeypair -v -keystore clipsync-upload.jks -alias upload \
  -keyalg RSA -keysize 4096 -validity 10000
base64 -i clipsync-upload.jks | pbcopy     # → the ANDROID_KEYSTORE_BASE64 secret
```

**CI secrets** (repo → Settings → Secrets and variables → Actions):

| Secret | Value |
|---|---|
| `ANDROID_KEYSTORE_BASE64` | the `.jks` file, base64-encoded |
| `ANDROID_KEYSTORE_PASSWORD` | keystore password |
| `ANDROID_KEY_ALIAS` | `upload` |
| `ANDROID_KEY_PASSWORD` | key password |
| `PLAY_SERVICE_ACCOUNT_JSON` | *(optional)* Google Play service-account JSON for automatic upload |

The workflow decodes the keystore to `app/release.jks` and writes `app/keystore.properties` at build time, then deletes both.

### Release flow (Android)

1. Bump `versionCode` and `versionName`, commit.
2. Tag `android-vX.Y.Z` (matching `versionName`) and push the tag. Android uses its own tag prefix so it can release on a different schedule from the Mac (`vX.Y.Z` tags).
3. CI runs unit tests and lint, builds the signed APK and AAB, and creates a GitHub Release "ClipSync for Android X.Y.Z" with both files plus `mapping.txt`.
4. If `PLAY_SERVICE_ACCOUNT_JSON` is set, it also uploads the AAB to the Play **internal** testing track. Promote it to production in Play Console.

### Google Play notes

- **Play App Signing:** Google holds the app-signing key, and we only hold the upload key above. Enrol when creating the app.
- **The first upload must be manual** in Play Console (the API can't create a new app). After that, CI can upload.
- **Service account for CI:** Google Cloud → create a service account → JSON key. Then in Play Console → Users and permissions, invite its email with "Release to testing tracks". Store the JSON as `PLAY_SERVICE_ACCOUNT_JSON`.
- **Store listing assets** are in `web/assets/android/`: `play-icon-512.png` (512×512, no alpha, full-bleed; Play adds the rounded mask) and `feature-graphic-1024x500.png`. Phone screenshots still need taking; see the list in ANDROID.md.
- **Console declarations** (see ANDROID.md → Play Store notes):
  - the foreground-service type `connectedDevice` declaration, which may need a short video
  - Data safety: no data collected or shared; encrypted in transit
  - content rating
  - privacy policy URL `https://clipsync.thecodingant.in/privacy`
- **Ko-fi link:** a plain external donation link with nothing unlocked by it. If Play review objects, set `buildConfigField("boolean", "SHOW_SUPPORT_LINK", "false")` in `app/app/build.gradle.kts` for the Play build.
- **Sideloaded APK vs Play:** the GitHub APK is signed with the upload key, while Play-installed copies are signed by Google's app-signing key. Android won't update one with the other, so a user switching between the two has to uninstall first. The GitHub Release notes should say so.

---

## Website

- **Source:** static HTML/CSS/JS in `web/site/` (home, `how-it-works/`, `privacy/`, `404.html`). No framework, no npm.
- **Build:** `sh web/scripts/build-site.sh` copies `web/site/` and the shared `web/assets/` into `web/_site/` (git-ignored). Add `--serve` for a preview at http://localhost:8000.
- **Check:** `python3 web/scripts/check-links.py web/_site` fails on any broken internal link or anchor.
- **Hosting:** the same build is served in two places.

  | Host | URL | Setup |
  |---|---|---|
  | Netlify | https://clipsync.thecodingant.in (the custom domain) | `netlify.toml` (repo root and `web/`) sets the build command and publish directory. Add the domain in Netlify and point DNS at it. |
  | GitHub Pages | https://nitesh000.github.io/clipsync/ | Settings → Pages → Source **GitHub Actions**; deployed by `.github/workflows/pages.yml` on pushes to `main`. |

- All links are relative, so the site works at a domain root and in a subfolder. Canonical and Open Graph URLs point at the custom domain.
- **Assets** in `assets/`:
  - `logo.svg`: the master.
  - `logo-{16,32,180,192,512,1024}.png`: favicons, apple-touch-icon, PWA and store sizes.
  - `glyph.svg`: the glyph alone, drawn in `currentColor`.
  - `mac/`: the Mac app's icons.
  - `android/`: the Android app's icons.
- The site must serve `/privacy` at https://clipsync.thecodingant.in/privacy.
