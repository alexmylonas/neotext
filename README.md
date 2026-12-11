# NeoText

A lightweight macOS `.app` wrapper written in Rust that opens Finder files and `file://` links directly in [Neovim](https://neovim.io/) inside your preferred macOS terminal (with optional `tmux` and `nvim --server` reuse).

## Features

- **Multi-terminal support:** Launch Neovim in **Terminal**, **iTerm2**, **Ghostty**, **cmux**, **Kitty**, **WezTerm**, **Alacritty**, **Warp**, or a **Custom Command** (`{cmd}` / `{raw_cmd}`).
- **tmux integration:** Optionally open files in a new window of a running `tmux` session (auto-detected or named), or start a new session automatically.
- **Native Preferences window:** Open `NeoText.app` directly (or run `neotext --preferences`) to configure your terminal, tmux session, Neovim invocation settings, and test-launch a session.
- **Configurable Neovim invocation:** Customize the `nvim` binary, extra CLI flags, and an optional `nvim --server` socket/address via Preferences, `~/.config/neotext/config`, or `NEOTEXT_NVIM_*` environment variables.
- **Line-number links & URI handling:** Understands `#L<line>`, `#L<start>-<end>`, and GitHub-style `#L<start>-L<end>` fragments (jumping to `<start>`, e.g., `file:///path/to/file.rs#L42`), percent-decodes `file://` and `file://localhost/` paths (spaces, UTF-8, `#` in filenames), and safely passes/quotes all arguments.
- **Zero Dock clutter:** Runs headlessly (`LSUIElement` / `Accessory` activation policy) when opening files, launching `nvim` and exiting immediately; only shows a window when Preferences is opened.
- **CLI friendly:** Can also be invoked directly from the command line with file paths, `file://` URIs, or `--preferences` (`--prefs` / `-p`).

## Requirements

- macOS 13.0 (Ventura) or later
- `nvim` available on your `$PATH`, `/opt/homebrew/bin`, `/usr/local/bin`, or configured via `NEOTEXT_NVIM_BIN`
- One of the supported macOS terminals (or a custom terminal command)
- [Rust](https://rustup.rs/) toolchain **1.85+** (edition 2024) if building from source

## Install

### GitHub Releases (Universal Binary)

Download the latest `NeoText-<version>-universal.zip` (supports both Apple Silicon `arm64` and Intel `x86_64`) from the [GitHub Releases](https://github.com/alexmylonas/neotext/releases) page, unzip it, and move `NeoText.app` into `/Applications/`.

> Releases are built automatically by `.github/workflows/release.yml` when a `v*` tag is pushed (or via `workflow_dispatch`), producing a universal zip and matching `.sha256` checksum.

### Homebrew Cask

This repository includes a Homebrew Cask definition at [`Casks/neotext.rb`](Casks/neotext.rb):

```bash
brew tap alexmylonas/neotext https://github.com/alexmylonas/neotext
brew install --cask neotext
xattr -dr com.apple.quarantine /Applications/NeoText.app
```

*(If the repository is mirrored or named `homebrew-neotext`, `brew tap alexmylonas/neotext` works without specifying the URL. Maintainers should update `version` and `sha256` in `Casks/neotext.rb` when publishing a release.)*

### Build from Source (`bundle.sh`)

```bash
./bundle.sh
rm -rf /Applications/NeoText.app && mv NeoText.app /Applications/
```

`bundle.sh` compiles the release binary, generates `AppIcon.icns` into `NeoText.app` from `assets/icon.png`, assembles `NeoText.app`, and ad-hoc signs the bundle. Additional options:

```bash
./bundle.sh --universal                    # Build arm64 + x86_64 and merge with lipo
./bundle.sh --zip [output_path]            # Package NeoText.app via ditto and print SHA-256
./bundle.sh --version 0.2.0                # Override bundled CFBundleShortVersionString (leaves Info.plist untouched)
./bundle.sh --sign-identity "Developer ID" # Sign with a specific identity (or set $CODESIGN_IDENTITY)
```

### First Launch & Permissions

- **Gatekeeper / code signing:** Local builds and GitHub Release archives are ad-hoc signed (`codesign --sign -`, not Apple notarized). If macOS Gatekeeper blocks a downloaded build on first launch, remove the quarantine attribute:
  ```bash
  xattr -dr com.apple.quarantine /Applications/NeoText.app
  ```
- **Permissions:** Terminal, iTerm2, and Warp are launched via self-cleaning `.command` scripts (`open -a`), and Kitty, WezTerm, Alacritty, and cmux are launched directly via their CLI binaries—none of these require macOS Automation (Apple Events) permission. Only **Ghostty** uses its native AppleScript dictionary (`Ghostty.sdef`) so it stays single-instance and independent; macOS will ask once for Automation permission for Ghostty.

## Configuration

### Native Preferences Window

Open **NeoText.app** directly from Finder/Spotlight, or launch Preferences from the CLI:

```bash
/Applications/NeoText.app/Contents/MacOS/neotext --preferences
```

From the Preferences window you can configure:
- **Terminal** & **Custom Command** (`{cmd}` for shell-quoted command or `{raw_cmd}` for raw command)
- **tmux** toggle and optional **tmux Session** name
- **Neovim Bin**, **Neovim Args**, and **Neovim Server**
- **Test Launch** to verify your effective configuration immediately

Settings entered in the Preferences UI are saved to `NSUserDefaults` (`com.alexmylonas.neotext`).

### Neovim Config File & Environment Variables

Neovim invocation settings can also be configured via a file or environment variables, resolved per field with the following precedence:

**Environment variables > Config file > Preferences UI (`NSUserDefaults`) > Defaults**

An explicit empty value (for example, `NEOTEXT_NVIM_SERVER=""`) overrides lower-precedence settings and clears/disables that option.

| Setting | Environment Variable | Config File Key(s) | Default | Description |
| --- | --- | --- | --- | --- |
| Binary | `NEOTEXT_NVIM_BIN` | `NVIM_BIN`, `NEOTEXT_NVIM_BIN` | `nvim` | Binary name or path (supports `~/`). Searches `$PATH`, `/opt/homebrew/bin`, `/usr/local/bin`. |
| Extra Args | `NEOTEXT_NVIM_ARGS` | `NVIM_ARGS`, `NEOTEXT_NVIM_ARGS` | *(empty)* | Extra CLI flags passed before `+<line>` and target files (shell-word split with quote/escape support). |
| Remote Server | `NEOTEXT_NVIM_SERVER` | `NVIM_SERVER`, `NEOTEXT_NVIM_SERVER` | *(empty)* | `nvim --listen` socket path or TCP address (supports `~/`, e.g., `~/.cache/nvim/server.sock` or `127.0.0.1:6666`). |

#### Config File Location & Format

NeoText reads `$XDG_CONFIG_HOME/neotext/config` (falling back to `~/.config/neotext/config` when `XDG_CONFIG_HOME` is unset or empty). Keys are case-insensitive, `#` comments and optional `export ` prefixes are supported, and values may be unquoted or single/double-quoted:

```sh
# ~/.config/neotext/config
NVIM_BIN=/opt/homebrew/bin/nvim
NVIM_ARGS="--clean -c 'set wrap'"
NVIM_SERVER=~/.cache/nvim/server.sock
```

#### Remote `nvim --server` Reuse & Fallback

When `nvim_server` is set and one or more files are opened:
1. NeoText probes server reachability with `nvim --server <addr> --remote-expr 1`.
2. If reachable, it opens the files via `nvim --server <addr> --remote <files...>` (resolving relative paths against the current working directory) and, if the first target includes a `#L<line>`, `#L<start>-<end>`, or GitHub-style `#L<start>-L<end>` fragment, jumps to `<start>` via `--remote-send "<C-\><C-N>:<line><CR>"`.
3. If the server is unreachable, unconfigured, or no files are passed (e.g., **Test Launch**), NeoText falls back cleanly to launching `nvim` (with your configured binary and extra args) inside your selected tmux/terminal.

## Set as Default Editor

### Via Finder

1. Select a file (e.g., `.txt`, `.md`, `.rs`) and press `⌘I` (**Get Info**).
2. Under **Open with:**, choose **NeoText**.
3. Click **Change All…** to apply to that file type.

### Via `duti`

```bash
brew install duti
duti -s com.alexmylonas.neotext public.plain-text all
duti -s com.alexmylonas.neotext public.source-code all
```

> **Warning:** Only bind specific text/code UTIs such as `public.plain-text` and `public.source-code`. Do **not** bind `public.text`, `public.html`, `public.xml`, `public.data`, or `http`/`https`—macOS couples `public.html` and `public.xhtml` (subtypes of `public.text` and `public.xml`) with the system **Default web browser** setting, which can cause macOS to route web links to NeoText. If that ever happens, reset **System Settings → Desktop & Dock → Default web browser** to your preferred browser.

## Uninstall / Reset

If you installed via Homebrew Cask:

```bash
brew uninstall --cask --zap neotext
```

If you installed manually (or want to reset NeoText's local state):

```bash
rm -rf /Applications/NeoText.app
defaults delete com.alexmylonas.neotext
rm -rf ~/Library/Caches/NeoText ~/Library/Caches/com.alexmylonas.neotext \
       ~/Library/Saved\ Application\ State/com.alexmylonas.neotext.savedState
# Optional: remove your manual Neovim config file
rm -rf ~/.config/neotext
```

## Development

Run the unit tests:

```bash
cargo test --locked
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for formatting, linting, and bundling guidelines, [SECURITY.md](SECURITY.md) for vulnerability reporting, and [CHANGELOG.md](CHANGELOG.md) for release history.

## License

MIT — see [LICENSE](LICENSE).

### Icon Attribution & Non-Affiliation

The application icon (`assets/icon.png` and the generated `AppIcon.icns`) is adapted from the [Neovim](https://neovim.io/) logo created by Jason Long and licensed under [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/). It is excluded from the MIT License grant — see [NOTICE](NOTICE) for details. NeoText is an independent open-source project and is not affiliated with, endorsed by, or sponsored by the Neovim project.
