# ClipSync website: source material

This folder holds everything needed to build the ClipSync website later, without digging through chat history. There's no site code yet, only content and facts.

| File | What's in it |
|---|---|
| [PRODUCT.md](PRODUCT.md) | What ClipSync is, who it's for, every feature with the benefit behind it, the speed story, the premium experience, privacy, battery, requirements, FAQ, and draft website copy |
| [HOW-IT-WORKS.md](HOW-IT-WORKS.md) | The technical story for a "How it works" or "Security" page: pairing, encryption, discovery, the transfer pipeline, Fast transfer |
| [MAC.md](MAC.md) | The Mac app: menu bar, windows, settings, permissions it asks for, CLI, extensions |
| [ANDROID.md](ANDROID.md) | The Android app (written by the Android side) |
| [BRAND.md](BRAND.md) | Name, domain, identifiers, voice and tone, words to use and avoid, assets |
| [BUILD.md](BUILD.md) | How to build, test, sign and release both apps, CI secrets, and Homebrew (tap and official cask) |
| [ci/](ci/) | Draft GitHub Actions workflows (`release-mac.yml`, `release-android.yml`) |
| [assets/](assets/) | Logo master (`logo.svg`), favicon/PWA PNG sizes, glyph, and app icons (`mac/`, `android/`) |

## Pages the website must have

- `/` home, built from PRODUCT.md
- `/privacy`: both apps link to https://clipsync.thecodingant.in/privacy
- A Ko-fi link: https://ko-fi.com/nitesh000

## Rules for this folder

- **Only verified claims go in as facts.** Every number in PRODUCT.md has a "Status" column. Anything not yet measured on real devices is marked **unverified** and must not be published as a fact until someone measures it.
- **Keep it current.** When a feature changes in either app, update the matching section here in the same change.
- **The wire protocol lives in `../mac/PROTOCOL-NOTES.md`.** Don't duplicate protocol details here beyond what a website visitor needs.

## Where the code is

- `../mac/`: the Mac app (Tauri 2 + Rust, menu bar). Start with `../mac/README.md`.
- `../app/`: the Android app.
- Product plan: `../mac/.agent/PLAN.md`.
