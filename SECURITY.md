# Security Policy

## Supported Versions

Security fixes are provided for the latest release of NeoText:

| Version | Supported |
| --- | --- |
| `0.1.x` | Yes |

## Reporting a Vulnerability

Please do **not** report security vulnerabilities through public GitHub issues.

Instead, use GitHub's private vulnerability reporting form:

- https://github.com/alexmylonas/neotext/security/advisories/new

Please include:

- A description of the vulnerability and its potential impact.
- Exact steps to reproduce (including macOS version, terminal app, and relevant NeoText preferences or config).
- Any suggested remediation, if known.

You can expect an initial acknowledgment within 7 days. Once a fix is prepared, we will coordinate disclosure and publish an advisory and release notes crediting reporters who wish to be named.

## Security Model & Scope

NeoText is a local macOS `.app` launcher that translates Finder file-open events, `file://` URIs, and CLI arguments into Neovim invocations inside a user-selected terminal or running `nvim --server` instance.

- **Untrusted inputs (in scope):** Filenames, directory names, and URLs passed via Finder, `file://` links, or CLI arguments must not trigger shell injection, argument injection, path/NUL-byte confusion, or unexpected scheme handling.
- **Trusted local configuration:** Preferences saved in `NSUserDefaults` (`com.alexmylonas.neotext`), `~/.config/neotext/config` (or `$XDG_CONFIG_HOME/neotext/config`), `NEOTEXT_NVIM_*` environment variables, and user-authored **Custom Command** templates are treated as local user configuration that intentionally controls which binary and command NeoText runs.
- **Signing & Gatekeeper:** Official GitHub Release archives are currently ad-hoc signed (not Apple Developer ID notarized) and accompanied by `.sha256` checksums. Always verify the SHA-256 digest before removing the macOS quarantine attribute.
