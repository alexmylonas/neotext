# Changelog

All notable changes to NeoText will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed
- Hardened command/argument handling, `http://`/`https://` URL handling, macOS bundle/entitlements configuration, and release workflow security ahead of public release.

### Added
- Added `NOTICE` (icon CC BY 3.0 attribution & non-affiliation), `SECURITY.md`, `CONTRIBUTING.md`, and `CHANGELOG.md`.

## [0.1.0] - 2026-12-10

### Added
- Native macOS `.app` wrapper written in Rust (`objc2`) that opens Finder files and `file://` links directly in Neovim.
- Multi-terminal support: Terminal, iTerm2, Ghostty (AppleScript), cmux, Kitty, WezTerm, Alacritty, Warp, and Custom Command templates (`{cmd}` / `{raw_cmd}`).
- Optional `tmux` session integration (auto-detected or named session).
- Native AppKit Preferences window (`NeoText.app` / `neotext --preferences`) backed by `NSUserDefaults` (`com.alexmylonas.neotext`).
- Neovim configuration via `$XDG_CONFIG_HOME/neotext/config` (`~/.config/neotext/config`) and `NEOTEXT_NVIM_BIN`, `NEOTEXT_NVIM_ARGS`, and `NEOTEXT_NVIM_SERVER` environment variables.
- Remote `nvim --server` reachability probe, file reuse (`--remote`), `#L<line>` / `#L<start>-<end>` / `#L<start>-L<end>` jump support, and automatic terminal fallback.
- Universal (`arm64` + `x86_64`) build script (`bundle.sh`), GitHub Actions release workflow, and Homebrew Cask (`Casks/neotext.rb`).
