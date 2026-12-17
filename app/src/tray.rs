//! Cross-platform system tray (Menu Bar / System Tray) for Discord Rich Presence.
//!
//! Uses [`tray-icon`] (maintained by the Tauri team) which binds to the native
//! APIs on each platform:
//! - macOS: Menu Bar (NSStatusItem)
//! - Windows: System Tray (Shell_NotifyIcon)
//! - Linux: AppIndicator / Ayatana AppIndicator
//!
//! This crate does not pull in a heavy GUI framework; it only uses native APIs,
//! keeping memory footprint low (a few MB) which is ideal for a 24/7 background
//! Discord RPC daemon.
//!
//! All comments are in English following Rust team best practices.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use slint::{Weak, invoke_from_event_loop};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};

/// Handle to the system tray icon and its menu items.
///
/// Note: [`MenuItem`] and [`MenuId`] from `tray_icon` wrap `Rc` internally, so
/// they cannot be sent across threads. We therefore capture their `Debug`
/// string representation at construction time and compare against that string
/// in the cross-thread menu event handler.
pub struct TrayApp {
    _tray: Option<tray_icon::TrayIcon>,
    /// Debug string of the "Enable / Pause RPC" menu item id, used for
    /// thread-safe comparison in the menu event handler.
    toggle_id_str: String,
    /// Debug string of the "Quit" menu item id.
    quit_id_str: String,
    /// Whether RPC is currently enabled (shared with UI).
    rpc_enabled: Arc<AtomicBool>,
}

impl TrayApp {
    /// Creates the system tray icon with a right-click menu.
    ///
    /// # Arguments
    ///
    /// * `weak_ui` - Weak reference to the Slint `MainWindow` so the tray can
    ///   safely wake / update the UI from the tray event thread without keeping
    ///   the window alive.
    /// * `rpc_enabled` - Shared atomic flag reflecting whether RPC is active.
    ///
    /// # Platform notes
    ///
    /// - **macOS**: Add `LSUIElement = true` to `Info.plist` so only the Menu
    ///   Bar icon shows (no Dock icon). The tray icon must be created and kept
    ///   alive on the main thread.
    /// - **Windows**: Compile with `#![windows_subsystem = "windows"]` in
    ///   `main.rs` (release builds) to avoid a flashing console window.
    /// - **Linux**: Requires `libayatana-appindicator3-dev` (or
    ///   `libappindicator3-dev`) installed on the system.
    pub fn new(weak_ui: Weak<crate::MainWindow>, rpc_enabled: Arc<AtomicBool>) -> Self {
        let menu = Menu::new();

        let toggle_item = MenuItem::new("Enable / Pause RPC", true, None);
        let quit_item = MenuItem::new("Quit", true, None);

        // Capture Debug string representations before the menu is moved into
        // the tray builder (MenuItem/MenuId are !Send due to internal Rc).
        let toggle_id_str = format!("{:?}", toggle_item.id());
        let quit_id_str = format!("{:?}", quit_item.id());

        menu.append(&toggle_item).expect("tray menu append toggle");
        menu.append(&PredefinedMenuItem::separator()).expect("tray menu append separator");
        menu.append(&quit_item).expect("tray menu append quit");

        let icon = load_icon(include_bytes!("../assets/icon.png"));

        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("Discord Rich Presence Desktop (UnOfficial)")
            .with_icon(icon)
            .build()
            .expect("tray icon should build");

        // Forward tray-icon menu events into the Slint event loop so UI updates
        // happen on the Slint main thread (thread-safe).
        let weak_for_menu = weak_ui.clone();
        let rpc_enabled_for_menu = rpc_enabled.clone();
        let toggle_id_for_menu = toggle_id_str.clone();
        let quit_id_for_menu = quit_id_str.clone();
        tray_icon::menu::MenuEvent::set_event_handler(Some(
            move |event: tray_icon::menu::MenuEvent| {
                let weak = weak_for_menu.clone();
                let enabled = rpc_enabled_for_menu.clone();
                let event_id_str = format!("{:?}", event.id);
                match event_id_str.as_str() {
                    id if id == toggle_id_for_menu.as_str() => {
                        let current = enabled.load(Ordering::Relaxed);
                        enabled.store(!current, Ordering::Relaxed);
                        let _ = invoke_from_event_loop(move || {
                            if let Some(window) = weak.upgrade() {
                                window.set_connection_status(
                                    if !current {
                                        "RPC enabled from tray".into()
                                    } else {
                                        "RPC paused from tray".into()
                                    },
                                );
                            }
                        });
                    }
                    id if id == quit_id_for_menu.as_str() => {
                        let _ = invoke_from_event_loop(move || {
                            std::process::exit(0);
                        });
                    }
                    _ => {}
                }
            },
        ));

        Self {
            _tray: Some(tray),
            toggle_id_str,
            quit_id_str,
            rpc_enabled,
        }
    }

    /// Returns whether RPC is currently enabled according to the tray toggle.
    pub fn is_rpc_enabled(&self) -> bool {
        self.rpc_enabled.load(Ordering::Relaxed)
    }
}

impl Drop for TrayApp {
    fn drop(&mut self) {
        // Best-effort cleanup: dropping the tray icon removes it from the
        // system tray (tray-icon 0.21 does not expose a public hide/remove).
        let _ = self._tray.take();
    }
}

/// Loads a PNG icon from embedded bytes into a [`tray_icon::Icon`].
///
/// Expects a 32×32 (or similar) PNG. Returns a fallback empty icon if decoding
/// fails so the tray still shows (albeit without a meaningful image).
fn load_icon(bytes: &[u8]) -> Icon {
    let img = match image::load_from_memory(bytes) {
        Ok(img) => img.into_rgba8(),
        Err(_) => {
            // Fallback: 16×16 transparent icon so the tray still renders.
            return Icon::from_rgba(vec![0; 16 * 16 * 4], 16, 16).unwrap();
        }
    };
    let (width, height) = img.dimensions();
    Icon::from_rgba(img.into_raw(), width, height).expect("tray icon should build from RGBA")
}
