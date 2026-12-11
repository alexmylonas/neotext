mod config;
mod launcher;
mod prefs;
mod ui;

use std::cell::{Cell, OnceCell};
use std::process::ExitCode;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate};
use objc2_foundation::{NSArray, NSNotification, NSObject, NSObjectProtocol, NSString, NSURL};

use crate::launcher::open_targets_with_prefs;
use crate::prefs::Preferences;
use crate::ui::PrefsWindowController;

#[derive(Debug, PartialEq, Eq)]
enum CliAction {
    RunApp { force_preferences: bool },
    ShowHelp,
    ShowVersion,
    OpenTargets(Vec<String>),
}

/// Parses CLI arguments, supporting `--help`/`-h`, `--version`/`-V`,
/// `--preferences`/`--prefs`/`-p`, `--` end-of-options, and ignoring macOS
/// Launch Services `-psn_*` tokens prior to `--`.
fn parse_cli_args<I>(raw_args: I) -> CliAction
where
    I: IntoIterator<Item = String>,
{
    let mut after_double_dash = false;
    let mut saw_double_dash = false;
    let mut args = Vec::new();

    for arg in raw_args {
        if after_double_dash {
            args.push(arg);
            continue;
        }
        if arg == "--" {
            after_double_dash = true;
            saw_double_dash = true;
            continue;
        }
        if arg.starts_with("-psn_") {
            continue;
        }
        args.push(arg);
    }

    if !saw_double_dash && args.len() == 1 {
        match args[0].as_str() {
            "--help" | "-h" => return CliAction::ShowHelp,
            "--version" | "-V" => return CliAction::ShowVersion,
            "--preferences" | "--prefs" | "-p" => {
                return CliAction::RunApp {
                    force_preferences: true,
                };
            }
            _ => {}
        }
    }

    if args.is_empty() {
        CliAction::RunApp {
            force_preferences: false,
        }
    } else {
        CliAction::OpenTargets(args)
    }
}

fn print_help() {
    println!(
        "NeoText {}\n\
         \n\
         Usage:\n\
         \x20 neotext [OPTIONS] [--] [FILE | FILE#L<line> | file://...]\n\
         \n\
         Options:\n\
         \x20 -p, --prefs, --preferences  Open the native Preferences window\n\
         \x20 -h, --help                  Print this help message\n\
         \x20 -V, --version               Print version information",
        env!("CARGO_PKG_VERSION")
    );
}

/// Entry point:
/// - `--help` / `-h` / `--version` / `-V`: print CLI help or version.
/// - `--preferences` / `--prefs` / `-p`: opens the native Preferences window.
/// - CLI targets provided (supporting `--` and ignoring Launch Services `-psn_*`):
///   opens files in `nvim` (forwarding `http://`/`https://` URLs to the system
///   browser instead of Neovim).
/// - No arguments (launched as macOS `.app`): starts AppKit to handle Finder /
///   URL open events, or opens Preferences if launched directly without files.
fn main() -> ExitCode {
    match parse_cli_args(std::env::args().skip(1)) {
        CliAction::ShowHelp => {
            print_help();
            ExitCode::SUCCESS
        }
        CliAction::ShowVersion => {
            println!("neotext {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        CliAction::RunApp { force_preferences } => {
            run_app(force_preferences);
            ExitCode::SUCCESS
        }
        CliAction::OpenTargets(targets) => launch_targets(&targets, false),
    }
}

/// Loads saved preferences and opens `targets`, returning `ExitCode::FAILURE`
/// if any target fails.
fn launch_targets(targets: &[String], from_macos_url_event: bool) -> ExitCode {
    let prefs = Preferences::load();
    if let Err(err) = open_targets_with_prefs(targets, &prefs, from_macos_url_event) {
        eprintln!("neotext error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Displays a native macOS error alert when a Finder/LaunchServices open fails
/// so GUI users are not left with a silent exit.
fn show_error_alert(mtm: MainThreadMarker, message: &str) {
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);

    let Some(alert_cls) = AnyClass::get(c"NSAlert") else {
        return;
    };
    unsafe {
        let alert: *mut AnyObject = msg_send![alert_cls, alloc];
        if alert.is_null() {
            return;
        }
        let alert: *mut AnyObject = msg_send![alert, init];
        if alert.is_null() {
            return;
        }
        let title = NSString::from_str("NeoText Could Not Open Target");
        let body = NSString::from_str(message);
        let _: () = msg_send![alert, setMessageText: &*title];
        let _: () = msg_send![alert, setInformativeText: &*body];
        let _: isize = msg_send![alert, runModal];
        let _: () = msg_send![alert, release];
    }
}

#[derive(Default)]
struct DelegateIvars {
    handled_urls: Cell<bool>,
    force_preferences: Cell<bool>,
    prefs_controller: OnceCell<Retained<PrefsWindowController>>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "NeoTextAppDelegate"]
    #[ivars = DelegateIvars]
    struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        /// Handles macOS `application:openURLs:` events:
        /// - Valid `file://` URLs open in `nvim` using saved preferences.
        /// - `http://` / `https://` URLs are never passed to `nvim`; they are
        ///   forwarded to the system default browser only when NeoText is not
        ///   itself that handler.
        /// - Empty target lists do not spawn an empty `nvim` session.
        #[unsafe(method(application:openURLs:))]
        fn application_open_urls(&self, application: &NSApplication, urls: &NSArray<NSURL>) {
            self.ivars().handled_urls.set(true);

            let targets: Vec<String> = (0..urls.count())
                .filter_map(|i| {
                    urls.objectAtIndex(i)
                        .absoluteString()
                        .map(|s| s.to_string())
                })
                .collect();

            if !targets.is_empty() {
                let prefs = Preferences::load();
                if let Err(err) = open_targets_with_prefs(&targets, &prefs, true) {
                    let msg = err.to_string();
                    eprintln!("neotext error: {msg}");
                    show_error_alert(self.mtm(), &msg);
                }
            }

            if self.ivars().prefs_controller.get().is_none() {
                application.terminate(None);
            }
        }

        /// Handles `applicationDidFinishLaunching:`: if launched directly
        /// without URLs (or with `--preferences`), opens the native
        /// Preferences window so the user can pick their favourite terminal.
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn application_did_finish_launching(&self, _notification: &NSNotification) {
            if self.ivars().force_preferences.get() || !self.ivars().handled_urls.get() {
                let controller = PrefsWindowController::show(self.mtm());
                let _ = self.ivars().prefs_controller.set(controller);
            }
        }
    }
);

impl AppDelegate {
    /// Allocates and initializes a new `AppDelegate` on the main thread.
    fn new(mtm: MainThreadMarker, force_preferences: bool) -> Retained<Self> {
        let ivars = DelegateIvars {
            force_preferences: Cell::new(force_preferences),
            ..DelegateIvars::default()
        };
        let this = Self::alloc(mtm).set_ivars(ivars);
        unsafe { msg_send![super(this), init] }
    }
}

/// Starts the AppKit application (`Accessory` activation policy by default so
/// file-open launches stay headless with no Dock icon, switching to `Regular`
/// when showing the Preferences window).
fn run_app(force_preferences: bool) {
    let mtm = MainThreadMarker::new().expect("AppKit must run on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    let initial_policy = if force_preferences {
        NSApplicationActivationPolicy::Regular
    } else {
        NSApplicationActivationPolicy::Accessory
    };
    app.setActivationPolicy(initial_policy);

    let delegate = AppDelegate::new(mtm, force_preferences);
    let protocol_delegate = ProtocolObject::from_retained(delegate);
    app.setDelegate(Some(&protocol_delegate));

    app.run();
    app.setDelegate(None);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn parse_cli_args_handles_flags_psn_and_double_dash() {
        assert_eq!(
            parse_cli_args(s(&[])),
            CliAction::RunApp {
                force_preferences: false
            }
        );
        assert_eq!(
            parse_cli_args(s(&["-psn_0_12345"])),
            CliAction::RunApp {
                force_preferences: false
            }
        );
        assert_eq!(
            parse_cli_args(s(&["--preferences"])),
            CliAction::RunApp {
                force_preferences: true
            }
        );
        assert_eq!(
            parse_cli_args(s(&["-p"])),
            CliAction::RunApp {
                force_preferences: true
            }
        );
        assert_eq!(parse_cli_args(s(&["--help"])), CliAction::ShowHelp);
        assert_eq!(parse_cli_args(s(&["-h"])), CliAction::ShowHelp);
        assert_eq!(parse_cli_args(s(&["--version"])), CliAction::ShowVersion);
        assert_eq!(parse_cli_args(s(&["-V"])), CliAction::ShowVersion);

        // `--` lets users open files literally named `-p`, `--help`, or `-psn_*`.
        assert_eq!(
            parse_cli_args(s(&["--", "-p"])),
            CliAction::OpenTargets(s(&["-p"]))
        );
        assert_eq!(
            parse_cli_args(s(&["--", "--help", "-psn_123"])),
            CliAction::OpenTargets(s(&["--help", "-psn_123"]))
        );
    }
}
