# Brand and voice

## Name and identifiers

- **Product name:** ClipSync, written as one word with a capital C and S. Use "ClipSync for Mac" and "ClipSync for Android" when the platform matters.
- **Owner domain:** thecodingant.in. The bundle id and Android package are `in.thecodingant.clipsync`.
- **Fixed protocol names** (never shown to users; don't rename): `_clipsync._tcp`, `clipsync://pair`.
- **Official links** (used in both apps' About screens; keep them working):
  - Website: https://clipsync.thecodingant.in
  - Privacy policy: https://clipsync.thecodingant.in/privacy. The website **must** host this page; both apps and the Play Store listing link to it.
  - Support: https://ko-fi.com/nitesh000, labelled "Support on Ko-fi" with a heart.
- **About-screen copy (both apps):** "Free and private. No ads, no accounts, no tracking. If ClipSync saves you time, you can support its development."

## Voice

- Calm, confident, plain. It should sound like a well-made Apple or Google utility, not a developer tool.
- Talk about what the person gets, not the mechanism: "Copy on one, paste on the other", not "bidirectional clipboard synchronisation".
- Honest about trade-offs ("This Mac's internet pauses until the transfer finishes") and about numbers. Only publish measured ones; see PRODUCT.md.
- Short sentences. Use the second person ("your phone", "your Mac").
- Error messages say what happened and what to do next. No codes and no blame. For example: "Pixel is receiving another file. Try again in a moment."

## Words

| Use | Avoid |
|---|---|
| pair, paired devices | bind, register, link-up |
| Fast transfer | fastlane (internal id), hotspot mode |
| Send Files, Transfers | Drop Zone |
| Settings | Preferences, Plugins & Settings |
| feature (built-in), extension (third-party) | plugin (in user-facing copy) |
| Open at login | Launch at login, autostart |
| connected / not connected | online / offline (for devices) |
| encrypted end to end | military-grade, unbreakable |

## Logo (one logo for Mac, Android and the website)

- **Master: `assets/logo.svg`** (1024×1024), with a 1024 px PNG in `assets/logo-1024.png`. The Mac source copy is `../mac/assets/icon.svg`; keep them identical.
  - A white clipboard with two sync arrows, on a rounded-square tile.
  - The tile has a **linear gradient from top-left `#3b82f6` (blue) to bottom-right `#0d9488` (teal)**.
  - The glyph is about 51% of the tile's width.
- **Glyph only: `assets/glyph.svg`**, drawn in `currentColor`. Use it for favicons on coloured backgrounds, the website header, Android's monochrome/themed icon and its notification icon.
- **Small monochrome glyph: `assets/glyph-template.svg`**, the Mac menu-bar template (black, simplified for 22 pt).
- **Android:** the adaptive-icon foreground uses the same paths. Its background is the same gradient, and the launcher applies its own mask shape.
- Generated Mac icons are in `../mac/src-tauri/icons/`. Regenerate them with `cargo tauri icon ../mac/assets/icon.png`.
- **UI colours (Mac windows):**
  - accent `#0a84ff`
  - success `#30d158`
  - danger `#ff453a`
  - light background `#f5f5f7`, dark `#1e1e1e`
  - font: SF Pro / system
- Android colours and icons: see ANDROID.md.
