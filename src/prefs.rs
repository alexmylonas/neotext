use std::path::{Path, PathBuf};

use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_foundation::{NSBundle, NSString, NSUserDefaults};

use crate::config::{self, NvimOverrides, expand_tilde};

pub const BUNDLE_IDENTIFIER: &str = "com.alexmylonas.neotext";

const KEY_TERMINAL: &str = "terminal";
const KEY_CUSTOM_COMMAND: &str = "customCommand";
const KEY_USE_TMUX: &str = "useTmux";
const KEY_TMUX_SESSION: &str = "tmuxSession";
const KEY_NVIM_BIN: &str = "nvimBin";
const KEY_NVIM_ARGS: &str = "nvimArgs";
const KEY_NVIM_SERVER: &str = "nvimServer";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TerminalApp {
    #[default]
    Terminal,
    ITerm2,
    Ghostty,
    Cmux,
    Kitty,
    WezTerm,
    Alacritty,
    Warp,
    Custom,
}

impl TerminalApp {
    pub const ALL: &'static [TerminalApp] = &[
        TerminalApp::Terminal,
        TerminalApp::ITerm2,
        TerminalApp::Ghostty,
        TerminalApp::Cmux,
        TerminalApp::Kitty,
        TerminalApp::WezTerm,
        TerminalApp::Alacritty,
        TerminalApp::Warp,
        TerminalApp::Custom,
    ];

    /// Stable identifier persisted in `NSUserDefaults`.
    pub fn id(self) -> &'static str {
        match self {
            TerminalApp::Terminal => "terminal",
            TerminalApp::ITerm2 => "iterm2",
            TerminalApp::Ghostty => "ghostty",
            TerminalApp::Cmux => "cmux",
            TerminalApp::Kitty => "kitty",
            TerminalApp::WezTerm => "wezterm",
            TerminalApp::Alacritty => "alacritty",
            TerminalApp::Warp => "warp",
            TerminalApp::Custom => "custom",
        }
    }

    /// Parses a stored or user-supplied terminal identifier (case-insensitive).
    pub fn from_id(s: &str) -> Option<Self> {
        let normalized = s.trim().to_ascii_lowercase();
        let stripped = normalized.strip_suffix(".app").unwrap_or(&normalized);
        match stripped {
            "terminal" => Some(TerminalApp::Terminal),
            "iterm" | "iterm2" => Some(TerminalApp::ITerm2),
            "ghostty" => Some(TerminalApp::Ghostty),
            "cmux" => Some(TerminalApp::Cmux),
            "kitty" => Some(TerminalApp::Kitty),
            "wezterm" => Some(TerminalApp::WezTerm),
            "alacritty" => Some(TerminalApp::Alacritty),
            "warp" => Some(TerminalApp::Warp),
            "custom" => Some(TerminalApp::Custom),
            _ => None,
        }
    }

    /// Human-readable label shown in the Preferences UI.
    pub fn display_name(self) -> &'static str {
        match self {
            TerminalApp::Terminal => "Terminal",
            TerminalApp::ITerm2 => "iTerm2",
            TerminalApp::Ghostty => "Ghostty",
            TerminalApp::Cmux => "cmux",
            TerminalApp::Kitty => "Kitty",
            TerminalApp::WezTerm => "WezTerm",
            TerminalApp::Alacritty => "Alacritty",
            TerminalApp::Warp => "Warp",
            TerminalApp::Custom => "Custom Command…",
        }
    }

    /// Returns the macOS `.app` bundle name (without `.app`) for `open -a`
    /// activation, if applicable.
    pub fn macos_app_name(self) -> Option<&'static str> {
        match self {
            TerminalApp::Terminal => Some("Terminal"),
            TerminalApp::ITerm2 => Some("iTerm"),
            TerminalApp::Ghostty => Some("Ghostty"),
            TerminalApp::Cmux => Some("cmux"),
            TerminalApp::Kitty => Some("kitty"),
            TerminalApp::WezTerm => Some("WezTerm"),
            TerminalApp::Alacritty => Some("Alacritty"),
            TerminalApp::Warp => Some("Warp"),
            TerminalApp::Custom => None,
        }
    }

    /// Locates the installed `.app` bundle on disk if present.
    pub fn find_app_bundle(self) -> Option<PathBuf> {
        match self {
            TerminalApp::Terminal => {
                let p = PathBuf::from("/System/Applications/Utilities/Terminal.app");
                p.exists().then_some(p)
            }
            TerminalApp::ITerm2 => find_app_in_standard_dirs(&["iTerm.app", "iTerm2.app"]),
            TerminalApp::Ghostty => find_app_in_standard_dirs(&["Ghostty.app"]),
            TerminalApp::Cmux => find_app_in_standard_dirs(&["cmux.app"]),
            TerminalApp::Kitty => find_app_in_standard_dirs(&["kitty.app", "Kitty.app"]),
            TerminalApp::WezTerm => find_app_in_standard_dirs(&["WezTerm.app"]),
            TerminalApp::Alacritty => find_app_in_standard_dirs(&["Alacritty.app"]),
            TerminalApp::Warp => find_app_in_standard_dirs(&["Warp.app"]),
            TerminalApp::Custom => None,
        }
    }

    /// Checks whether this terminal appears to be available on the system.
    pub fn is_installed(self) -> bool {
        if self == TerminalApp::Custom {
            return true;
        }
        if self.find_app_bundle().is_some() {
            return true;
        }
        match self {
            TerminalApp::Cmux => find_cli_binary("cmux").is_some(),
            TerminalApp::Kitty => find_cli_binary("kitty").is_some(),
            TerminalApp::WezTerm => find_cli_binary("wezterm").is_some(),
            TerminalApp::Alacritty => find_cli_binary("alacritty").is_some(),
            _ => false,
        }
    }

    /// Index of this terminal in `TerminalApp::ALL`.
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&t| t == self).unwrap_or(0)
    }

    /// Looks up a terminal by its index in `TerminalApp::ALL`.
    pub fn from_index(idx: usize) -> Option<Self> {
        Self::ALL.get(idx).copied()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Preferences {
    pub terminal: TerminalApp,
    pub custom_command: String,
    pub use_tmux: bool,
    pub tmux_session: String,
    pub nvim_bin: String,
    pub nvim_args: String,
    pub nvim_server: String,
}

impl Preferences {
    /// Loads effective preferences with precedence:
    /// environment variables > config file (`$XDG_CONFIG_HOME/neotext/config`
    /// or `$HOME/.config/neotext/config`) > `NSUserDefaults` > defaults.
    pub fn load() -> Self {
        let stored = Self::load_stored();
        let file_overrides = config::load_config_file();
        let env_overrides = config::load_env_overrides();
        stored.apply_overrides(&file_overrides, &env_overrides)
    }

    /// Loads preferences stored in `NSUserDefaults` (`com.alexmylonas.neotext`)
    /// without applying config-file or environment-variable overrides.
    pub fn load_stored() -> Self {
        let defaults = user_defaults();

        let terminal = defaults
            .stringForKey(&NSString::from_str(KEY_TERMINAL))
            .and_then(|s| TerminalApp::from_id(&s.to_string()))
            .unwrap_or_default();

        let custom_command = defaults
            .stringForKey(&NSString::from_str(KEY_CUSTOM_COMMAND))
            .map(|s| s.to_string())
            .unwrap_or_default();

        let use_tmux = defaults.boolForKey(&NSString::from_str(KEY_USE_TMUX));

        let tmux_session = defaults
            .stringForKey(&NSString::from_str(KEY_TMUX_SESSION))
            .map(|s| s.to_string())
            .unwrap_or_default();

        let nvim_bin = defaults
            .stringForKey(&NSString::from_str(KEY_NVIM_BIN))
            .map(|s| s.to_string())
            .unwrap_or_default();

        let nvim_args = defaults
            .stringForKey(&NSString::from_str(KEY_NVIM_ARGS))
            .map(|s| s.to_string())
            .unwrap_or_default();

        let nvim_server = defaults
            .stringForKey(&NSString::from_str(KEY_NVIM_SERVER))
            .map(|s| s.to_string())
            .unwrap_or_default();

        Self {
            terminal,
            custom_command,
            use_tmux,
            tmux_session,
            nvim_bin,
            nvim_args,
            nvim_server,
        }
    }

    /// Merges config-file and environment-variable overrides onto `self`
    /// (`env_overrides` > `file_overrides` > `self`).
    pub fn apply_overrides(
        &self,
        file_overrides: &NvimOverrides,
        env_overrides: &NvimOverrides,
    ) -> Self {
        let mut merged = self.clone();
        merged.nvim_bin = resolve_field(
            &self.nvim_bin,
            &file_overrides.nvim_bin,
            &env_overrides.nvim_bin,
        );
        merged.nvim_args = resolve_field(
            &self.nvim_args,
            &file_overrides.nvim_args,
            &env_overrides.nvim_args,
        );
        merged.nvim_server = resolve_field(
            &self.nvim_server,
            &file_overrides.nvim_server,
            &env_overrides.nvim_server,
        );
        merged
    }

    /// Persists preferences to `NSUserDefaults` (`com.alexmylonas.neotext`).
    pub fn save(&self) {
        let defaults = user_defaults();

        unsafe {
            defaults.setObject_forKey(
                Some(&NSString::from_str(self.terminal.id())),
                &NSString::from_str(KEY_TERMINAL),
            );
            defaults.setObject_forKey(
                Some(&NSString::from_str(self.custom_command.trim())),
                &NSString::from_str(KEY_CUSTOM_COMMAND),
            );
            defaults.setBool_forKey(self.use_tmux, &NSString::from_str(KEY_USE_TMUX));
            defaults.setObject_forKey(
                Some(&NSString::from_str(self.tmux_session.trim())),
                &NSString::from_str(KEY_TMUX_SESSION),
            );
            defaults.setObject_forKey(
                Some(&NSString::from_str(self.nvim_bin.trim())),
                &NSString::from_str(KEY_NVIM_BIN),
            );
            defaults.setObject_forKey(
                Some(&NSString::from_str(self.nvim_args.trim())),
                &NSString::from_str(KEY_NVIM_ARGS),
            );
            defaults.setObject_forKey(
                Some(&NSString::from_str(self.nvim_server.trim())),
                &NSString::from_str(KEY_NVIM_SERVER),
            );
        }
    }
}

fn resolve_field(stored: &str, file_val: &Option<String>, env_val: &Option<String>) -> String {
    if let Some(val) = env_val {
        return val.trim().to_string();
    }
    if let Some(val) = file_val {
        return val.trim().to_string();
    }
    stored.trim().to_string()
}

/// Returns the `NSUserDefaults` domain for NeoText, ensuring both the bundled
/// `.app` and unbundled CLI invocations share `com.alexmylonas.neotext`.
fn user_defaults() -> Retained<NSUserDefaults> {
    let main_bundle_id = NSBundle::mainBundle()
        .bundleIdentifier()
        .map(|s| s.to_string());

    if main_bundle_id.as_deref() == Some(BUNDLE_IDENTIFIER) {
        return NSUserDefaults::standardUserDefaults();
    }

    let suite = NSString::from_str(BUNDLE_IDENTIFIER);
    NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite))
        .unwrap_or_else(NSUserDefaults::standardUserDefaults)
}

/// Pure helper returning `Some(PathBuf)` only when `home` is a non-empty
/// absolute path.
fn valid_home_dir_from(home: Option<&str>) -> Option<PathBuf> {
    let trimmed = home?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    path.is_absolute().then_some(path)
}

/// Returns `HOME` only when set to a non-empty absolute path.
pub(crate) fn valid_home_dir() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok();
    valid_home_dir_from(home.as_deref())
}

fn find_app_in_dirs(dirs: &[PathBuf], bundle_names: &[&str]) -> Option<PathBuf> {
    for dir in dirs {
        for name in bundle_names {
            let candidate = dir.join(name);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Searches `/Applications` and `~/Applications` for any of `bundle_names`.
pub fn find_app_in_standard_dirs(bundle_names: &[&str]) -> Option<PathBuf> {
    let mut dirs = vec![PathBuf::from("/Applications")];
    if let Some(home) = valid_home_dir() {
        dirs.push(home.join("Applications"));
    }

    find_app_in_dirs(&dirs, bundle_names)
}

/// Searches absolute `PATH` directories plus common macOS Homebrew / MacPorts /
/// local bin directories for an executable named `binary`.
pub fn find_cli_binary(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH");
    let home = valid_home_dir();
    find_cli_binary_in(binary, path_var.as_deref(), home.as_deref())
}

fn find_cli_binary_in(
    binary: &str,
    path_var: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if binary.is_empty() || binary.contains('/') || binary.contains('\0') {
        return None;
    }

    if let Some(path_var) = path_var {
        for dir in std::env::split_paths(path_var) {
            if dir.as_os_str().is_empty() || !dir.is_absolute() {
                continue;
            }
            let candidate = dir.join(binary);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }

    let mut extra_dirs = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/opt/local/bin"),
    ];
    if let Some(home) = home.filter(|h| h.is_absolute()) {
        extra_dirs.push(home.join(".local/bin"));
        extra_dirs.push(home.join("bin"));
    }

    for dir in extra_dirs {
        let candidate = dir.join(binary);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }

    None
}

/// Resolves the executable path for `nvim` given an optional user-configured
/// binary name or path (supporting leading `~/` expansion and `PATH` / Homebrew
/// / local bin fallback).
pub fn resolve_nvim_binary(configured_bin: &str) -> Option<PathBuf> {
    let trimmed = configured_bin.trim();
    if trimmed.is_empty() {
        return find_cli_binary("nvim");
    }
    if trimmed.contains('\0') {
        return None;
    }

    let expanded = expand_tilde(trimmed);
    if expanded.contains('/') {
        let path = PathBuf::from(&expanded);
        return is_executable(&path).then_some(path);
    }

    find_cli_binary(&expanded)
}

pub(crate) fn is_executable(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    if !path.metadata().map(|m| m.is_file()).unwrap_or(false) {
        return false;
    }
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };

    unsafe extern "C" {
        fn access(path: *const std::ffi::c_char, amode: std::ffi::c_int) -> std::ffi::c_int;
    }
    const X_OK: std::ffi::c_int = 1;
    unsafe { access(c_path.as_ptr(), X_OK) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_id_roundtrip_and_aliases() {
        for &term in TerminalApp::ALL {
            assert_eq!(TerminalApp::from_id(term.id()), Some(term));
        }
        assert_eq!(
            TerminalApp::from_id("Terminal.app"),
            Some(TerminalApp::Terminal)
        );
        assert_eq!(TerminalApp::from_id("iTerm"), Some(TerminalApp::ITerm2));
        assert_eq!(
            TerminalApp::from_id("iTerm2.app"),
            Some(TerminalApp::ITerm2)
        );
        assert_eq!(
            TerminalApp::from_id("  Ghostty "),
            Some(TerminalApp::Ghostty)
        );
        assert_eq!(TerminalApp::from_id("CMUX"), Some(TerminalApp::Cmux));
        assert_eq!(TerminalApp::from_id("unknown-term"), None);
    }

    #[test]
    fn terminal_index_roundtrip() {
        for (i, &term) in TerminalApp::ALL.iter().enumerate() {
            assert_eq!(term.index(), i);
            assert_eq!(TerminalApp::from_index(i), Some(term));
        }
        assert_eq!(TerminalApp::from_index(999), None);
    }

    #[test]
    fn preferences_override_precedence_env_over_file_over_stored() {
        let stored = Preferences {
            nvim_bin: "/stored/nvim".to_string(),
            nvim_args: "-R".to_string(),
            nvim_server: "/tmp/stored.sock".to_string(),
            ..Preferences::default()
        };

        let file_overrides = NvimOverrides {
            nvim_bin: Some("/file/nvim".to_string()),
            nvim_args: None,
            nvim_server: Some("/tmp/file.sock".to_string()),
        };

        let env_overrides = NvimOverrides {
            nvim_bin: Some("/env/nvim".to_string()),
            nvim_args: Some("--clean".to_string()),
            nvim_server: None,
        };

        let effective = stored.apply_overrides(&file_overrides, &env_overrides);
        assert_eq!(effective.nvim_bin, "/env/nvim");
        assert_eq!(effective.nvim_args, "--clean");
        assert_eq!(effective.nvim_server, "/tmp/file.sock");

        // Explicit empty env override clears lower-precedence server setting.
        let clear_server = NvimOverrides {
            nvim_bin: None,
            nvim_args: None,
            nvim_server: Some(String::new()),
        };
        let cleared = stored.apply_overrides(&file_overrides, &clear_server);
        assert_eq!(cleared.nvim_bin, "/file/nvim");
        assert_eq!(cleared.nvim_args, "-R");
        assert_eq!(cleared.nvim_server, "");
    }

    #[test]
    fn find_cli_binary_ignores_empty_and_relative_path_entries() {
        use std::ffi::OsStr;
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("neotext-path-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let bin = dir.join("neotext-fake-tool");
        std::fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Empty and relative PATH components are skipped; absolute dir is found.
        let path_val = format!(":relative/dir:{}", dir.display());
        assert_eq!(
            find_cli_binary_in("neotext-fake-tool", Some(OsStr::new(&path_val)), None),
            Some(bin.clone())
        );

        // Non-executable file is rejected even if present.
        let non_exec = dir.join("neotext-non-exec");
        std::fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            find_cli_binary_in("neotext-non-exec", Some(OsStr::new(&path_val)), None),
            None
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn valid_home_dir_and_app_bundle_lookup_reject_invalid_inputs() {
        assert_eq!(valid_home_dir_from(None), None);
        assert_eq!(valid_home_dir_from(Some("")), None);
        assert_eq!(valid_home_dir_from(Some("   ")), None);
        assert_eq!(valid_home_dir_from(Some("relative/home")), None);
        assert_eq!(
            valid_home_dir_from(Some("/Users/alice")),
            Some(PathBuf::from("/Users/alice"))
        );

        let dir = std::env::temp_dir().join(format!("neotext-appdir-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // A regular file named `Ghostty.app` is NOT a valid `.app` bundle.
        let fake_file = dir.join("Ghostty.app");
        std::fs::write(&fake_file, "not a bundle").unwrap();
        assert_eq!(
            find_app_in_dirs(std::slice::from_ref(&dir), &["Ghostty.app"]),
            None
        );

        // A directory named `iTerm.app` IS accepted.
        let valid_bundle = dir.join("iTerm.app");
        std::fs::create_dir(&valid_bundle).unwrap();
        assert_eq!(
            find_app_in_dirs(std::slice::from_ref(&dir), &["Ghostty.app", "iTerm.app"]),
            Some(valid_bundle)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
