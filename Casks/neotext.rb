# Homebrew Cask for NeoText (https://github.com/alexmylonas/neotext)
#
# Installing directly from this repository as a Homebrew tap:
#   brew tap alexmylonas/neotext https://github.com/alexmylonas/neotext
#   brew install --cask neotext
#   xattr -dr com.apple.quarantine /Applications/NeoText.app
#
# (If this repository is renamed or mirrored as `homebrew-neotext`, the short
# form `brew tap alexmylonas/neotext` also works without passing the URL.)
#
# Release checklist before publishing a new version:
#   1. Push a version tag (e.g. `git tag v0.1.0 && git push origin v0.1.0`)
#      so `.github/workflows/release.yml` builds and attaches
#      `NeoText-<version>-universal.zip` and its `.sha256` file.
#   2. Update `version` and `sha256` with the 64-character SHA-256 hex digest
#      from `NeoText-<version>-universal.zip.sha256`.
#   3. Commit and push the updated `Casks/neotext.rb`.

cask "neotext" do
  version "0.1.0"
  sha256 "f34b9fd17420af058b687ef1f74f441cf1fd1f3d64677d07769d9bfd9fb10209"

  url "https://github.com/alexmylonas/neotext/releases/download/v#{version}/NeoText-#{version}-universal.zip"
  name "NeoText"
  desc "Open Finder files and file:// links in Neovim using your preferred macOS terminal"
  homepage "https://github.com/alexmylonas/neotext"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on macos: ">= :ventura"

  app "NeoText.app"

  uninstall quit: "com.alexmylonas.neotext"

  zap trash: [
    "~/.config/neotext",
    "~/Library/Caches/com.alexmylonas.neotext",
    "~/Library/Caches/NeoText",
    "~/Library/Preferences/com.alexmylonas.neotext.plist",
    "~/Library/Saved Application State/com.alexmylonas.neotext.savedState",
  ]

  caveats <<~EOS
    NeoText is ad-hoc signed (not Apple notarized).
    If macOS Gatekeeper blocks the first launch, clear the quarantine attribute:
      xattr -dr com.apple.quarantine /Applications/NeoText.app

    NeoText supports multiple macOS terminals (Terminal, iTerm2, Ghostty, cmux,
    Kitty, WezTerm, Alacritty, Warp, or a custom command) and optional tmux
    integration. Open NeoText.app directly to configure Preferences.

    Terminal, iTerm2, and Warp launch via self-cleaning .command scripts and
    Kitty, WezTerm, Alacritty, and cmux launch via CLI (no Automation permission
    required). Ghostty uses its native AppleScript dictionary; macOS will ask
    once for Automation permission for Ghostty.
  EOS
end
