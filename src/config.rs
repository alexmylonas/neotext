use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

const MAX_CONFIG_FILE_BYTES: u64 = 64 * 1024;

pub const ENV_NVIM_BIN: &str = "NEOTEXT_NVIM_BIN";
pub const ENV_NVIM_ARGS: &str = "NEOTEXT_NVIM_ARGS";
pub const ENV_NVIM_SERVER: &str = "NEOTEXT_NVIM_SERVER";

/// Optional Neovim configuration overrides loaded from a config file or
/// environment variables.
///
/// Each field uses `Option<String>` so an explicitly set empty value (e.g.
/// `NEOTEXT_NVIM_SERVER=""`) overrides a non-empty lower-precedence setting,
/// whereas an unset key (`None`) leaves lower-precedence settings intact.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NvimOverrides {
    pub nvim_bin: Option<String>,
    pub nvim_args: Option<String>,
    pub nvim_server: Option<String>,
}

/// Resolves the default NeoText config file path:
/// `$XDG_CONFIG_HOME/neotext/config`, falling back to `$HOME/.config/neotext/config`.
pub fn config_file_path() -> Option<PathBuf> {
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let home = std::env::var("HOME").ok();
    config_file_path_from_env(xdg.as_deref(), home.as_deref())
}

/// Pure helper to resolve the config file path from `XDG_CONFIG_HOME` and `HOME`.
///
/// Per the XDG Base Directory Specification, relative `XDG_CONFIG_HOME` paths
/// (after optional leading `~/` expansion) are ignored so untrusted working
/// directories cannot hijack config loading.
pub fn config_file_path_from_env(
    xdg_config_home: Option<&str>,
    home: Option<&str>,
) -> Option<PathBuf> {
    if let Some(xdg) = xdg_config_home.map(str::trim).filter(|s| !s.is_empty()) {
        let expanded = expand_tilde_with_home(xdg, home);
        let xdg_path = PathBuf::from(&expanded);
        if xdg_path.is_absolute() {
            return Some(xdg_path.join("neotext/config"));
        }
    }

    let home_dir = home.map(str::trim).filter(|s| !s.is_empty())?;
    let home_path = PathBuf::from(home_dir);
    if !home_path.is_absolute() {
        return None;
    }
    Some(home_path.join(".config/neotext/config"))
}

/// Loads Neovim overrides from the default config file path if present.
pub fn load_config_file() -> NvimOverrides {
    let Some(path) = config_file_path() else {
        return NvimOverrides::default();
    };
    load_config_file_from(&path)
}

/// Loads and parses Neovim overrides from `path`, returning defaults if the
/// file does not exist, is not a regular file, exceeds `MAX_CONFIG_FILE_BYTES`,
/// or cannot be read as UTF-8.
pub fn load_config_file_from(path: &Path) -> NvimOverrides {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => return NvimOverrides::default(),
        Err(err) => {
            eprintln!(
                "neotext warning: unable to stat config {}: {err}",
                path.display()
            );
            return NvimOverrides::default();
        }
    };

    if !meta.is_file() {
        eprintln!(
            "neotext warning: ignoring non-regular config path {}",
            path.display()
        );
        return NvimOverrides::default();
    }

    let file = match File::open(path) {
        Ok(f) => f,
        Err(err) => {
            eprintln!(
                "neotext warning: unable to open config {}: {err}",
                path.display()
            );
            return NvimOverrides::default();
        }
    };

    let mut buf = Vec::new();
    if let Err(err) = file.take(MAX_CONFIG_FILE_BYTES + 1).read_to_end(&mut buf) {
        eprintln!(
            "neotext warning: unable to read config {}: {err}",
            path.display()
        );
        return NvimOverrides::default();
    }

    if buf.len() as u64 > MAX_CONFIG_FILE_BYTES {
        eprintln!(
            "neotext warning: ignoring config {} larger than {} bytes",
            path.display(),
            MAX_CONFIG_FILE_BYTES
        );
        return NvimOverrides::default();
    }

    match String::from_utf8(buf) {
        Ok(contents) => parse_config_str(&contents),
        Err(err) => {
            eprintln!(
                "neotext warning: ignoring non-UTF-8 config {}: {err}",
                path.display()
            );
            NvimOverrides::default()
        }
    }
}

/// Loads Neovim overrides from process environment variables:
/// `NEOTEXT_NVIM_BIN`, `NEOTEXT_NVIM_ARGS`, and `NEOTEXT_NVIM_SERVER`.
pub fn load_env_overrides() -> NvimOverrides {
    load_env_overrides_with(|key| std::env::var(key).ok())
}

/// Pure helper to load environment overrides from a custom lookup function.
pub fn load_env_overrides_with<F>(mut get_var: F) -> NvimOverrides
where
    F: FnMut(&str) -> Option<String>,
{
    NvimOverrides {
        nvim_bin: get_var(ENV_NVIM_BIN).map(|v| v.trim().to_string()),
        nvim_args: get_var(ENV_NVIM_ARGS).map(|v| v.trim().to_string()),
        nvim_server: get_var(ENV_NVIM_SERVER).map(|v| v.trim().to_string()),
    }
}

/// Parses a simple `KEY=VALUE` config file.
///
/// Supported syntax:
/// - Blank lines and `#` full-line comments are ignored.
/// - Optional leading `export ` prefix before `KEY=VALUE`.
/// - Keys are case-insensitive; both short (`NVIM_BIN`, `NVIM_ARGS`,
///   `NVIM_SERVER`) and prefixed (`NEOTEXT_NVIM_BIN`, `NEOTEXT_NVIM_ARGS`,
///   `NEOTEXT_NVIM_SERVER`) names are accepted.
/// - Values may be unquoted, single-quoted (`'...'`), or double-quoted (`"..."`
///   with `\\`, `\"`, `\n`, `\t` escapes). Inline `#` comments preceded by
///   whitespace are stripped from unquoted values.
pub fn parse_config_str(contents: &str) -> NvimOverrides {
    let mut overrides = NvimOverrides::default();
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);

    for raw_line in contents.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let line = strip_export_prefix(trimmed);
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            continue;
        };

        let key = raw_key.trim().to_ascii_uppercase();
        let value = parse_config_value(raw_val);

        match key.as_str() {
            "NVIM_BIN" | "NEOTEXT_NVIM_BIN" => overrides.nvim_bin = Some(value),
            "NVIM_ARGS" | "NEOTEXT_NVIM_ARGS" => overrides.nvim_args = Some(value),
            "NVIM_SERVER" | "NEOTEXT_NVIM_SERVER" => overrides.nvim_server = Some(value),
            _ => {}
        }
    }

    overrides
}

fn strip_export_prefix(line: &str) -> &str {
    if let Some(rest) = line.strip_prefix("export")
        && rest.starts_with(char::is_whitespace)
    {
        return rest.trim_start();
    }
    line
}

fn trailing_is_empty_or_comment(after: &str) -> bool {
    let trimmed = after.trim();
    trimmed.is_empty()
        || (trimmed.starts_with('#') && after.chars().next().is_some_and(char::is_whitespace))
}

fn parse_config_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    if let Some(rest) = trimmed.strip_prefix('\'') {
        if let Some(end) = rest.find('\'') {
            let after = &rest[end + 1..];
            if trailing_is_empty_or_comment(after) {
                return rest[..end].to_string();
            }
            return strip_unquoted_inline_comment(trimmed).trim().to_string();
        }
        return rest.to_string();
    }

    if let Some(rest) = trimmed.strip_prefix('"') {
        let mut out = String::with_capacity(rest.len());
        let mut chars = rest.char_indices();
        while let Some((idx, c)) = chars.next() {
            match c {
                '"' => {
                    let after = &rest[idx + 1..];
                    if trailing_is_empty_or_comment(after) {
                        return out;
                    }
                    return strip_unquoted_inline_comment(trimmed).trim().to_string();
                }
                '\\' => match chars.next() {
                    Some((_, '"')) => out.push('"'),
                    Some((_, '\\')) => out.push('\\'),
                    Some((_, 'n')) => out.push('\n'),
                    Some((_, 't')) => out.push('\t'),
                    Some((_, other)) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                },
                other => out.push(other),
            }
        }
        return out;
    }

    strip_unquoted_inline_comment(trimmed).trim().to_string()
}

/// Strips a trailing `# ...` comment from an unquoted value only when the `#`
/// is preceded by ASCII whitespace (preserving `#` inside paths/values).
fn strip_unquoted_inline_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'#' && (idx == 0 || bytes[idx - 1].is_ascii_whitespace()) {
            return &s[..idx];
        }
    }
    s
}

/// Expands a leading `~` or `~/` using the process `HOME` environment variable.
pub fn expand_tilde(path: &str) -> String {
    let home = std::env::var("HOME").ok();
    expand_tilde_with_home(path, home.as_deref())
}

/// Pure helper to expand a leading `~` or `~/` using `home`.
pub fn expand_tilde_with_home(path: &str, home: Option<&str>) -> String {
    let Some(home_dir) = home
        .map(str::trim)
        .filter(|s| !s.is_empty() && Path::new(s).is_absolute())
    else {
        return path.to_string();
    };
    let home_clean = home_dir.trim_end_matches('/');
    if path == "~" {
        return home_dir.to_string();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return format!("{home_clean}/{rest}");
    }
    path.to_string()
}

/// Splits a shell-style arguments string into individual argument tokens,
/// honoring single quotes, double quotes, and backslash escapes.
pub fn split_shell_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                current.push(c);
            }
            continue;
        }

        if in_double {
            match c {
                '"' => in_double = false,
                '\\' => match chars.next() {
                    Some(next @ ('"' | '\\' | '$' | '`')) => current.push(next),
                    Some(other) => {
                        current.push('\\');
                        current.push(other);
                    }
                    None => current.push('\\'),
                },
                other => current.push(other),
            }
            continue;
        }

        match c {
            '\'' => {
                in_single = true;
                in_word = true;
            }
            '"' => {
                in_double = true;
                in_word = true;
            }
            '\\' => {
                in_word = true;
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            c if c.is_ascii_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            other => {
                current.push(other);
                in_word = true;
            }
        }
    }

    if in_word {
        words.push(current);
    }

    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_path_prefers_xdg_over_home() {
        assert_eq!(
            config_file_path_from_env(Some("/custom/xdg"), Some("/Users/alice")),
            Some(PathBuf::from("/custom/xdg/neotext/config"))
        );
        assert_eq!(
            config_file_path_from_env(Some("   "), Some("/Users/alice")),
            Some(PathBuf::from("/Users/alice/.config/neotext/config"))
        );
        assert_eq!(
            config_file_path_from_env(None, Some("/Users/alice")),
            Some(PathBuf::from("/Users/alice/.config/neotext/config"))
        );
        assert_eq!(
            config_file_path_from_env(Some("~/my-config"), Some("/Users/alice")),
            Some(PathBuf::from("/Users/alice/my-config/neotext/config"))
        );
        assert_eq!(config_file_path_from_env(None, None), None);
        // Relative XDG_CONFIG_HOME and HOME must be ignored per XDG spec.
        assert_eq!(
            config_file_path_from_env(Some("."), Some("/Users/alice")),
            Some(PathBuf::from("/Users/alice/.config/neotext/config"))
        );
        assert_eq!(
            config_file_path_from_env(Some("relative/xdg"), Some("/Users/alice")),
            Some(PathBuf::from("/Users/alice/.config/neotext/config"))
        );
        assert_eq!(config_file_path_from_env(Some("~/my-config"), None), None);
        assert_eq!(config_file_path_from_env(None, Some("relative/home")), None);
    }

    #[test]
    fn parse_config_preserves_trailing_tokens_after_quotes() {
        let input = r#"NVIM_ARGS="-c 'set wrap'" -R # keep trailing flag"#;
        let parsed = parse_config_str(input);
        assert_eq!(parsed.nvim_args.as_deref(), Some(r#""-c 'set wrap'" -R"#));
        assert_eq!(
            split_shell_words(parsed.nvim_args.as_deref().unwrap()),
            vec!["-c 'set wrap'", "-R"]
        );
    }

    #[test]
    fn load_config_file_rejects_directories_and_oversized_files() {
        let dir = std::env::temp_dir().join(format!("neotext-cfg-limit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Directory is ignored.
        assert_eq!(load_config_file_from(&dir), NvimOverrides::default());

        // File exceeding MAX_CONFIG_FILE_BYTES is ignored.
        let huge = dir.join("huge");
        let payload = format!(
            "NVIM_BIN=/opt/homebrew/bin/nvim\n# {}\n",
            "a".repeat(MAX_CONFIG_FILE_BYTES as usize + 128)
        );
        fs::write(&huge, payload).unwrap();
        assert_eq!(load_config_file_from(&huge), NvimOverrides::default());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_config_handles_comments_quotes_exports_and_aliases() {
        let input = "\u{feff}# NeoText config\n\
            \n\
            NVIM_BIN=/opt/homebrew/bin/nvim # homebrew path\n\
            export NVIM_ARGS=\"-u NONE -c 'set wrap'\" # inline comment\n\
            NEOTEXT_NVIM_SERVER='/tmp/nvim #1.sock' # keep hash in quotes\n\
            UNKNOWN_KEY=ignored\n\
            malformed_line_without_equals\n";

        let parsed = parse_config_str(input);
        assert_eq!(parsed.nvim_bin.as_deref(), Some("/opt/homebrew/bin/nvim"));
        assert_eq!(parsed.nvim_args.as_deref(), Some("-u NONE -c 'set wrap'"));
        assert_eq!(parsed.nvim_server.as_deref(), Some("/tmp/nvim #1.sock"));
    }

    #[test]
    fn parse_config_supports_escapes_empty_values_and_last_wins() {
        let input = r#"
            nvim_bin = "/Users/alice/My \"Nvim\"/nvim"
            NEOTEXT_NVIM_BIN = /usr/local/bin/nvim#v1
            NVIM_ARGS = ""
            NVIM_SERVER =
        "#;

        let parsed = parse_config_str(input);
        assert_eq!(parsed.nvim_bin.as_deref(), Some("/usr/local/bin/nvim#v1"));
        assert_eq!(parsed.nvim_args.as_deref(), Some(""));
        assert_eq!(parsed.nvim_server.as_deref(), Some(""));
    }

    #[test]
    fn load_config_file_from_disk_and_missing_file() {
        let dir = std::env::temp_dir().join(format!("neotext-cfg-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let missing = dir.join("does-not-exist");
        assert_eq!(load_config_file_from(&missing), NvimOverrides::default());

        let file = dir.join("config");
        fs::write(
            &file,
            "NVIM_BIN=/opt/homebrew/bin/nvim\nNVIM_ARGS='--clean -R'\nNVIM_SERVER=/tmp/nv.sock\n",
        )
        .unwrap();

        let loaded = load_config_file_from(&file);
        assert_eq!(loaded.nvim_bin.as_deref(), Some("/opt/homebrew/bin/nvim"));
        assert_eq!(loaded.nvim_args.as_deref(), Some("--clean -R"));
        assert_eq!(loaded.nvim_server.as_deref(), Some("/tmp/nv.sock"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_env_overrides_trims_and_preserves_explicit_empty() {
        let overrides = load_env_overrides_with(|key| match key {
            ENV_NVIM_BIN => Some("  /custom/nvim  ".to_string()),
            ENV_NVIM_ARGS => None,
            ENV_NVIM_SERVER => Some("   ".to_string()),
            _ => None,
        });

        assert_eq!(overrides.nvim_bin.as_deref(), Some("/custom/nvim"));
        assert_eq!(overrides.nvim_args, None);
        assert_eq!(overrides.nvim_server.as_deref(), Some(""));
    }

    #[test]
    fn expand_tilde_handles_home_and_non_tilde() {
        assert_eq!(
            expand_tilde_with_home("~/bin/nvim", Some("/Users/alice")),
            "/Users/alice/bin/nvim"
        );
        assert_eq!(
            expand_tilde_with_home("~", Some("/Users/alice")),
            "/Users/alice"
        );
        assert_eq!(
            expand_tilde_with_home("/opt/homebrew/bin/nvim", Some("/Users/alice")),
            "/opt/homebrew/bin/nvim"
        );
        assert_eq!(
            expand_tilde_with_home("127.0.0.1:6666", Some("/Users/alice")),
            "127.0.0.1:6666"
        );
        assert_eq!(expand_tilde_with_home("~/bin/nvim", None), "~/bin/nvim");
    }

    #[test]
    fn split_shell_words_handles_quotes_spaces_and_escapes() {
        assert_eq!(split_shell_words(""), Vec::<String>::new());
        assert_eq!(split_shell_words("   \t  "), Vec::<String>::new());
        assert_eq!(
            split_shell_words(r#"-u NONE -c 'set wrap' --cmd "let g:x=\"hi\"" --foo\ bar"#),
            vec![
                "-u",
                "NONE",
                "-c",
                "set wrap",
                "--cmd",
                r#"let g:x="hi""#,
                "--foo bar"
            ]
        );
        assert_eq!(
            split_shell_words(r#"--cmd='echo hi' --empty="""#),
            vec!["--cmd=echo hi", "--empty="]
        );
    }
}
