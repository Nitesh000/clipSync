# Homebrew cask for ClipSync (Mac).
#
# Source of truth: mac/packaging/homebrew/clipsync.rb. The release workflow
# fills in `version` and `sha256` and copies this file to
# github.com/Nitesh000/homebrew-tap as Casks/clipsync.rb.
#
#   brew install --cask nitesh000/tap/clipsync
#
# Assumes the releases are published at github.com/Nitesh000/clipsync with
# tags like v0.1.0. Change `url`, `homepage` and `livecheck` if the repo is
# named differently.
cask "clipsync" do
  version "0.1.0"
  sha256 "REPLACE_WITH_SHA256_OF_DMG"

  url "https://github.com/Nitesh000/clipsync/releases/download/v#{version}/ClipSync_#{version}_universal.dmg",
      verified: "github.com/Nitesh000/clipsync/"
  name "ClipSync"
  desc "Shared clipboard and fast file transfer between Android and Mac"
  homepage "https://clipsync.thecodingant.in/"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on macos: ">= :ventura"

  app "ClipSync.app"
  # The command-line tool ships inside the app bundle.
  binary "#{appdir}/ClipSync.app/Contents/MacOS/clipsync"

  uninstall launchctl: "ClipSync",
            quit:      "in.thecodingant.clipsync"

  zap trash: [
    "~/Library/Application Support/ClipSync",
    "~/Library/Caches/in.thecodingant.clipsync",
    "~/Library/LaunchAgents/ClipSync.plist",
    "~/Library/Logs/ClipSync.log*",
    "~/Library/Preferences/in.thecodingant.clipsync.plist",
    "~/Library/WebKit/in.thecodingant.clipsync",
  ]
end
