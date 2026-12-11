use std::cell::OnceCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSButton, NSColor,
    NSControlStateValueOff, NSControlStateValueOn, NSControlTextEditingDelegate, NSFont, NSMenu,
    NSMenuItem, NSPopUpButton, NSTextAlignment, NSTextField, NSTextFieldDelegate, NSWindow,
    NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
};

use crate::launcher::{is_registered_as_default_web_browser, launch_nvim_with_prefs};
use crate::prefs::{Preferences, TerminalApp, find_cli_binary};

struct PrefsControls {
    terminal_popup: Retained<NSPopUpButton>,
    custom_cmd_field: Retained<NSTextField>,
    tmux_checkbox: Retained<NSButton>,
    tmux_session_field: Retained<NSTextField>,
    nvim_bin_field: Retained<NSTextField>,
    nvim_args_field: Retained<NSTextField>,
    nvim_server_field: Retained<NSTextField>,
    status_label: Retained<NSTextField>,
}

#[derive(Default)]
pub(crate) struct PrefsControllerIvars {
    window: OnceCell<Retained<NSWindow>>,
    controls: OnceCell<PrefsControls>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "NeoTextPrefsController"]
    #[ivars = PrefsControllerIvars]
    pub(crate) struct PrefsWindowController;

    unsafe impl NSObjectProtocol for PrefsWindowController {}

    unsafe impl NSWindowDelegate for PrefsWindowController {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            self.save_current_preferences();
            if let Some(window) = self.ivars().window.get() {
                window.setDelegate(None);
            }
            let app = NSApplication::sharedApplication(self.mtm());
            app.terminate(None);
        }
    }

    unsafe impl NSControlTextEditingDelegate for PrefsWindowController {
        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, _notification: &NSNotification) {
            self.save_current_preferences();
            self.set_status("Saved", false);
        }
    }

    unsafe impl NSTextFieldDelegate for PrefsWindowController {}

    impl PrefsWindowController {
        #[unsafe(method(terminalChanged:))]
        fn terminal_changed(&self, _sender: Option<&AnyObject>) {
            self.update_control_states();
            self.save_current_preferences();
            self.set_status("Saved", false);
        }

        #[unsafe(method(tmuxToggled:))]
        fn tmux_toggled(&self, _sender: Option<&AnyObject>) {
            self.update_control_states();
            self.save_current_preferences();
            self.set_status("Saved", false);
        }

        #[unsafe(method(testLaunch:))]
        fn test_launch(&self, _sender: Option<&AnyObject>) {
            let prefs = self.read_preferences();
            prefs.save();
            let effective = Preferences::load();
            match launch_nvim_with_prefs(&[], &effective) {
                Ok(()) => self.set_status("Launched test session", false),
                Err(err) => self.set_status(&format!("Error: {err}"), true),
            }
        }

        #[unsafe(method(doneClicked:))]
        fn done_clicked(&self, _sender: Option<&AnyObject>) {
            self.save_current_preferences();
            if let Some(win) = self.ivars().window.get() {
                win.close();
            } else {
                let app = NSApplication::sharedApplication(self.mtm());
                app.terminate(None);
            }
        }
    }
);

impl PrefsWindowController {
    /// Creates, populates, and shows the native macOS Preferences window.
    pub fn show(mtm: MainThreadMarker) -> Retained<Self> {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        setup_main_menu(mtm, &app);

        let this = Self::alloc(mtm).set_ivars(PrefsControllerIvars::default());
        let controller: Retained<Self> = unsafe { msg_send![super(this), init] };

        let prefs = Preferences::load_stored();
        controller.build_window(&prefs);

        if let Some(window) = controller.ivars().window.get() {
            window.center();
            window.makeKeyAndOrderFront(None);
            window.orderFrontRegardless();
        }

        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);

        controller
    }

    fn build_window(&self, prefs: &Preferences) {
        let mtm = self.mtm();
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(480.0, 460.0));
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable;

        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        window.setTitle(&NSString::from_str("NeoText Preferences"));
        unsafe { window.setReleasedWhenClosed(false) };

        let win_delegate: &ProtocolObject<dyn NSWindowDelegate> = ProtocolObject::from_ref(self);
        window.setDelegate(Some(win_delegate));

        let content_view = window
            .contentView()
            .expect("NSWindow should always have a contentView");

        // Header
        let title_label = make_label(mtm, "NeoText", 16.0, true, false, NSTextAlignment::Left);
        title_label.setFrame(NSRect::new(
            NSPoint::new(20.0, 420.0),
            NSSize::new(440.0, 22.0),
        ));
        content_view.addSubview(&title_label);

        let subtitle_label = make_label(
            mtm,
            "Choose your favourite terminal and Neovim invocation settings.",
            12.0,
            false,
            true,
            NSTextAlignment::Left,
        );
        subtitle_label.setFrame(NSRect::new(
            NSPoint::new(20.0, 398.0),
            NSSize::new(440.0, 18.0),
        ));
        content_view.addSubview(&subtitle_label);

        // Preferred Terminal row
        let term_label = make_label(mtm, "Terminal:", 13.0, false, false, NSTextAlignment::Right);
        term_label.setFrame(NSRect::new(
            NSPoint::new(20.0, 356.0),
            NSSize::new(110.0, 20.0),
        ));
        content_view.addSubview(&term_label);

        let popup = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            NSRect::new(NSPoint::new(138.0, 352.0), NSSize::new(322.0, 26.0)),
            false,
        );
        populate_terminal_popup(mtm, &popup, prefs.terminal);
        unsafe {
            popup.setTarget(Some(self));
            popup.setAction(Some(sel!(terminalChanged:)));
        }
        content_view.addSubview(&popup);

        // Custom Command row
        let custom_label = make_label(mtm, "Command:", 13.0, false, false, NSTextAlignment::Right);
        custom_label.setFrame(NSRect::new(
            NSPoint::new(20.0, 318.0),
            NSSize::new(110.0, 20.0),
        ));
        content_view.addSubview(&custom_label);

        let custom_cmd_field = make_input_field(
            mtm,
            &prefs.custom_command,
            "e.g. open -na MyTerm --args -e {cmd}",
            NSRect::new(NSPoint::new(138.0, 316.0), NSSize::new(322.0, 22.0)),
        );
        let text_delegate: &ProtocolObject<dyn NSTextFieldDelegate> =
            ProtocolObject::from_ref(self);
        unsafe { custom_cmd_field.setDelegate(Some(text_delegate)) };
        content_view.addSubview(&custom_cmd_field);

        let custom_hint = make_label(
            mtm,
            "For Custom Command only. Use {cmd} (quoted) or {raw_cmd}.",
            11.0,
            false,
            true,
            NSTextAlignment::Left,
        );
        custom_hint.setFrame(NSRect::new(
            NSPoint::new(138.0, 296.0),
            NSSize::new(322.0, 16.0),
        ));
        content_view.addSubview(&custom_hint);

        // tmux section
        let tmux_title = if find_cli_binary("tmux").is_some() {
            "Open inside tmux"
        } else {
            "Open inside tmux (tmux not detected)"
        };
        let tmux_checkbox = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &NSString::from_str(tmux_title),
                Some(self),
                Some(sel!(tmuxToggled:)),
                mtm,
            )
        };
        tmux_checkbox.setFrame(NSRect::new(
            NSPoint::new(138.0, 258.0),
            NSSize::new(322.0, 20.0),
        ));
        tmux_checkbox.setState(if prefs.use_tmux {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        content_view.addSubview(&tmux_checkbox);

        let session_label = make_label(
            mtm,
            "tmux Session:",
            13.0,
            false,
            false,
            NSTextAlignment::Right,
        );
        session_label.setFrame(NSRect::new(
            NSPoint::new(20.0, 226.0),
            NSSize::new(110.0, 20.0),
        ));
        content_view.addSubview(&session_label);

        let tmux_session_field = make_input_field(
            mtm,
            &prefs.tmux_session,
            "Auto (active session or start new)",
            NSRect::new(NSPoint::new(138.0, 224.0), NSSize::new(322.0, 22.0)),
        );
        unsafe { tmux_session_field.setDelegate(Some(text_delegate)) };
        content_view.addSubview(&tmux_session_field);

        let tmux_hint = make_label(
            mtm,
            "Opens a new window in a running tmux session, or starts one.",
            11.0,
            false,
            true,
            NSTextAlignment::Left,
        );
        tmux_hint.setFrame(NSRect::new(
            NSPoint::new(138.0, 204.0),
            NSSize::new(322.0, 16.0),
        ));
        content_view.addSubview(&tmux_hint);

        // Neovim section
        let nvim_bin_label = make_label(
            mtm,
            "Neovim Bin:",
            13.0,
            false,
            false,
            NSTextAlignment::Right,
        );
        nvim_bin_label.setFrame(NSRect::new(
            NSPoint::new(20.0, 166.0),
            NSSize::new(110.0, 20.0),
        ));
        content_view.addSubview(&nvim_bin_label);

        let nvim_bin_field = make_input_field(
            mtm,
            &prefs.nvim_bin,
            "nvim (default PATH / Homebrew)",
            NSRect::new(NSPoint::new(138.0, 164.0), NSSize::new(322.0, 22.0)),
        );
        unsafe { nvim_bin_field.setDelegate(Some(text_delegate)) };
        content_view.addSubview(&nvim_bin_field);

        let nvim_args_label = make_label(
            mtm,
            "Neovim Args:",
            13.0,
            false,
            false,
            NSTextAlignment::Right,
        );
        nvim_args_label.setFrame(NSRect::new(
            NSPoint::new(20.0, 132.0),
            NSSize::new(110.0, 20.0),
        ));
        content_view.addSubview(&nvim_args_label);

        let nvim_args_field = make_input_field(
            mtm,
            &prefs.nvim_args,
            "Optional flags, e.g. --clean -c 'set wrap'",
            NSRect::new(NSPoint::new(138.0, 130.0), NSSize::new(322.0, 22.0)),
        );
        unsafe { nvim_args_field.setDelegate(Some(text_delegate)) };
        content_view.addSubview(&nvim_args_field);

        let nvim_server_label = make_label(
            mtm,
            "Neovim Server:",
            13.0,
            false,
            false,
            NSTextAlignment::Right,
        );
        nvim_server_label.setFrame(NSRect::new(
            NSPoint::new(20.0, 98.0),
            NSSize::new(110.0, 20.0),
        ));
        content_view.addSubview(&nvim_server_label);

        let nvim_server_field = make_input_field(
            mtm,
            &prefs.nvim_server,
            "Optional socket/addr, e.g. ~/.cache/nvim/server.sock",
            NSRect::new(NSPoint::new(138.0, 96.0), NSSize::new(322.0, 22.0)),
        );
        unsafe { nvim_server_field.setDelegate(Some(text_delegate)) };
        content_view.addSubview(&nvim_server_field);

        let nvim_hint = make_label(
            mtm,
            "Reuses nvim --server if reachable; env & config file override.",
            11.0,
            false,
            true,
            NSTextAlignment::Left,
        );
        nvim_hint.setFrame(NSRect::new(
            NSPoint::new(138.0, 76.0),
            NSSize::new(322.0, 16.0),
        ));
        content_view.addSubview(&nvim_hint);

        // Footer: status + Test Launch + Done
        let status_label = make_label(mtm, "", 11.0, false, true, NSTextAlignment::Left);
        status_label.setFrame(NSRect::new(
            NSPoint::new(20.0, 14.0),
            NSSize::new(234.0, 32.0),
        ));
        status_label.setMaximumNumberOfLines(2);
        content_view.addSubview(&status_label);

        let test_button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Test Launch"),
                Some(self),
                Some(sel!(testLaunch:)),
                mtm,
            )
        };
        test_button.setFrame(NSRect::new(
            NSPoint::new(260.0, 16.0),
            NSSize::new(112.0, 32.0),
        ));
        content_view.addSubview(&test_button);

        let done_button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Done"),
                Some(self),
                Some(sel!(doneClicked:)),
                mtm,
            )
        };
        done_button.setFrame(NSRect::new(
            NSPoint::new(380.0, 16.0),
            NSSize::new(80.0, 32.0),
        ));
        done_button.setKeyEquivalent(&NSString::from_str("\r"));
        content_view.addSubview(&done_button);

        let controls = PrefsControls {
            terminal_popup: popup,
            custom_cmd_field,
            tmux_checkbox,
            tmux_session_field,
            nvim_bin_field,
            nvim_args_field,
            nvim_server_field,
            status_label,
        };
        let _ = self.ivars().controls.set(controls);
        let _ = self.ivars().window.set(window);

        self.update_control_states();

        if is_registered_as_default_web_browser() {
            self.set_status(
                "Warning: NeoText is Default Web Browser — reset in System Settings → Desktop & Dock",
                true,
            );
        } else {
            let effective = Preferences::load();
            if effective.nvim_bin != prefs.nvim_bin.trim()
                || effective.nvim_args != prefs.nvim_args.trim()
                || effective.nvim_server != prefs.nvim_server.trim()
            {
                self.set_status("Env/config overrides active", false);
            }
        }
    }

    fn read_preferences(&self) -> Preferences {
        let Some(controls) = self.ivars().controls.get() else {
            return Preferences::load_stored();
        };

        let tag = controls.terminal_popup.selectedTag();
        let terminal = usize::try_from(tag)
            .ok()
            .and_then(TerminalApp::from_index)
            .unwrap_or_default();

        let custom_command = controls.custom_cmd_field.stringValue().to_string();
        let use_tmux = controls.tmux_checkbox.state() == NSControlStateValueOn;
        let tmux_session = controls.tmux_session_field.stringValue().to_string();
        let nvim_bin = controls.nvim_bin_field.stringValue().to_string();
        let nvim_args = controls.nvim_args_field.stringValue().to_string();
        let nvim_server = controls.nvim_server_field.stringValue().to_string();

        Preferences {
            terminal,
            custom_command,
            use_tmux,
            tmux_session,
            nvim_bin,
            nvim_args,
            nvim_server,
        }
    }

    fn save_current_preferences(&self) {
        self.read_preferences().save();
    }

    fn update_control_states(&self) {
        let Some(controls) = self.ivars().controls.get() else {
            return;
        };

        let is_custom =
            controls.terminal_popup.selectedTag() == TerminalApp::Custom.index() as isize;
        controls.custom_cmd_field.setEnabled(is_custom);

        let use_tmux = controls.tmux_checkbox.state() == NSControlStateValueOn;
        controls.tmux_session_field.setEnabled(use_tmux);
    }

    fn set_status(&self, msg: &str, is_error: bool) {
        let Some(controls) = self.ivars().controls.get() else {
            return;
        };
        controls
            .status_label
            .setStringValue(&NSString::from_str(msg));
        let color = if is_error {
            NSColor::systemRedColor()
        } else {
            NSColor::secondaryLabelColor()
        };
        controls.status_label.setTextColor(Some(&color));
    }
}

fn populate_terminal_popup(mtm: MainThreadMarker, popup: &NSPopUpButton, selected: TerminalApp) {
    popup.removeAllItems();

    let Some(menu) = popup.menu() else {
        return;
    };

    for &term in TerminalApp::ALL {
        if term == TerminalApp::Custom {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
        }

        let label = if term == TerminalApp::Custom || term.is_installed() {
            term.display_name().to_string()
        } else {
            format!("{} (Not Installed)", term.display_name())
        };

        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(&label),
                None,
                &NSString::from_str(""),
            )
        };
        item.setTag(term.index() as isize);
        menu.addItem(&item);
    }

    popup.selectItemWithTag(selected.index() as isize);
}

fn make_label(
    mtm: MainThreadMarker,
    text: &str,
    font_size: f64,
    bold: bool,
    secondary: bool,
    alignment: NSTextAlignment,
) -> Retained<NSTextField> {
    let field = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    let font = if bold {
        NSFont::boldSystemFontOfSize(font_size)
    } else {
        NSFont::systemFontOfSize(font_size)
    };
    field.setFont(Some(&font));
    field.setAlignment(alignment);
    if secondary {
        field.setTextColor(Some(&NSColor::secondaryLabelColor()));
    }
    field
}

fn make_input_field(
    mtm: MainThreadMarker,
    value: &str,
    placeholder: &str,
    frame: NSRect,
) -> Retained<NSTextField> {
    let field = NSTextField::initWithFrame(NSTextField::alloc(mtm), frame);
    field.setEditable(true);
    field.setSelectable(true);
    field.setBezeled(true);
    field.setDrawsBackground(true);
    field.setStringValue(&NSString::from_str(value));
    field.setPlaceholderString(Some(&NSString::from_str(placeholder)));
    field.setFont(Some(&NSFont::systemFontOfSize(13.0)));
    field
}

/// Installs standard App + Edit menus so Cmd+Q, Cmd+W, and Cmd+C/V/X/A work
/// natively inside the Preferences window.
fn setup_main_menu(mtm: MainThreadMarker, app: &NSApplication) {
    let main_menu = NSMenu::new(mtm);

    // App menu
    let app_menu_item = NSMenuItem::new(mtm);
    let app_menu = NSMenu::new(mtm);
    let quit_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str("Quit NeoText"),
            Some(sel!(terminate:)),
            &NSString::from_str("q"),
        )
    };
    app_menu.addItem(&quit_item);
    app_menu_item.setSubmenu(Some(&app_menu));
    main_menu.addItem(&app_menu_item);

    // Edit menu
    let edit_menu_item = NSMenuItem::new(mtm);
    let edit_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Edit"));
    for (title, action, key) in [
        ("Cut", sel!(cut:), "x"),
        ("Copy", sel!(copy:), "c"),
        ("Paste", sel!(paste:), "v"),
        ("Select All", sel!(selectAll:), "a"),
    ] {
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            )
        };
        edit_menu.addItem(&item);
    }
    edit_menu_item.setSubmenu(Some(&edit_menu));
    main_menu.addItem(&edit_menu_item);

    // Window menu (Cmd+W to close)
    let window_menu_item = NSMenuItem::new(mtm);
    let window_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Window"));
    let close_item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str("Close"),
            Some(sel!(performClose:)),
            &NSString::from_str("w"),
        )
    };
    window_menu.addItem(&close_item);
    window_menu_item.setSubmenu(Some(&window_menu));
    main_menu.addItem(&window_menu_item);

    app.setMainMenu(Some(&main_menu));
}
