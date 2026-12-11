# Contributing to NeoText

Thanks for your interest in contributing to NeoText!

## Prerequisites

- macOS 13.0 (Ventura) or later
- [Rust](https://rustup.rs/) **1.85+** (edition 2024)
- Xcode Command Line Tools (`xcode-select --install`) for `lipo`, `codesign`, `sips`, and `PlistBuddy`
- `nvim` installed locally for manual end-to-end testing

## Local Development Checks

Before opening a pull request, run the standard verification checks:

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- -W clippy::all
cargo test --locked
```

To build and test the macOS `.app` bundle locally:

```bash
./bundle.sh
```

For universal builds (`arm64` + `x86_64`), ensure both Rust targets are installed:

```bash
rustup target add aarch64-apple-darwin x86_64-apple-darwin
./bundle.sh --universal
```

## Pull Request Guidelines

- Keep changes focused and include unit tests for new behavior or bug fixes (especially URI parsing, shell quoting/escaping, config parsing, and command construction).
- Do not commit generated artifacts (`NeoText.app`, `assets/AppIcon.icns`, `*.zip`, `*.sha256`, `*.local.sh`, `.DS_Store`).
- Update `README.md` and `CHANGELOG.md` (`[Unreleased]`) when changing user-facing behavior, configuration options, or installation steps.

## Security & Licensing

- Report security vulnerabilities privately following [SECURITY.md](SECURITY.md).
- By contributing source code, you agree that your contributions will be licensed under the MIT License ([LICENSE](LICENSE)). See [NOTICE](NOTICE) for icon attribution terms.
