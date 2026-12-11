use std::borrow::Cow;
use std::error::Error;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{msg_send, sel};
use objc2_foundation::{NSArray, NSBundle, NSString, NSURL};

use crate::config::{expand_tilde, split_shell_words};
use crate::prefs::{
    BUNDLE_IDENTIFIER, Preferences, TerminalApp, find_cli_binary, is_executable,
    resolve_nvim_binary, valid_home_dir,
};

const OPEN_BIN: &str = "/usr/bin/open";
const OSASCRIPT_BIN: &str = "/usr/bin/osascript";
const SYSTEM_SAFARI_APP: &str = "/System/Applications/Safari.app";
const ENV_FORWARDING_URL: &str = "NEOTEXT_FORWARDING_URL";
const REMOTE_NVIM_TIMEOUT: Duration = Duration::from_secs(2);
const POSIX_EXEC_SHIM: &str = r#"PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" exec "$@""#;

static SCRIPT_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Result of classifying incoming targets (from CLI or macOS `openURLs:`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClassifiedTargets {
    pub file_targets: Vec<String>,
    pub web_urls: Vec<String>,
    pub rejected: Vec<String>,
}

fn strip_ascii_prefix_ignore_case<'a>(s: &'a str, prefix: &[u8]) -> Option<&'a str> {
    let bytes = s.as_bytes();
    if bytes.len() >= prefix.len() && bytes[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// Returns `true` if `arg` is an `http://` or `https://` URL (case-insensitive)
/// with a non-empty host/authority and no embedded NUL bytes.
pub fn is_web_url(arg: &str) -> bool {
    if arg.contains('\0') {
        return false;
    }
    let Some(rest) = strip_ascii_prefix_ignore_case(arg, b"http://")
        .or_else(|| strip_ascii_prefix_ignore_case(arg, b"https://"))
    else {
        return false;
    };
    !rest.is_empty()
        && !rest.starts_with('/')
        && !rest.chars().next().is_some_and(char::is_whitespace)
}

fn starts_with_file_scheme(arg: &str) -> bool {
    strip_ascii_prefix_ignore_case(arg, b"file://").is_some()
}

/// Classifies incoming targets into file targets for Neovim, web URLs
/// (`http://`/`https://`) that must be opened by the system browser instead of
/// Neovim, and rejected/unsafe targets.
///
/// When `from_macos_url_event` is `true` (targets received via AppKit
/// `application:openURLs:`), any scheme other than `file://`, `http://`, or
/// `https://` is rejected so remote/unknown URL schemes are never passed to
/// Neovim.
pub fn classify_targets(targets: &[String], from_macos_url_event: bool) -> ClassifiedTargets {
    let mut classified = ClassifiedTargets::default();

    for target in targets {
        if target.contains('\0') {
            classified.rejected.push(target.clone());
            continue;
        }

        if is_web_url(target) {
            if !from_macos_url_event && Path::new(target).exists() {
                classified.file_targets.push(target.clone());
            } else {
                classified.web_urls.push(target.clone());
            }
            continue;
        }

        if starts_with_file_scheme(target) {
            if split_target_and_line(target).is_some() {
                classified.file_targets.push(target.clone());
            } else {
                classified.rejected.push(target.clone());
            }
            continue;
        }

        if from_macos_url_event {
            classified.rejected.push(target.clone());
            continue;
        }

        classified.file_targets.push(target.clone());
    }

    classified
}

/// Processes a batch of incoming targets (from CLI or macOS `application:openURLs:`):
/// - `http://` / `https://` URLs are forwarded to the system's default browser
///   (only when NeoText is not itself registered as their default handler).
/// - Valid file targets are opened in Neovim using `prefs`.
/// - Rejected targets (invalid `file://` authorities, NUL bytes, or non-file/web
///   URLs from LaunchServices) are never passed to Neovim.
pub fn open_targets_with_prefs(
    targets: &[String],
    prefs: &Preferences,
    from_macos_url_event: bool,
) -> Result<(), Box<dyn Error>> {
    let classified = classify_targets(targets, from_macos_url_event);
    let mut errors: Vec<String> = Vec::new();

    for bad in &classified.rejected {
        errors.push(format!("Refused unsupported or unsafe target: {bad}"));
    }

    for url in &classified.web_urls {
        if let Err(err) = open_web_url(url) {
            errors.push(err.to_string());
        }
    }

    if !classified.file_targets.is_empty()
        && let Err(err) = launch_nvim_with_prefs(&classified.file_targets, prefs)
    {
        errors.push(err.to_string());
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; ").into())
    }
}

fn check_web_url_forwarding_guard(
    url_str: &str,
    forwarding_env_set: bool,
) -> Result<(), Box<dyn Error>> {
    if !is_web_url(url_str) {
        return Err(format!("Not a valid http/https URL: {url_str}").into());
    }
    if forwarding_env_set {
        return Err(format!(
            "Refusing to forward web URL recursively ({ENV_FORWARDING_URL} is set): {url_str}"
        )
        .into());
    }
    Ok(())
}

/// Forwards an `http://` or `https://` URL to macOS's default browser, falling
/// back through non-NeoText browser candidates if LaunchServices has NeoText
/// registered for the URL (preventing infinite recursion).
pub fn open_web_url(url_str: &str) -> Result<(), Box<dyn Error>> {
    check_web_url_forwarding_guard(url_str, std::env::var_os(ENV_FORWARDING_URL).is_some())?;

    let handler_app = resolve_non_self_handler_for_url(url_str)?;
    let status = Command::new(OPEN_BIN)
        .env(ENV_FORWARDING_URL, "1")
        .arg("-a")
        .arg(&handler_app)
        .args(["-u", url_str])
        .status()?;

    if !status.success() {
        return Err(format!(
            "Failed to open web URL {url_str} with {} (exit status {status})",
            handler_app.display()
        )
        .into());
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HandlerCandidate {
    path: PathBuf,
    bundle_id: Option<String>,
}

fn opposite_web_scheme_probe(url_str: &str) -> &'static str {
    if strip_ascii_prefix_ignore_case(url_str, b"http://").is_some() {
        "https://example.com"
    } else {
        "http://example.com"
    }
}

fn app_url_to_candidate(app_url: &NSURL) -> Option<HandlerCandidate> {
    let path_ns = app_url.path()?;
    let path = PathBuf::from(path_ns.to_string());
    let bundle_id = NSBundle::bundleWithURL(app_url)
        .and_then(|b| b.bundleIdentifier())
        .map(|s| s.to_string());
    Some(HandlerCandidate { path, bundle_id })
}

fn query_default_handler(ws: *mut AnyObject, ns_url: &NSURL) -> Option<HandlerCandidate> {
    let app_url: Option<Retained<NSURL>> =
        unsafe { msg_send![ws, URLForApplicationToOpenURL: ns_url] };
    app_url.as_deref().and_then(app_url_to_candidate)
}

fn query_all_handlers(ws: *mut AnyObject, ns_url: &NSURL) -> Vec<HandlerCandidate> {
    let supported: bool =
        unsafe { msg_send![ws, respondsToSelector: sel!(URLsForApplicationsToOpenURL:)] };
    if !supported {
        return Vec::new();
    }
    let app_urls: Option<Retained<NSArray<NSURL>>> =
        unsafe { msg_send![ws, URLsForApplicationsToOpenURL: ns_url] };
    let Some(app_urls) = app_urls else {
        return Vec::new();
    };
    (0..app_urls.count())
        .filter_map(|i| app_url_to_candidate(&app_urls.objectAtIndex(i)))
        .collect()
}

/// Returns `true` if macOS currently has NeoText registered as the default
/// handler for `http://` or `https://` web URLs.
///
/// Safely returns `false` when `NSWorkspace` is unavailable or returns no
/// handler (for example in headless/sandboxed test environments).
pub fn is_registered_as_default_web_browser() -> bool {
    let Some(ws_cls) = AnyClass::get(c"NSWorkspace") else {
        return false;
    };
    let ws: *mut AnyObject = unsafe { msg_send![ws_cls, sharedWorkspace] };
    if ws.is_null() {
        return false;
    }

    let main_bundle = NSBundle::mainBundle();
    let self_bundle_id = main_bundle.bundleIdentifier().map(|s| s.to_string());
    let self_bundle_path = main_bundle
        .bundleURL()
        .path()
        .map(|s| PathBuf::from(s.to_string()));

    let mut handlers = Vec::with_capacity(2);
    for probe in ["http://example.com", "https://example.com"] {
        let ns_str = NSString::from_str(probe);
        if let Some(ns_url) = NSURL::URLWithString(&ns_str) {
            handlers.push(query_default_handler(ws, &ns_url));
        }
    }

    any_handler_is_self(
        &handlers,
        self_bundle_path.as_deref(),
        self_bundle_id.as_deref(),
    )
}

fn any_handler_is_self(
    handlers: &[Option<HandlerCandidate>],
    self_bundle_path: Option<&Path>,
    self_bundle_id: Option<&str>,
) -> bool {
    handlers.iter().flatten().any(|candidate| {
        check_handler_not_self(
            &candidate.path,
            candidate.bundle_id.as_deref(),
            self_bundle_path,
            self_bundle_id,
        )
        .is_err()
    })
}

/// Resolves a non-NeoText macOS web browser for `url_str` using a 4-tier
/// fallback chain:
/// 1. Default handler for `url_str` (`URLForApplicationToOpenURL:`).
/// 2. Default handler for the opposite web scheme (`https://example.com` when
///    `url_str` is `http://`, or vice versa) to recover the user's real default
///    browser when only `http` is misbound in LaunchServices.
/// 3. All registered handlers (`URLsForApplicationsToOpenURL:`) for
///    `https://example.com` and `url_str`, skipping NeoText.
/// 4. System Safari (`/System/Applications/Safari.app`) if present on disk.
fn resolve_non_self_handler_for_url(url_str: &str) -> Result<PathBuf, Box<dyn Error>> {
    let ns_str = NSString::from_str(url_str);
    let Some(ns_url) = NSURL::URLWithString(&ns_str) else {
        return Err(format!("Invalid URL: {url_str}").into());
    };

    let main_bundle = NSBundle::mainBundle();
    let self_bundle_id = main_bundle.bundleIdentifier().map(|s| s.to_string());
    let self_bundle_path = main_bundle
        .bundleURL()
        .path()
        .map(|s| PathBuf::from(s.to_string()));

    let mut candidates = Vec::new();

    if let Some(ws_cls) = AnyClass::get(c"NSWorkspace") {
        let ws: *mut AnyObject = unsafe { msg_send![ws_cls, sharedWorkspace] };
        if !ws.is_null() {
            // Tier 1: exact URL default handler.
            if let Some(candidate) = query_default_handler(ws, &ns_url) {
                candidates.push(candidate);
            }

            // Tier 2: opposite web-scheme default handler.
            let opposite_str = NSString::from_str(opposite_web_scheme_probe(url_str));
            if let Some(opposite_url) = NSURL::URLWithString(&opposite_str)
                && let Some(candidate) = query_default_handler(ws, &opposite_url)
            {
                candidates.push(candidate);
            }

            // Tier 3: all registered handlers for https:// and the exact URL.
            let https_str = NSString::from_str("https://example.com");
            if let Some(https_url) = NSURL::URLWithString(&https_str) {
                candidates.extend(query_all_handlers(ws, &https_url));
            }
            candidates.extend(query_all_handlers(ws, &ns_url));
        }
    }

    // Tier 4: built-in macOS Safari fallback.
    let safari_path = PathBuf::from(SYSTEM_SAFARI_APP);
    if safari_path.is_dir() {
        candidates.push(HandlerCandidate {
            path: safari_path,
            bundle_id: Some("com.apple.Safari".to_string()),
        });
    }

    select_non_self_handler(
        &candidates,
        self_bundle_path.as_deref(),
        self_bundle_id.as_deref(),
    )
    .ok_or_else(|| {
        format!(
            "Refusing to open {url_str}: no non-NeoText web browser could be resolved. \
             Reset your Default web browser in System Settings -> Desktop & Dock."
        )
        .into()
    })
}

/// Selects the first candidate handler in priority order that is not NeoText
/// itself (verified by both canonical bundle path and bundle identifier).
fn select_non_self_handler(
    candidates: &[HandlerCandidate],
    self_bundle_path: Option<&Path>,
    self_bundle_id: Option<&str>,
) -> Option<PathBuf> {
    candidates.iter().find_map(|candidate| {
        check_handler_not_self(
            &candidate.path,
            candidate.bundle_id.as_deref(),
            self_bundle_path,
            self_bundle_id,
        )
        .ok()
        .map(|()| candidate.path.clone())
    })
}

/// Verifies that the resolved macOS handler for a web URL is not NeoText
/// itself (by bundle identifier or canonical bundle path) to prevent infinite
/// LaunchServices recursion.
fn check_handler_not_self(
    handler_path: &Path,
    handler_bundle_id: Option<&str>,
    self_bundle_path: Option<&Path>,
    self_bundle_id: Option<&str>,
) -> Result<(), String> {
    if let Some(self_path) = self_bundle_path {
        let same_path = match (fs::canonicalize(handler_path), fs::canonicalize(self_path)) {
            (Ok(a), Ok(b)) => a == b,
            _ => handler_path == self_path,
        };
        if same_path {
            return Err("NeoText is registered as its default handler".to_string());
        }
    }

    if let Some(handler_id) = handler_bundle_id
        && (handler_id == BUNDLE_IDENTIFIER || self_bundle_id == Some(handler_id))
    {
        return Err(format!(
            "NeoText ({handler_id}) is registered as its default handler"
        ));
    }

    Ok(())
}

/// Launches `nvim` for `targets` using the configured `prefs`.
///
/// When `prefs.nvim_server` is configured and reachable (and `targets` is
/// non-empty), files are opened directly in the running Neovim server via
/// `--server` / `--remote` (with `--remote-send` for `#L<line>` jumps) without
/// spawning a new terminal window. Otherwise falls back cleanly to launching
/// `nvim` via tmux or the configured terminal emulator.
pub fn launch_nvim_with_prefs(
    targets: &[String],
    prefs: &Preferences,
) -> Result<(), Box<dyn Error>> {
    if try_open_in_nvim_server(targets, prefs) {
        return Ok(());
    }

    let nvim_argv = build_nvim_argv(targets, &prefs.nvim_bin, &prefs.nvim_args)?;
    let shell_cmd = build_nvim_command_with_options(targets, &prefs.nvim_bin, &prefs.nvim_args)?;
    let exec_argv = build_posix_exec_argv(&nvim_argv);

    if prefs.use_tmux {
        let win_name = window_name_for_targets(targets);
        return open_via_tmux(&exec_argv, &win_name, prefs);
    }

    open_in_selected_terminal(&exec_argv, &shell_cmd, prefs)
}

/// Wraps `arg` in POSIX single quotes, escaping embedded single quotes.
pub fn shell_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', r"'\''"))
}

/// Converts an ASCII hex digit byte to its numeric value (`0..=15`).
fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decodes `%XX` percent-encoded sequences (including multi-byte UTF-8) in a URI
/// path component, leaving malformed `%` sequences intact. Returns `None` if
/// the decoded bytes contain an embedded NUL byte (`0x00`).
fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            let decoded = (hi << 4) | lo;
            if decoded == 0 {
                return None;
            }
            out.push(decoded);
            i += 3;
            continue;
        }
        if bytes[i] == 0 {
            return None;
        }
        out.push(bytes[i]);
        i += 1;
    }
    Some(
        String::from_utf8(out)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
    )
}

/// Strips a leading `file:///` (or `file://localhost/`) URI prefix and
/// percent-decodes the path.
///
/// Rejects non-localhost `file://` authorities (e.g. `file://evil.com/...` or
/// `file://--cmd=...`) and embedded NUL bytes (`%00`) by returning `None`.
/// Plain filesystem paths without NUL bytes are returned unchanged.
pub fn parse_uri(arg: &str) -> Option<Cow<'_, str>> {
    if arg.contains('\0') {
        return None;
    }
    let Some(rest) = strip_ascii_prefix_ignore_case(arg, b"file://") else {
        return Some(Cow::Borrowed(arg));
    };

    let path = if rest.starts_with('/') {
        rest
    } else if let Some(after_host) = strip_ascii_prefix_ignore_case(rest, b"localhost")
        && after_host.starts_with('/')
    {
        after_host
    } else {
        return None;
    };

    percent_decode(path).map(Cow::Owned)
}

/// Removes any `#...` fragment/tag suffix from `arg`.
pub fn strip_tag(arg: &str) -> &str {
    let Some((cleared, _)) = arg.split_once('#') else {
        return arg;
    };
    cleared
}

/// Extracts a numeric start line from an `#L<line>` or `#L<start>-<end>`
/// fragment, returning `None` if absent or not a valid non-negative integer.
pub fn find_line_to_open(s: &str) -> Option<&str> {
    let (_, code_lines) = s.split_once("#L")?;

    let candidate = match code_lines.split_once('-') {
        Some((from_line, _)) => from_line,
        None => code_lines,
    };

    if candidate.is_empty() || !candidate.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    candidate.parse::<usize>().ok()?;
    Some(candidate)
}

/// Resolves a target argument into `(decoded_path, optional_line_number)`.
///
/// - For `file://` URIs, any `#...` fragment is stripped unconditionally (since
///   literal `#` in a `file://` URI is percent-encoded as `%23`) and only
///   `file:///...` / `file://localhost/...` without NUL bytes are accepted.
/// - For plain filesystem paths, `#L<line>` is only stripped when the literal
///   path does not exist on disk; literal `#` characters (such as `C#notes.txt`
///   or `issue#42.md`) are preserved intact.
pub fn split_target_and_line(arg: &str) -> Option<(Cow<'_, str>, Option<&str>)> {
    if arg.contains('\0') {
        return None;
    }

    if starts_with_file_scheme(arg) {
        let line = find_line_to_open(arg);
        let without_frag = strip_tag(arg);
        let path = parse_uri(without_frag)?;
        return Some((path, line));
    }

    if Path::new(arg).exists() {
        return Some((Cow::Borrowed(arg), None));
    }

    if let Some(line) = find_line_to_open(arg)
        && let Some((prefix, _)) = arg.split_once("#L")
        && !prefix.is_empty()
    {
        return Some((Cow::Borrowed(prefix), Some(line)));
    }

    Some((Cow::Borrowed(arg), None))
}

/// Builds the direct `argv` list (`[nvim_bin, extra_args..., +line?, --?, files...]`)
/// for launching Neovim.
///
/// Inserts `--` before target paths (unless `nvim_args` already contains `--`)
/// so filenames starting with `-` or `+` are never interpreted by Neovim as CLI
/// options or Ex commands.
pub fn build_nvim_argv(
    args: &[String],
    nvim_bin: &str,
    nvim_args: &str,
) -> Result<Vec<String>, Box<dyn Error>> {
    let trimmed_bin = nvim_bin.trim();
    if trimmed_bin.contains('\0') {
        return Err("Neovim binary path contains an embedded NUL byte".into());
    }

    let mut argv = Vec::new();
    if trimmed_bin.is_empty() || trimmed_bin == "nvim" {
        argv.push("nvim".to_string());
    } else {
        argv.push(expand_tilde(trimmed_bin));
    }

    let extra_args = split_shell_words(nvim_args);
    let has_double_dash = extra_args.iter().any(|a| a == "--");
    for extra in extra_args {
        if extra.contains('\0') {
            return Err("Neovim args contain an embedded NUL byte".into());
        }
        argv.push(extra);
    }

    if !args.is_empty() {
        let mut resolved_paths = Vec::with_capacity(args.len());
        let mut first_line: Option<&str> = None;

        for (idx, arg) in args.iter().enumerate() {
            let Some((path, line)) = split_target_and_line(arg) else {
                return Err(format!("Invalid or unsafe target path: {arg}").into());
            };
            if idx == 0 {
                first_line = line;
            }
            resolved_paths.push(path.into_owned());
        }

        if !has_double_dash {
            if let Some(line) = first_line {
                argv.push(format!("+{line}"));
            }
            argv.push("--".to_string());
        }
        argv.extend(resolved_paths);
    }

    Ok(argv)
}

/// Builds the POSIX shell command string to run `nvim` (with Homebrew/local
/// `PATH`), normalizing and shell-quoting all target paths, adding `+<line>` if
/// the first argument specifies a line fragment, and inserting `--` before
/// target paths.
#[cfg(test)]
pub fn build_nvim_command(args: &[String]) -> String {
    build_nvim_command_with_options(args, "", "").expect("valid test args")
}

/// Builds the POSIX shell command to run `nvim` with an optional custom binary
/// path (`nvim_bin`, defaulting to `nvim`) and optional extra CLI flags
/// (`nvim_args`, parsed with shell-word splitting and individually quoted).
pub fn build_nvim_command_with_options(
    args: &[String],
    nvim_bin: &str,
    nvim_args: &str,
) -> Result<String, Box<dyn Error>> {
    let argv = build_nvim_argv(args, nvim_bin, nvim_args)?;
    let mut parts = vec![r#"PATH="$PATH:/opt/homebrew/bin:/usr/local/bin""#.to_string()];

    let mut iter = argv.iter();
    if let Some(bin) = iter.next() {
        if bin == "nvim" {
            parts.push("nvim".to_string());
        } else {
            parts.push(shell_quote(bin));
        }
    }

    let extra_count = split_shell_words(nvim_args).len();
    for (idx, arg) in iter.enumerate() {
        // Keep unquoted `+<line>` and `--` tokens tidy when generated by NeoText.
        let is_generated_line = idx == extra_count
            && arg.starts_with('+')
            && arg.len() > 1
            && arg[1..].bytes().all(|b| b.is_ascii_digit());
        let is_generated_sep = (idx == extra_count || idx == extra_count + 1) && arg == "--";
        if is_generated_line || is_generated_sep {
            parts.push(arg.clone());
        } else {
            parts.push(shell_quote(arg));
        }
    }

    Ok(parts.join(" "))
}

/// Wraps `inner_argv` in a POSIX login shell invocation (`<posix_shell> -l -c
/// 'PATH="..." exec "$@"' neotext <inner_argv...>`) so the user's login PATH is
/// loaded while target filenames are passed directly as positional `argv`
/// parameters—never parsed by `fish`, `tcsh`, `csh`, or `nu`.
pub fn build_posix_exec_argv(inner_argv: &[String]) -> Vec<String> {
    build_posix_exec_argv_with_shell(&posix_login_shell(), inner_argv)
}

fn build_posix_exec_argv_with_shell(shell: &str, inner_argv: &[String]) -> Vec<String> {
    let mut argv = Vec::with_capacity(inner_argv.len() + 5);
    argv.push(shell.to_string());
    argv.push("-l".to_string());
    argv.push("-c".to_string());
    argv.push(POSIX_EXEC_SHIM.to_string());
    argv.push("neotext".to_string());
    argv.extend(inner_argv.iter().cloned());
    argv
}

/// Argv lists for communicating with a running Neovim `--listen` server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteNvimCommands {
    /// Lightweight liveness probe (`--server <addr> --remote-expr 1`).
    ///
    /// Neovim's `--remote` falls back to launching an interactive local `nvim`
    /// when a server is unreachable, which would hang a background subprocess.
    /// Probing with `--remote-expr 1` exits immediately with non-zero status
    /// when the server is not reachable.
    pub probe_args: Vec<String>,
    /// File-open command (`--server <addr> --remote <file1> ...`).
    ///
    /// Note: Neovim's `--remote` does not support Vim's `+{cmd}` syntax and
    /// treats all arguments after `--remote` as filenames.
    pub open_args: Vec<String>,
    /// Optional follow-up key sequence (`--server <addr> --remote-send <keys>`)
    /// to jump to `<line>` when the first target includes `#L<line>`.
    pub goto_line_args: Option<Vec<String>>,
}

/// Builds the `nvim --server` argv invocations for `server` and `targets`.
///
/// Returns `None` if `server` is blank, `targets` is empty (`--remote` requires
/// at least one file target), or any target is invalid/unsafe. Relative paths
/// are resolved against `cwd` when available so the remote server opens the
/// exact intended file regardless of its own working directory.
pub fn build_remote_nvim_commands(
    server: &str,
    targets: &[String],
    cwd: Option<&Path>,
) -> Option<RemoteNvimCommands> {
    let trimmed_server = server.trim();
    if trimmed_server.is_empty() || trimmed_server.contains('\0') || targets.is_empty() {
        return None;
    }

    let server_addr = expand_tilde(trimmed_server);
    let mut first_line: Option<&str> = None;

    let probe_args = vec![
        "--server".to_string(),
        server_addr.clone(),
        "--remote-expr".to_string(),
        "1".to_string(),
    ];

    let mut open_args = vec![
        "--server".to_string(),
        server_addr.clone(),
        "--remote".to_string(),
    ];
    for (idx, target) in targets.iter().enumerate() {
        let (decoded, line) = split_target_and_line(target)?;
        if idx == 0 {
            first_line = line;
        }
        let path = Path::new(decoded.as_ref());
        let resolved = if path.is_relative() {
            match cwd {
                Some(base) => base.join(path).to_string_lossy().into_owned(),
                None => decoded.into_owned(),
            }
        } else {
            decoded.into_owned()
        };
        open_args.push(resolved);
    }

    let goto_line_args = first_line.map(|line_num| {
        vec![
            "--server".to_string(),
            server_addr,
            "--remote-send".to_string(),
            format!(r"<C-\><C-N>:{line_num}<CR>"),
        ]
    });

    Some(RemoteNvimCommands {
        probe_args,
        open_args,
        goto_line_args,
    })
}

/// Attempts to open `targets` in the configured Neovim server (`prefs.nvim_server`).
///
/// Returns `true` if the server was reachable and opened the target file(s),
/// or `false` if remote reuse is unconfigured, `targets` is empty, the `nvim`
/// executable cannot be located, or the server is unreachable/timed out
/// (signalling the caller to fall back to launching a terminal session).
pub fn try_open_in_nvim_server(targets: &[String], prefs: &Preferences) -> bool {
    let cwd = std::env::current_dir().ok();
    let Some(cmds) = build_remote_nvim_commands(&prefs.nvim_server, targets, cwd.as_deref()) else {
        return false;
    };

    let Some(nvim_exe) = resolve_nvim_binary(&prefs.nvim_bin) else {
        return false;
    };

    if !run_nvim_remote_cmd(&nvim_exe, &cmds.probe_args) {
        return false;
    }

    if !run_nvim_remote_cmd(&nvim_exe, &cmds.open_args) {
        return false;
    }

    if let Some(line_args) = &cmds.goto_line_args {
        let _ = run_nvim_remote_cmd(&nvim_exe, line_args);
    }

    true
}

fn run_nvim_remote_cmd(nvim_exe: &Path, args: &[String]) -> bool {
    run_nvim_remote_cmd_with_timeout(nvim_exe, args, REMOTE_NVIM_TIMEOUT)
}

fn run_nvim_remote_cmd_with_timeout(nvim_exe: &Path, args: &[String], timeout: Duration) -> bool {
    let mut cmd = Command::new(nvim_exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if std::env::var_os("NVIM_LOG_FILE").is_none() {
        cmd.env("NVIM_LOG_FILE", "/dev/null");
    }

    let Ok(mut child) = cmd.spawn() else {
        return false;
    };

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Derives a sanitized short window title (e.g. filename) for tmux from the
/// first target, stripping ASCII/Unicode control characters.
fn window_name_for_targets(targets: &[String]) -> String {
    targets
        .first()
        .and_then(|arg| split_target_and_line(arg))
        .and_then(|(path, _)| {
            Path::new(path.as_ref())
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.chars().filter(|c| !c.is_control()).collect::<String>())
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "nvim".to_string())
}

fn is_posix_shell_path(shell: &str) -> bool {
    matches!(
        Path::new(shell).file_name().and_then(|n| n.to_str()),
        Some("sh" | "zsh" | "bash" | "dash" | "ksh" | "mksh" | "ash")
    )
}

/// Returns a POSIX-compatible login shell (using `$SHELL` only when it is an
/// executable POSIX shell, otherwise falling back to `/bin/zsh` or `/bin/sh`)
/// so non-POSIX shells (`fish`, `tcsh`, `csh`, `nu`) never parse our POSIX
/// command wrappers.
pub fn posix_login_shell_from(shell_env: Option<&str>) -> String {
    if let Some(shell) = shell_env.map(str::trim).filter(|s| !s.is_empty())
        && is_posix_shell_path(shell)
        && Path::new(shell).is_absolute()
        && is_executable(Path::new(shell))
    {
        return shell.to_string();
    }
    if is_executable(Path::new("/bin/zsh")) {
        "/bin/zsh".to_string()
    } else {
        "/bin/sh".to_string()
    }
}

fn posix_login_shell() -> String {
    let env_shell = std::env::var("SHELL").ok();
    posix_login_shell_from(env_shell.as_deref())
}

fn user_shell_is_posix_from(shell_env: Option<&str>) -> bool {
    shell_env
        .map(|s| is_posix_shell_path(s.trim()))
        .unwrap_or(false)
}

fn user_shell_is_posix() -> bool {
    let env_shell = std::env::var("SHELL").ok();
    user_shell_is_posix_from(env_shell.as_deref())
}

/// Expands a user-provided custom command template containing `{cmd}` or
/// `{raw_cmd}` placeholders in a single pass so substituted text (such as a
/// filename containing `{raw_cmd}`) is never re-scanned.
pub fn expand_custom_template(template: &str, shell_cmd: &str) -> Result<String, Box<dyn Error>> {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return Err("Custom terminal command is empty. Set one in NeoText Preferences.".into());
    }
    if !trimmed.contains("{cmd}") && !trimmed.contains("{raw_cmd}") {
        return Ok(format!("{trimmed} {}", shell_quote(shell_cmd)));
    }

    let quoted = shell_quote(shell_cmd);
    let mut out = String::with_capacity(trimmed.len() + quoted.len());
    let mut rest = trimmed;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("{cmd}") {
            out.push_str(&quoted);
            rest = after;
        } else if let Some(after) = rest.strip_prefix("{raw_cmd}") {
            out.push_str(shell_cmd);
            rest = after;
        } else {
            let ch = rest.chars().next().expect("non-empty str has a char");
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    Ok(out)
}

/// Opens `exec_argv` in an existing `tmux` session (focusing the chosen GUI
/// terminal), or launches a new `tmux` session inside the chosen terminal.
///
/// Passing `exec_argv` as multiple arguments after `--` makes `tmux` execute
/// the POSIX login shell directly via `execvp`, bypassing `tmux`'s
/// `default-shell` (avoiding `fish`/`tcsh`/`nu` quoting bugs).
fn open_via_tmux(
    exec_argv: &[String],
    win_name: &str,
    prefs: &Preferences,
) -> Result<(), Box<dyn Error>> {
    let tmux_bin = find_cli_binary("tmux").ok_or_else(|| {
        "tmux not found in PATH, /opt/homebrew/bin, or /usr/local/bin".to_string()
    })?;

    let session = prefs.tmux_session.trim();
    let has_running_session = if session.is_empty() {
        Command::new(&tmux_bin)
            .arg("list-sessions")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    } else {
        Command::new(&tmux_bin)
            .args(["has-session", "-t", session])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };

    if has_running_session {
        let mut cmd = Command::new(&tmux_bin);
        cmd.arg("new-window");
        if !session.is_empty() {
            cmd.args(["-t", session]);
        }
        cmd.args(["-n", win_name, "--"]).args(exec_argv);

        let status = cmd.status()?;
        if !status.success() {
            return Err(format!("tmux new-window exited with status {status}").into());
        }

        let _ = activate_terminal_app(prefs.terminal);
        return Ok(());
    }

    let tmux_argv = build_tmux_new_session_argv(&tmux_bin, session, win_name, exec_argv);
    let tmux_cmd = build_tmux_new_session_command(&tmux_bin, session, win_name, exec_argv);
    open_in_selected_terminal(&tmux_argv, &tmux_cmd, prefs)
}

fn build_tmux_new_session_argv(
    tmux_bin: &Path,
    session: &str,
    win_name: &str,
    exec_argv: &[String],
) -> Vec<String> {
    let mut argv = vec![
        tmux_bin.to_string_lossy().into_owned(),
        "new-session".to_string(),
        "-A".to_string(),
    ];
    if !session.is_empty() {
        argv.push("-s".to_string());
        argv.push(session.to_string());
    }
    argv.push("-n".to_string());
    argv.push(win_name.to_string());
    argv.push("--".to_string());
    argv.extend(exec_argv.iter().cloned());
    argv
}

fn build_tmux_new_session_command(
    tmux_bin: &Path,
    session: &str,
    win_name: &str,
    exec_argv: &[String],
) -> String {
    let mut parts = vec![
        shell_quote(&tmux_bin.to_string_lossy()),
        "new-session".to_string(),
        "-A".to_string(),
    ];
    if !session.is_empty() {
        parts.push("-s".to_string());
        parts.push(shell_quote(session));
    }
    parts.push("-n".to_string());
    parts.push(shell_quote(win_name));
    parts.push("--".to_string());
    parts.extend(exec_argv.iter().map(|arg| shell_quote(arg)));
    parts.join(" ")
}

/// Brings the configured macOS GUI terminal app to the foreground.
fn activate_terminal_app(terminal: TerminalApp) -> Result<(), Box<dyn Error>> {
    if let Some(bundle) = terminal.find_app_bundle() {
        let status = Command::new(OPEN_BIN).arg("-a").arg(bundle).status()?;
        if !status.success() {
            return Err(format!("open -a exited with status {status}").into());
        }
        return Ok(());
    }
    if let Some(app_name) = terminal.macos_app_name() {
        let status = Command::new(OPEN_BIN).arg("-a").arg(app_name).status()?;
        if !status.success() {
            return Err(format!("open -a {app_name} exited with status {status}").into());
        }
    }
    Ok(())
}

/// Dispatches `exec_argv` / `shell_cmd` to the selected terminal backend.
fn open_in_selected_terminal(
    exec_argv: &[String],
    shell_cmd: &str,
    prefs: &Preferences,
) -> Result<(), Box<dyn Error>> {
    match prefs.terminal {
        TerminalApp::Terminal => {
            open_via_command_script(TerminalApp::Terminal, "Terminal", exec_argv)
        }
        TerminalApp::ITerm2 => open_via_command_script(TerminalApp::ITerm2, "iTerm", exec_argv),
        TerminalApp::Ghostty => open_in_ghostty(exec_argv),
        TerminalApp::Cmux => open_in_cmux(exec_argv, shell_cmd),
        TerminalApp::Kitty => open_in_kitty(exec_argv),
        TerminalApp::WezTerm => open_in_wezterm(exec_argv),
        TerminalApp::Alacritty => open_in_alacritty(exec_argv),
        TerminalApp::Warp => open_via_command_script(TerminalApp::Warp, "Warp", exec_argv),
        TerminalApp::Custom => open_in_custom(&prefs.custom_command, shell_cmd),
    }
}

/// Executes `exec_argv` in any macOS terminal that natively handles `.command`
/// scripts (Terminal.app, iTerm2, Warp) via `/usr/bin/open -a`, avoiding
/// AppleScript / macOS Automation permission prompts entirely.
fn open_via_command_script(
    terminal: TerminalApp,
    fallback_app_name: &str,
    exec_argv: &[String],
) -> Result<(), Box<dyn Error>> {
    let script_path = write_temp_command_script(exec_argv)?;
    let app_arg = terminal
        .find_app_bundle()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| fallback_app_name.to_string());

    let status = Command::new(OPEN_BIN)
        .args(["-a", &app_arg])
        .arg(&script_path)
        .status()?;

    if !status.success() {
        let _ = fs::remove_file(&script_path);
        return Err(format!(
            "Failed to launch {} (exit status {status})",
            terminal.display_name()
        )
        .into());
    }
    Ok(())
}

/// Joins an `argv` slice into a POSIX-quoted command string.
fn shell_join_argv(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Executes `exec_argv` in Ghostty via LaunchServices / AppleScript
/// (`Ghostty.sdef`) so Ghostty runs as its own independent macOS app (not a
/// child process of NeoText), passing the command out-of-band via `on run argv`
/// to avoid AppleScript string interpolation.
fn open_in_ghostty(exec_argv: &[String]) -> Result<(), Box<dyn Error>> {
    let bundle = TerminalApp::Ghostty.find_app_bundle();
    let supports_applescript = bundle
        .as_ref()
        .map(|p| p.join("Contents/Resources/Ghostty.sdef").exists())
        .unwrap_or(false);

    if supports_applescript {
        let (ghostty_cmd, temp_script) = if user_shell_is_posix() {
            (shell_join_argv(exec_argv), None)
        } else {
            // Avoid any non-POSIX login shell (fish/tcsh/nu) parsing filenames.
            let script_path = write_temp_command_script(exec_argv)?;
            let cmd = format!("/bin/sh {}", shell_quote(&script_path.to_string_lossy()));
            (cmd, Some(script_path))
        };

        let status = Command::new(OSASCRIPT_BIN)
            .args([
                "-e",
                "on run argv",
                "-e",
                r#"tell application id "com.mitchellh.ghostty""#,
                "-e",
                "set cfg to new surface configuration",
                "-e",
                "set command of cfg to item 1 of argv",
                "-e",
                "new window with configuration cfg",
                "-e",
                "activate",
                "-e",
                "end tell",
                "-e",
                "end run",
                "--",
                &ghostty_cmd,
            ])
            .status()?;
        if status.success() {
            return Ok(());
        }
        if let Some(script_path) = temp_script {
            let _ = fs::remove_file(script_path);
        }
    }

    let app_arg = bundle
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Ghostty".to_string());
    let status = Command::new(OPEN_BIN)
        .args(["-na", &app_arg, "--args", "-e"])
        .args(exec_argv)
        .status()?;

    if !status.success() {
        return Err(format!("Failed to launch Ghostty (exit status {status})").into());
    }
    Ok(())
}

/// Executes `exec_argv` / `shell_cmd` in a new cmux workspace via the `cmux`
/// CLI, launching `cmux.app` first if its control socket is not yet active.
fn open_in_cmux(exec_argv: &[String], shell_cmd: &str) -> Result<(), Box<dyn Error>> {
    let bundle = TerminalApp::Cmux.find_app_bundle();
    let cmux_bin = bundle
        .as_ref()
        .map(|p| p.join("Contents/Resources/bin/cmux"))
        .filter(|p| p.exists())
        .or_else(|| find_cli_binary("cmux"))
        .ok_or_else(|| "cmux CLI not found. Install cmux.app or add `cmux` to PATH.".to_string())?;

    let sock_path = Path::new("/tmp/cmux.sock");
    if !sock_path.exists() {
        let _ = activate_terminal_app(TerminalApp::Cmux);
        for _ in 0..30 {
            if sock_path.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    // For non-POSIX shells (fish/tcsh/csh/nu), run via a private `/bin/sh`
    // script so filenames are never parsed by the workspace's interactive shell.
    let (cmux_cmd, temp_script) = if user_shell_is_posix() {
        (shell_cmd.to_string(), None)
    } else {
        let script_path = write_temp_command_script(exec_argv)?;
        let cmd = format!("/bin/sh {}", shell_quote(&script_path.to_string_lossy()));
        (cmd, Some(script_path))
    };

    let status = Command::new(&cmux_bin)
        .args(["new-workspace", "--command", &cmux_cmd])
        .status()?;

    if !status.success() {
        if let Some(script_path) = temp_script {
            let _ = fs::remove_file(script_path);
        }
        return Err(format!("cmux new-workspace exited with status {status}").into());
    }

    let _ = activate_terminal_app(TerminalApp::Cmux);
    Ok(())
}

/// Executes `exec_argv` in Kitty via LaunchServices (`/usr/bin/open -na`) so
/// Kitty runs as its own independent macOS app (not a child process of NeoText).
fn open_in_kitty(exec_argv: &[String]) -> Result<(), Box<dyn Error>> {
    let app_arg = TerminalApp::Kitty
        .find_app_bundle()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "kitty".to_string());

    let status = Command::new(OPEN_BIN)
        .args(["-na", &app_arg, "--args"])
        .args(exec_argv)
        .status()?;
    if status.success() {
        return Ok(());
    }

    let kitty_bin = find_cli_binary("kitty")
        .ok_or_else(|| format!("Failed to launch Kitty (exit status {status})"))?;
    let mut child = Command::new(kitty_bin)
        .args(exec_argv)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Executes `exec_argv` in WezTerm, reusing a running WezTerm instance via
/// `wezterm cli spawn --new-window` when available.
fn open_in_wezterm(exec_argv: &[String]) -> Result<(), Box<dyn Error>> {
    let bundle = TerminalApp::WezTerm.find_app_bundle();
    let wezterm_bin = bundle
        .as_ref()
        .map(|p| p.join("Contents/MacOS/wezterm"))
        .filter(|p| p.exists())
        .or_else(|| find_cli_binary("wezterm"));

    if let Some(bin) = wezterm_bin {
        let spawned = Command::new(&bin)
            .args(["cli", "spawn", "--new-window", "--"])
            .args(exec_argv)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        if spawned {
            let _ = activate_terminal_app(TerminalApp::WezTerm);
            return Ok(());
        }
    }

    let app_arg = bundle
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "WezTerm".to_string());
    let status = Command::new(OPEN_BIN)
        .args(["-na", &app_arg, "--args", "start", "--"])
        .args(exec_argv)
        .status()?;

    if !status.success() {
        return Err(format!("Failed to launch WezTerm (exit status {status})").into());
    }
    Ok(())
}

/// Executes `exec_argv` in Alacritty, reusing an existing Alacritty instance
/// via `alacritty msg create-window` when available.
fn open_in_alacritty(exec_argv: &[String]) -> Result<(), Box<dyn Error>> {
    let bundle = TerminalApp::Alacritty.find_app_bundle();
    let alacritty_bin = bundle
        .as_ref()
        .map(|p| p.join("Contents/MacOS/alacritty"))
        .filter(|p| p.exists())
        .or_else(|| find_cli_binary("alacritty"));

    if let Some(bin) = alacritty_bin {
        let created = Command::new(&bin)
            .args(["msg", "create-window", "-e"])
            .args(exec_argv)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        if created {
            let _ = activate_terminal_app(TerminalApp::Alacritty);
            return Ok(());
        }
    }

    let app_arg = bundle
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Alacritty".to_string());
    let status = Command::new(OPEN_BIN)
        .args(["-na", &app_arg, "--args", "-e"])
        .args(exec_argv)
        .status()?;

    if !status.success() {
        return Err(format!("Failed to launch Alacritty (exit status {status})").into());
    }
    Ok(())
}

/// Executes `shell_cmd` using a user-supplied shell command template via POSIX
/// `/bin/sh -c`.
fn open_in_custom(template: &str, shell_cmd: &str) -> Result<(), Box<dyn Error>> {
    let expanded = expand_custom_template(template, shell_cmd)?;
    let status = Command::new("/bin/sh").args(["-c", &expanded]).status()?;
    if !status.success() {
        return Err(format!("Custom command exited with status {status}").into());
    }
    Ok(())
}

fn ensure_private_script_dir() -> Result<PathBuf, Box<dyn Error>> {
    if let Some(home) = valid_home_dir() {
        let cache_dir = home.join("Library/Caches/NeoText");
        if DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&cache_dir)
            .is_ok()
        {
            let _ = fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o700));
            return Ok(cache_dir);
        }
    }
    Ok(std::env::temp_dir())
}

fn write_temp_command_script(exec_argv: &[String]) -> Result<PathBuf, Box<dyn Error>> {
    let dir = ensure_private_script_dir()?;
    write_temp_command_script_in(&dir, exec_argv)
}

fn write_temp_command_script_in(
    dir: &Path,
    exec_argv: &[String],
) -> Result<PathBuf, Box<dyn Error>> {
    if exec_argv.is_empty() {
        return Err("Refusing to write empty launch script".into());
    }
    if exec_argv.iter().any(|arg| arg.contains('\0')) {
        return Err("Launch arguments contain an embedded NUL byte".into());
    }

    let exec_line = shell_join_argv(exec_argv);
    let pid = std::process::id();

    for _ in 0..16 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = SCRIPT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("open-nvim-{pid}-{nanos}-{seq}.command"));

        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&path)
        {
            Ok(mut file) => {
                let content = format!(
                    "#!/bin/sh\nrm -f {}\nexec {exec_line}\n",
                    shell_quote(&path.to_string_lossy()),
                );
                file.write_all(content.as_bytes())?;
                file.sync_all()?;
                return Ok(path);
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    }

    Err("Unable to allocate unique temporary command script path".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_line_to_open_valid() {
        assert_eq!(find_line_to_open("filename.txt"), None);
        assert_eq!(find_line_to_open("filename.txt#a"), None);
        assert_eq!(find_line_to_open("filename.txt#1"), None);
        assert_eq!(find_line_to_open("filename.txt#L+50"), None);
        assert_eq!(find_line_to_open("filename.txt#L-5"), None);
        assert_eq!(find_line_to_open("filename.txt#L50"), Some("50"));
        assert_eq!(find_line_to_open("filename.txt#L50-L51"), Some("50"));
    }

    #[test]
    fn parse_uri_handles_valid_files_and_rejects_unsafe_uris() {
        assert_eq!(parse_uri("/tmp/my-file").as_deref(), Some("/tmp/my-file"));
        assert_eq!(
            parse_uri("/tmp/100%20literal.txt").as_deref(),
            Some("/tmp/100%20literal.txt")
        );
        assert_eq!(
            parse_uri("file:///tmp/my-file").as_deref(),
            Some("/tmp/my-file")
        );
        assert_eq!(
            parse_uri("file:///tmp/my%20file%231.txt").as_deref(),
            Some("/tmp/my file#1.txt")
        );
        assert_eq!(
            parse_uri("file:///tmp/caf%C3%A9.txt").as_deref(),
            Some("/tmp/café.txt")
        );
        assert_eq!(
            parse_uri("file://localhost/tmp/my%20file.txt").as_deref(),
            Some("/tmp/my file.txt")
        );
        assert_eq!(
            parse_uri("FILE://LOCALHOST/tmp/case.txt").as_deref(),
            Some("/tmp/case.txt")
        );

        // Non-localhost file:// authorities and NUL bytes must be rejected.
        assert_eq!(parse_uri("file://evil.com/etc/passwd"), None);
        assert_eq!(parse_uri("file://--cmd=!id"), None);
        assert_eq!(parse_uri("file://+!id"), None);
        assert_eq!(parse_uri("file://localhost"), None);
        assert_eq!(parse_uri("file:///tmp/foo%00bar.txt"), None);
        assert_eq!(parse_uri("/tmp/foo\0bar.txt"), None);

        // Multi-byte UTF-8 paths straddling byte offsets 7, 8, and 9 must never panic.
        assert_eq!(parse_uri("/Users/é.txt").as_deref(), Some("/Users/é.txt"));
        assert_eq!(
            parse_uri("/Users/日本語/a.txt").as_deref(),
            Some("/Users/日本語/a.txt")
        );
        assert_eq!(parse_uri("日本語.txt").as_deref(), Some("日本語.txt"));
        assert_eq!(parse_uri("file://a日本語.txt"), None);
        assert_eq!(
            parse_uri("file:///Users/日本語/é.txt").as_deref(),
            Some("/Users/日本語/é.txt")
        );
    }

    #[test]
    fn utf8_paths_straddling_scheme_lengths_do_not_panic_in_classification() {
        let inputs = vec![
            "/Users/é.txt".to_string(),
            "/Users/日本語/a.txt".to_string(),
            "日本語.txt".to_string(),
            "file://a日本語.txt".to_string(),
            "http://éxample.com".to_string(),
            "https://日本語.jp/path".to_string(),
        ];

        assert!(!is_web_url("/Users/é.txt"));
        assert!(!is_web_url("/Users/日本語/a.txt"));
        assert!(!is_web_url("日本語.txt"));
        assert!(!is_web_url("file://a日本語.txt"));
        assert!(is_web_url("http://éxample.com"));
        assert!(is_web_url("https://日本語.jp/path"));

        let classified = classify_targets(&inputs, false);
        assert_eq!(
            classified.file_targets,
            vec!["/Users/é.txt", "/Users/日本語/a.txt", "日本語.txt"]
        );
        assert_eq!(
            classified.web_urls,
            vec!["http://éxample.com", "https://日本語.jp/path"]
        );
        assert_eq!(classified.rejected, vec!["file://a日本語.txt"]);
    }

    #[test]
    fn strip_tag_from_string() {
        assert_eq!(strip_tag("/tmp/my-file"), "/tmp/my-file");
        assert_eq!(strip_tag("/tmp/my-file#abc"), "/tmp/my-file");
        assert_eq!(strip_tag("/tmp/my-file#123"), "/tmp/my-file");
    }

    #[test]
    fn split_target_preserves_plain_hash_filenames_and_handles_line_fragments() {
        // Plain paths with literal `#` (not `#L<digits>`) are NOT truncated.
        assert_eq!(
            split_target_and_line("/tmp/C#notes.txt"),
            Some((Cow::Borrowed("/tmp/C#notes.txt"), None))
        );
        assert_eq!(
            split_target_and_line("/tmp/issue#42.md"),
            Some((Cow::Borrowed("/tmp/issue#42.md"), None))
        );

        // Non-existent plain path with `#L42` strips the line fragment.
        assert_eq!(
            split_target_and_line("/tmp/neotext-nonexistent-file.rs#L42-L50"),
            Some((
                Cow::Borrowed("/tmp/neotext-nonexistent-file.rs"),
                Some("42")
            ))
        );

        // An existing file whose literal name contains `#L42` is kept intact.
        let dir = make_temp_test_dir("hash-exists");
        let literal_hash_file = dir.join("notes#L42");
        fs::write(&literal_hash_file, "hello").unwrap();
        let literal_str = literal_hash_file.to_string_lossy().into_owned();
        assert_eq!(
            split_target_and_line(&literal_str),
            Some((Cow::Borrowed(literal_str.as_str()), None))
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn classify_targets_separates_http_https_and_rejects_unsafe_urls() {
        assert!(is_web_url("http://example.com"));
        assert!(is_web_url("https://example.com/path?a=1#frag"));
        assert!(is_web_url("HTTPS://EXAMPLE.COM"));
        assert!(!is_web_url("http://"));
        assert!(!is_web_url("https:///no-host"));
        assert!(!is_web_url("file:///tmp/a.txt"));
        assert!(!is_web_url("/tmp/http-notes.txt"));
        assert!(!is_web_url("http://example.com/\0bad"));

        let inputs = vec![
            "http://example.com/docs".to_string(),
            "https://github.com/alexmylonas/neotext".to_string(),
            "file:///tmp/my%20file.rs#L10".to_string(),
            "file://--cmd=!id".to_string(),
            "scp://evil.com/file".to_string(),
            "mailto:user@example.com".to_string(),
        ];

        let from_macos = classify_targets(&inputs, true);
        assert_eq!(
            from_macos.web_urls,
            vec![
                "http://example.com/docs",
                "https://github.com/alexmylonas/neotext",
            ]
        );
        assert_eq!(
            from_macos.file_targets,
            vec!["file:///tmp/my%20file.rs#L10"]
        );
        assert_eq!(
            from_macos.rejected,
            vec![
                "file://--cmd=!id",
                "scp://evil.com/file",
                "mailto:user@example.com",
            ]
        );

        // From CLI, http/https URLs are still classified as web URLs (never passed to nvim).
        let cli_inputs = vec![
            "http://localhost:3000/test".to_string(),
            "https://example.org".to_string(),
            "src/main.rs".to_string(),
            "file://evil.com/bad".to_string(),
        ];
        let from_cli = classify_targets(&cli_inputs, false);
        assert_eq!(
            from_cli.web_urls,
            vec!["http://localhost:3000/test", "https://example.org"]
        );
        assert_eq!(from_cli.file_targets, vec!["src/main.rs"]);
        assert_eq!(from_cli.rejected, vec!["file://evil.com/bad"]);
    }

    #[test]
    fn check_handler_not_self_prevents_web_url_recursion() {
        let safari = Path::new("/System/Applications/Safari.app");
        let neotext = Path::new("/Applications/NeoText.app");

        assert!(
            check_handler_not_self(
                safari,
                Some("com.apple.Safari"),
                Some(neotext),
                Some(BUNDLE_IDENTIFIER),
            )
            .is_ok()
        );

        // Matching bundle ID must be rejected.
        assert!(
            check_handler_not_self(
                Path::new("/Users/alice/Applications/NeoText.app"),
                Some(BUNDLE_IDENTIFIER),
                Some(neotext),
                Some(BUNDLE_IDENTIFIER),
            )
            .is_err()
        );

        // Matching bundle path must be rejected even if bundle ID is missing.
        assert!(check_handler_not_self(neotext, None, Some(neotext), None).is_err());

        // Non-web URL passed to open_web_url is rejected immediately.
        assert!(open_web_url("file:///tmp/a.txt").is_err());
        assert!(open_web_url("javascript:alert(1)").is_err());

        // NEOTEXT_FORWARDING_URL recursion guard refuses forwarding even for valid URLs.
        assert!(check_web_url_forwarding_guard("http://127.0.0.1:7777/", false).is_ok());
        assert!(check_web_url_forwarding_guard("https://example.com/", false).is_ok());
        assert!(check_web_url_forwarding_guard("http://127.0.0.1:7777/", true).is_err());
        assert!(check_web_url_forwarding_guard("https://example.com/", true).is_err());
    }

    #[test]
    fn select_non_self_handler_covers_all_four_fallback_tiers() {
        let self_path = Path::new("/Applications/NeoText.app");
        let self_id = Some(BUNDLE_IDENTIFIER);

        let neotext_by_path = HandlerCandidate {
            path: PathBuf::from("/Applications/NeoText.app"),
            bundle_id: None,
        };
        let neotext_by_id = HandlerCandidate {
            path: PathBuf::from("/Users/alice/Applications/NeoText.app"),
            bundle_id: Some(BUNDLE_IDENTIFIER.to_string()),
        };
        let chrome = HandlerCandidate {
            path: PathBuf::from("/Applications/Google Chrome.app"),
            bundle_id: Some("com.google.Chrome".to_string()),
        };
        let firefox = HandlerCandidate {
            path: PathBuf::from("/Applications/Firefox.app"),
            bundle_id: Some("org.mozilla.firefox".to_string()),
        };
        let safari = HandlerCandidate {
            path: PathBuf::from(SYSTEM_SAFARI_APP),
            bundle_id: Some("com.apple.Safari".to_string()),
        };

        // Opposite-scheme probe switches http <-> https cleanly.
        assert_eq!(
            opposite_web_scheme_probe("http://127.0.0.1:7777/"),
            "https://example.com"
        );
        assert_eq!(
            opposite_web_scheme_probe("HTTP://EXAMPLE.COM"),
            "https://example.com"
        );
        assert_eq!(
            opposite_web_scheme_probe("https://example.com/"),
            "http://example.com"
        );

        // Tier 1: exact URL default handler is non-self -> selected immediately.
        assert_eq!(
            select_non_self_handler(
                &[chrome.clone(), firefox.clone(), safari.clone()],
                Some(self_path),
                self_id,
            ),
            Some(chrome.path.clone())
        );

        // Tier 2: Tier 1 (http) is NeoText; Tier 2 (https) is Chrome -> recovers Chrome.
        assert_eq!(
            select_non_self_handler(
                &[neotext_by_path.clone(), chrome.clone(), safari.clone()],
                Some(self_path),
                self_id,
            ),
            Some(chrome.path.clone())
        );

        // Tier 3: Tiers 1 & 2 are both NeoText; Tier 3 (URLsForApplications) yields Firefox.
        assert_eq!(
            select_non_self_handler(
                &[
                    neotext_by_path.clone(),
                    neotext_by_id.clone(),
                    firefox.clone(),
                    safari.clone(),
                ],
                Some(self_path),
                self_id,
            ),
            Some(firefox.path.clone())
        );

        // Tier 4: Tiers 1–3 only contain NeoText; Tier 4 falls back to Safari.
        assert_eq!(
            select_non_self_handler(
                &[
                    neotext_by_path.clone(),
                    neotext_by_id.clone(),
                    safari.clone()
                ],
                Some(self_path),
                self_id,
            ),
            Some(safari.path.clone())
        );

        // All tiers exhausted (only NeoText or empty) -> returns None so caller errors cleanly.
        assert_eq!(
            select_non_self_handler(
                &[neotext_by_path.clone(), neotext_by_id.clone()],
                Some(self_path),
                self_id
            ),
            None
        );
        assert_eq!(select_non_self_handler(&[], Some(self_path), self_id), None);

        // Runtime default-web-browser detection helper.
        assert!(!any_handler_is_self(
            &[None, None],
            Some(self_path),
            self_id
        ));
        assert!(!any_handler_is_self(
            &[Some(chrome.clone()), Some(safari.clone())],
            Some(self_path),
            self_id,
        ));
        assert!(any_handler_is_self(
            &[Some(neotext_by_path), Some(chrome.clone())],
            Some(self_path),
            self_id,
        ));
        assert!(any_handler_is_self(
            &[Some(chrome), Some(neotext_by_id)],
            Some(self_path),
            self_id,
        ));
    }

    #[test]
    fn info_plist_never_declares_web_browser_schemes_or_web_conforming_utis() {
        let plist = include_str!("../Info.plist");

        for forbidden in [
            "CFBundleURLTypes",
            "CFBundleURLSchemes",
            "public.html",
            "public.xhtml",
            "public.url",
            "com.apple.web-internet-location",
            "public.data",
            "public.text",
            "public.xml",
        ] {
            assert!(
                !plist.contains(forbidden),
                "Info.plist must NOT contain {forbidden:?} so macOS never treats NeoText as a web browser"
            );
        }

        for required in ["public.plain-text", "public.source-code"] {
            assert!(
                plist.contains(required),
                "Info.plist should declare {required:?}"
            );
        }
    }

    #[test]
    fn user_shell_is_posix_checks_known_posix_shells_only() {
        assert!(!user_shell_is_posix_from(None));
        assert!(!user_shell_is_posix_from(Some("")));
        assert!(!user_shell_is_posix_from(Some("   ")));
        assert!(!user_shell_is_posix_from(Some("/opt/homebrew/bin/fish")));
        assert!(!user_shell_is_posix_from(Some("/bin/tcsh")));
        assert!(!user_shell_is_posix_from(Some("/bin/csh")));
        assert!(!user_shell_is_posix_from(Some("/opt/homebrew/bin/nu")));
        assert!(user_shell_is_posix_from(Some("/bin/zsh")));
        assert!(user_shell_is_posix_from(Some("/bin/bash")));
        assert!(user_shell_is_posix_from(Some("/bin/sh")));
    }

    #[test]
    fn exec_argv_via_posix_shell_never_executes_command_subst_or_raw_cmd_filename() {
        let dir = make_temp_test_dir("exec-argv-inject");
        let pwn_marker = dir.join("pwned");
        let args_log = dir.join("args.log");
        let fake_nvim = dir.join("fake-nvim");

        write_executable_script(
            &fake_nvim,
            &format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > {}\n",
                shell_quote(&args_log.to_string_lossy())
            ),
        );

        let hostile_target = format!(
            "/tmp/a$(touch {}){{raw_cmd}}'\\'' ; touch {}.txt",
            pwn_marker.display(),
            pwn_marker.display(),
        );
        let nvim_argv = build_nvim_argv(
            std::slice::from_ref(&hostile_target),
            &fake_nvim.to_string_lossy(),
            "",
        )
        .unwrap();
        let exec_argv = build_posix_exec_argv_with_shell("/bin/sh", &nvim_argv);

        let status = Command::new(&exec_argv[0])
            .args(&exec_argv[1..])
            .status()
            .unwrap();
        assert!(status.success());
        assert!(
            !pwn_marker.exists(),
            "exec_argv must never evaluate shell metacharacters in filenames"
        );
        let logged = fs::read_to_string(&args_log).unwrap();
        let lines: Vec<&str> = logged.lines().collect();
        assert_eq!(lines, vec!["--", hostile_target.as_str()]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_targets_never_passes_rejected_or_non_file_urls_to_nvim() {
        let dir = make_temp_test_dir("no-url-to-nvim");
        let term_log = dir.join("term.log");

        let prefs = Preferences {
            terminal: TerminalApp::Custom,
            custom_command: format!(
                "printf '%s\\n' {{cmd}} >> {}",
                shell_quote(&term_log.to_string_lossy())
            ),
            ..Preferences::default()
        };

        let bad_targets = vec![
            "file://--cmd=!id".to_string(),
            "file:///tmp/foo%00bar.txt".to_string(),
            "scp://evil.com/etc/passwd".to_string(),
            "mailto:user@example.com".to_string(),
        ];

        let res = open_targets_with_prefs(&bad_targets, &prefs, true);
        assert!(res.is_err());
        assert!(
            !term_log.exists(),
            "rejected URLs must never spawn nvim/terminal"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_quote_handles_spaces_and_single_quotes() {
        assert_eq!(shell_quote("/tmp/my file.txt"), "'/tmp/my file.txt'");
        assert_eq!(
            shell_quote("/tmp/user's file.txt"),
            r"'/tmp/user'\''s file.txt'"
        );
    }

    #[test]
    fn write_temp_command_script_is_private_unique_and_rejects_nul() {
        let dir = make_temp_test_dir("script-priv");
        let argv = build_posix_exec_argv_with_shell(
            "/bin/sh",
            &[
                "nvim".to_string(),
                "--".to_string(),
                "/tmp/a.txt".to_string(),
            ],
        );

        let first = write_temp_command_script_in(&dir, &argv).unwrap();
        let second = write_temp_command_script_in(&dir, &argv).unwrap();
        assert_ne!(first, second);
        assert_eq!(
            fs::metadata(&first).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&second).unwrap().permissions().mode() & 0o777,
            0o700
        );

        // Embedded NUL byte must be rejected.
        let bad_argv = vec!["nvim".to_string(), "/tmp/bad\0file".to_string()];
        assert!(write_temp_command_script_in(&dir, &bad_argv).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_nvim_command_handles_empty_and_multiple_args() {
        assert_eq!(
            build_nvim_command(&[]),
            r#"PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" nvim"#
        );
        assert_eq!(
            build_nvim_command(&[
                "/Users/example/.zshrc".to_string(),
                "/tmp/two words.txt".to_string(),
            ]),
            r#"PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" nvim -- '/Users/example/.zshrc' '/tmp/two words.txt'"#
        );
    }

    #[test]
    fn build_nvim_command_inserts_double_dash_to_prevent_option_injection() {
        let cmd = build_nvim_command(&[
            "--cmd=!id".to_string(),
            "+!touch /tmp/pwn".to_string(),
            "-u".to_string(),
        ]);
        assert_eq!(
            cmd,
            r#"PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" nvim -- '--cmd=!id' '+!touch /tmp/pwn' '-u'"#
        );

        // Does not duplicate `--` when nvim_args already ends with `--`.
        let with_sep =
            build_nvim_command_with_options(&["/tmp/a.txt".to_string()], "nvim", "--clean --")
                .unwrap();
        assert_eq!(
            with_sep,
            r#"PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" nvim '--clean' '--' '/tmp/a.txt'"#
        );

        // Unsafe file:// authority is rejected.
        assert!(
            build_nvim_command_with_options(&["file://--cmd=!id".to_string()], "", "").is_err()
        );
        assert!(
            build_nvim_command_with_options(&["file:///tmp/a%00b.txt".to_string()], "", "")
                .is_err()
        );
    }

    #[test]
    fn build_nvim_command_decodes_file_uris_and_preserves_encoded_hashes() {
        assert_eq!(
            build_nvim_command(&["file:///tmp/my%20file.txt#L42-L50".to_string()]),
            r#"PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" nvim +42 -- '/tmp/my file.txt'"#
        );
        assert_eq!(
            build_nvim_command(&["file:///tmp/notes%23L10.txt".to_string()]),
            r#"PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" nvim -- '/tmp/notes#L10.txt'"#
        );
    }

    #[test]
    fn posix_login_shell_rejects_fish_tcsh_csh_nu_and_exec_argv_preserves_fish_hostile_filenames() {
        // Non-POSIX shells must fall back to /bin/zsh (or /bin/sh), never fish/tcsh/nu.
        for non_posix in [
            "/opt/homebrew/bin/fish",
            "/usr/local/bin/fish",
            "/bin/tcsh",
            "/bin/csh",
            "/opt/homebrew/bin/nu",
            "relative/sh",
            "",
        ] {
            let resolved = posix_login_shell_from(Some(non_posix));
            assert!(
                resolved == "/bin/zsh" || resolved == "/bin/sh",
                "expected POSIX fallback for {non_posix:?}, got {resolved:?}"
            );
        }

        // Verify a fish-hostile filename (`a\' ; touch /tmp/pwn #`) executes
        // cleanly via our POSIX exec shim without executing the injected command.
        let dir = make_temp_test_dir("fish-hostile");
        let log = dir.join("args.log");
        let fake_nvim = dir.join("fake-nvim");
        write_executable_script(
            &fake_nvim,
            &format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > {}\n",
                shell_quote(&log.to_string_lossy())
            ),
        );

        let hostile_name = format!(r"{}/a\' ; echo PWNED #", dir.display());
        let nvim_argv = build_nvim_argv(
            std::slice::from_ref(&hostile_name),
            &fake_nvim.to_string_lossy(),
            "",
        )
        .unwrap();
        let exec_argv = build_posix_exec_argv_with_shell("/bin/sh", &nvim_argv);

        // Execute through a real temp `.command` script under `/bin/sh`.
        let script = write_temp_command_script_in(&dir, &exec_argv).unwrap();
        let status = Command::new("/bin/sh").arg(&script).status().unwrap();
        assert!(status.success());

        let logged = fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = logged.lines().collect();
        assert_eq!(lines, vec!["--", hostile_name.as_str()]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn expand_custom_template_handles_placeholders_single_pass_and_errors() {
        assert!(expand_custom_template("   ", "nvim").is_err());
        assert_eq!(
            expand_custom_template("myterm -e {cmd}", "nvim '/tmp/a b.txt'").unwrap(),
            r#"myterm -e 'nvim '\''/tmp/a b.txt'\'''"#
        );
        assert_eq!(
            expand_custom_template("sh -c \"{raw_cmd}\"", "nvim foo.txt").unwrap(),
            "sh -c \"nvim foo.txt\""
        );
        assert_eq!(
            expand_custom_template("myterm -e", "nvim foo.txt").unwrap(),
            "myterm -e 'nvim foo.txt'"
        );

        // Security regression test: a filename containing `{raw_cmd}` and shell
        // metacharacters MUST NOT trigger second-pass substitution inside `{cmd}`.
        let dir = make_temp_test_dir("custom-inject");
        let pwn_marker = dir.join("pwned");
        let out_log = dir.join("out.log");
        let hostile_target = format!("/tmp/a$(touch {}){{raw_cmd}}.txt", pwn_marker.display());
        let shell_cmd = build_nvim_command(&[hostile_target]);
        let template = format!(
            "printf '%s\\n' {{cmd}} > {}",
            shell_quote(&out_log.to_string_lossy())
        );
        let expanded = expand_custom_template(&template, &shell_cmd).unwrap();

        let status = Command::new("/bin/sh")
            .args(["-c", &expanded])
            .status()
            .unwrap();
        assert!(status.success());
        assert!(!pwn_marker.exists(), "command injection must not execute");
        assert_eq!(fs::read_to_string(&out_log).unwrap().trim(), shell_cmd);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_tmux_session_command_formats_multi_arg_exec_argv() {
        let bin = Path::new("/opt/homebrew/bin/tmux");
        let exec_argv = vec![
            "/bin/zsh".to_string(),
            "-l".to_string(),
            "-c".to_string(),
            POSIX_EXEC_SHIM.to_string(),
            "neotext".to_string(),
            "nvim".to_string(),
            "--".to_string(),
            "main.rs".to_string(),
        ];
        assert_eq!(
            build_tmux_new_session_command(bin, "", "main.rs", &exec_argv),
            r#"'/opt/homebrew/bin/tmux' new-session -A -n 'main.rs' -- '/bin/zsh' '-l' '-c' 'PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" exec "$@"' 'neotext' 'nvim' '--' 'main.rs'"#
        );
        assert_eq!(
            build_tmux_new_session_command(bin, "dev", "main.rs", &exec_argv),
            r#"'/opt/homebrew/bin/tmux' new-session -A -s 'dev' -n 'main.rs' -- '/bin/zsh' '-l' '-c' 'PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" exec "$@"' 'neotext' 'nvim' '--' 'main.rs'"#
        );
    }

    #[test]
    fn window_name_extracts_basename_and_strips_control_chars() {
        assert_eq!(window_name_for_targets(&[]), "nvim");
        assert_eq!(
            window_name_for_targets(&["file:///tmp/my%20notes.md#L12".to_string()]),
            "my notes.md"
        );
        assert_eq!(
            window_name_for_targets(&["/tmp/bad\x1b]0;title\x07\nname.txt".to_string()]),
            "bad]0;titlename.txt"
        );
        assert_eq!(
            window_name_for_targets(&["/tmp/\x1b\x07\n".to_string()]),
            "nvim"
        );
    }

    #[test]
    fn build_nvim_command_with_custom_bin_and_extra_args() {
        assert_eq!(
            build_nvim_command_with_options(
                &["file:///tmp/my%20file.rs#L17".to_string()],
                "/opt/homebrew/bin/nvim",
                "-u NONE -c 'set wrap'"
            )
            .unwrap(),
            r#"PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" '/opt/homebrew/bin/nvim' '-u' 'NONE' '-c' 'set wrap' +17 -- '/tmp/my file.rs'"#
        );

        assert_eq!(
            build_nvim_command_with_options(
                &["/tmp/a.txt".to_string()],
                "/Users/me/My Nvim/bin/nvim",
                "--clean"
            )
            .unwrap(),
            r#"PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" '/Users/me/My Nvim/bin/nvim' '--clean' -- '/tmp/a.txt'"#
        );

        // Explicit "nvim" stays unquoted; empty target list still includes extra args.
        assert_eq!(
            build_nvim_command_with_options(&[], "nvim", "--clean -R").unwrap(),
            r#"PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" nvim '--clean' '-R'"#
        );
    }

    #[test]
    fn build_remote_nvim_commands_handles_empty_uri_relative_and_line() {
        assert_eq!(
            build_remote_nvim_commands("", &["/tmp/a.txt".to_string()], None),
            None
        );
        assert_eq!(
            build_remote_nvim_commands("/tmp/nvim.sock", &[], None),
            None
        );
        assert_eq!(
            build_remote_nvim_commands(
                "/tmp/nvim.sock",
                &["file://evil.com/a.txt".to_string()],
                None
            ),
            None
        );

        let cwd = Path::new("/Users/alice/project");
        let cmds = build_remote_nvim_commands(
            "127.0.0.1:6666",
            &[
                "file:///tmp/user's%20file%231.rs#L42-L50".to_string(),
                "src/main.rs".to_string(),
            ],
            Some(cwd),
        )
        .expect("should produce remote commands");

        assert_eq!(
            cmds.probe_args,
            vec!["--server", "127.0.0.1:6666", "--remote-expr", "1"]
        );
        assert_eq!(
            cmds.open_args,
            vec![
                "--server",
                "127.0.0.1:6666",
                "--remote",
                "/tmp/user's file#1.rs",
                "/Users/alice/project/src/main.rs",
            ]
        );
        assert_eq!(
            cmds.goto_line_args,
            Some(vec![
                "--server".to_string(),
                "127.0.0.1:6666".to_string(),
                "--remote-send".to_string(),
                r"<C-\><C-N>:42<CR>".to_string(),
            ])
        );

        let no_line =
            build_remote_nvim_commands("/tmp/nvim.sock", &["/tmp/plain.txt".to_string()], None)
                .expect("should produce remote commands");
        assert_eq!(no_line.goto_line_args, None);
    }

    #[test]
    fn remote_nvim_cmd_times_out_and_reaps_stalled_process() {
        let dir = make_temp_test_dir("remote-timeout");
        let hanging_nvim = dir.join("hanging-nvim");
        write_executable_script(&hanging_nvim, "#!/bin/sh\nsleep 10\n");

        let start = Instant::now();
        let ok = run_nvim_remote_cmd_with_timeout(
            &hanging_nvim,
            &["--server".to_string(), "/tmp/x".to_string()],
            Duration::from_millis(150),
        );
        let elapsed = start.elapsed();

        assert!(!ok);
        assert!(
            elapsed < Duration::from_secs(2),
            "expected prompt timeout, took {elapsed:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn make_temp_test_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("neotext-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_executable_script(path: &Path, body: &str) {
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn remote_server_reuse_opens_files_and_skips_terminal_fallback() {
        let dir = make_temp_test_dir("remote-ok");
        let nvim_log = dir.join("nvim.log");
        let term_log = dir.join("term.log");
        let fake_nvim = dir.join("fake-nvim");

        write_executable_script(
            &fake_nvim,
            &format!(
                "#!/bin/sh\nIFS='|'\nprintf '%s\\n' \"$*\" >> {}\nexit 0\n",
                shell_quote(&nvim_log.to_string_lossy())
            ),
        );

        let prefs = Preferences {
            terminal: TerminalApp::Custom,
            custom_command: format!(
                "printf '%s\\n' {{cmd}} >> {}",
                shell_quote(&term_log.to_string_lossy())
            ),
            nvim_bin: fake_nvim.to_string_lossy().into_owned(),
            nvim_args: "--clean".to_string(),
            nvim_server: "/tmp/fake-nvimsocket".to_string(),
            ..Preferences::default()
        };

        let targets = vec![
            "file:///tmp/hello%20world.rs#L99".to_string(),
            "/tmp/other file.txt".to_string(),
        ];
        launch_nvim_with_prefs(&targets, &prefs).unwrap();

        // Fallback terminal must NOT have been called.
        assert!(!term_log.exists());

        let log = fs::read_to_string(&nvim_log).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "--server|/tmp/fake-nvimsocket|--remote-expr|1");
        assert_eq!(
            lines[1],
            "--server|/tmp/fake-nvimsocket|--remote|/tmp/hello world.rs|/tmp/other file.txt"
        );
        assert_eq!(
            lines[2],
            r"--server|/tmp/fake-nvimsocket|--remote-send|<C-\><C-N>:99<CR>"
        );

        // Without a line fragment, --remote-send must NOT be invoked.
        fs::remove_file(&nvim_log).unwrap();
        launch_nvim_with_prefs(&["/tmp/plain file.txt".to_string()], &prefs).unwrap();
        assert!(!term_log.exists());
        let log_no_line = fs::read_to_string(&nvim_log).unwrap();
        let lines_no_line: Vec<&str> = log_no_line.lines().collect();
        assert_eq!(
            lines_no_line,
            vec![
                "--server|/tmp/fake-nvimsocket|--remote-expr|1",
                "--server|/tmp/fake-nvimsocket|--remote|/tmp/plain file.txt",
            ]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_custom_nvim_bin_falls_back_cleanly_to_terminal() {
        let dir = make_temp_test_dir("missing-bin-fallback");
        let term_log = dir.join("term.log");
        let missing_bin = dir.join("does-not-exist-nvim");

        let prefs = Preferences {
            terminal: TerminalApp::Custom,
            custom_command: format!(
                "printf '%s\\n' {{cmd}} >> {}",
                shell_quote(&term_log.to_string_lossy())
            ),
            nvim_bin: missing_bin.to_string_lossy().into_owned(),
            nvim_args: "-R".to_string(),
            nvim_server: "/tmp/some.sock".to_string(),
            ..Preferences::default()
        };

        launch_nvim_with_prefs(&["/tmp/a.rs".to_string()], &prefs).unwrap();

        let launched = fs::read_to_string(&term_log).unwrap();
        assert_eq!(
            launched.trim(),
            format!(
                r#"PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" {} '-R' -- '/tmp/a.rs'"#,
                shell_quote(&missing_bin.to_string_lossy())
            )
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_server_unreachable_falls_back_to_terminal_with_custom_bin_and_args() {
        let dir = make_temp_test_dir("remote-fallback");
        let nvim_log = dir.join("nvim.log");
        let term_log = dir.join("term.log");
        let fake_nvim = dir.join("fake-nvim");

        // Probe (--remote-expr) fails with exit 2; --remote must never be called.
        write_executable_script(
            &fake_nvim,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\nexit 2\n",
                shell_quote(&nvim_log.to_string_lossy())
            ),
        );

        let prefs = Preferences {
            terminal: TerminalApp::Custom,
            custom_command: format!(
                "printf '%s\\n' {{cmd}} >> {}",
                shell_quote(&term_log.to_string_lossy())
            ),
            nvim_bin: fake_nvim.to_string_lossy().into_owned(),
            nvim_args: "-R --clean".to_string(),
            nvim_server: "/tmp/unreachable.sock".to_string(),
            ..Preferences::default()
        };

        let targets = vec!["file:///tmp/my%20file.rs#L12".to_string()];
        launch_nvim_with_prefs(&targets, &prefs).unwrap();

        // Only the probe should have run on fake_nvim.
        let probe_log = fs::read_to_string(&nvim_log).unwrap();
        let probe_lines: Vec<&str> = probe_log.lines().collect();
        assert_eq!(
            probe_lines,
            vec!["--server /tmp/unreachable.sock --remote-expr 1"]
        );

        // Fallback terminal MUST have received the full configured nvim command.
        let launched = fs::read_to_string(&term_log).unwrap();
        assert_eq!(
            launched.trim(),
            format!(
                r#"PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" {} '-R' '--clean' +12 -- '/tmp/my file.rs'"#,
                shell_quote(&fake_nvim.to_string_lossy())
            )
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_targets_with_server_configured_falls_back_to_terminal() {
        let dir = make_temp_test_dir("remote-empty");
        let term_log = dir.join("term.log");

        let prefs = Preferences {
            terminal: TerminalApp::Custom,
            custom_command: format!(
                "printf '%s\\n' {{cmd}} >> {}",
                shell_quote(&term_log.to_string_lossy())
            ),
            nvim_args: "--clean".to_string(),
            nvim_server: "/tmp/any-server.sock".to_string(),
            ..Preferences::default()
        };

        launch_nvim_with_prefs(&[], &prefs).unwrap();

        let launched = fs::read_to_string(&term_log).unwrap();
        assert_eq!(
            launched.trim(),
            r#"PATH="$PATH:/opt/homebrew/bin:/usr/local/bin" nvim '--clean'"#
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_nvim_probe_returns_false_quickly_for_nonexistent_socket() {
        if resolve_nvim_binary("").is_none() {
            return;
        }
        let prefs = Preferences {
            nvim_server: "/tmp/neotext-nonexistent-server-999999.sock".to_string(),
            ..Preferences::default()
        };
        assert!(!try_open_in_nvim_server(
            &["/tmp/foo.txt".to_string()],
            &prefs
        ));
    }
}
