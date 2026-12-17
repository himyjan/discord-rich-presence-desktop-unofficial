//! Discord Rich Presence worker core.
//!
//! Mirrors Kizzy-Enhanced's `RpcManager` / `KizzyRPC` behavior: each RPC type
//! (Media, Manual, Custom, App Detection) runs in its own isolated
//! [`RpcSession`] with its own Discord transport. The *connection method*
//! (OAuth2 / Gateway / Local IPC) is orthogonal to the RPC type and is selected
//! when the session is created.
//!
//! Presence updates are deduplicated, paced, and reassembled from [`CommonRpc`]
//! before being dispatched over the transport.
//!
//! All comments are in English following Rust team best practices.

use std::sync::mpsc;
use std::sync::atomic::Ordering;

use crate::presence::PresenceDraft;
use crate::rpc_core::manager::{RpcManager, RpcType};
use crate::rpc_core::models::ConnectionMethod;
use crate::rpc_core::models::{activity_type, ActivityButton, CommonRpc, RpcImage};
use crate::rpc_core::session::RpcSession;
use crate::token_store;
use crate::{MainWindow, RpcModeFlags};

/// Commands accepted by the RPC worker.
#[derive(Debug)]
pub enum Command {
    Start {
        mode: Mode,
        application_id: String,
        presence: Option<PresenceDraft>,
    },
    Update {
        mode: Mode,
        presence: PresenceDraft,
    },
    Clear(Mode),
    Stop(Mode),
}

/// RPC entry type. Media, Manual, Custom and App Detection are the four
/// supported RPC types; each runs in its own isolated session.
///
/// The connection method (OAuth2 / Gateway / Local IPC) is orthogonal and is
/// tracked separately via [`crate::rpc_core::manager::ConnectionMethod`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Mode {
    Media,
    Manual,
    Custom,
    AppDetection,
}

impl Mode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "Media" => Some(Self::Media),
            "Manual" => Some(Self::Manual),
            "Custom" => Some(Self::Custom),
            "App Detection" => Some(Self::AppDetection),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Media => "Media",
            Self::Manual => "Manual",
            Self::Custom => "Custom",
            Self::AppDetection => "App Detection",
        }
    }

    pub fn rpc_type(self) -> RpcType {
        match self {
            Self::Media => RpcType::Media,
            Self::Manual => RpcType::Manual,
            Self::Custom => RpcType::Custom,
            Self::AppDetection => RpcType::AppDetection,
        }
    }

    pub fn instance_id(self) -> &'static str {
        self.rpc_type().instance_id()
    }
}

/// Runs the RPC worker loop on a dedicated background thread.
///
/// Each [`Command`] is processed sequentially. [`RpcManager`] owns isolated
/// [`RpcSession`] instances so Media, Manual, Custom and App Detection can all
/// run in parallel without sharing a Discord transport.
pub fn run_worker(
    commands: mpsc::Receiver<Command>,
    ui: slint::Weak<MainWindow>,
    mode_flags: std::sync::Arc<RpcModeFlags>,
) {
    let manager = RpcManager::new();
    let manager = std::sync::Arc::new(manager);

    while let Ok(command) = commands.recv() {
        match command {
            Command::Start {
                mode,
                application_id,
                presence,
            } => {
                if let Err(error) =
                    handle_start(&manager, &ui, &mode_flags, mode, &application_id, presence.as_ref())
                {
                    set_ui_state(&ui, &mode_flags, false, error);
                }
            }
            Command::Update { mode, presence } => {
                handle_update(&manager, &ui, &mode_flags, mode, presence);
            }
            Command::Clear(mode) => {
                handle_clear(&manager, &ui, &mode_flags, mode);
            }
            Command::Stop(mode) => {
                handle_stop(&manager, &ui, &mode_flags, mode);
            }
        }
    }
}

/// Handle `Command::Start`.
///
/// `connection_method` is read from `mode_flags` / the UI-selected connection
/// method (OAuth2 / Gateway / Local IPC) and passed to [`RpcSession::connect`]
/// so the same RPC type can run over OAuth2, Gateway or Local IPC.
fn handle_start(
    manager: &std::sync::Arc<RpcManager>,
    ui: &slint::Weak<MainWindow>,
    mode_flags: &std::sync::Arc<RpcModeFlags>,
    mode: Mode,
    application_id: &str,
    presence: Option<&PresenceDraft>,
) -> Result<(), String> {
    set_ui_connecting(ui, true, "Connecting to Discord...");

    // Validate application id and presence before starting.
    if let Some(presence) = presence {
        validate_application_id(application_id)?;
        validate_presence(presence)?;
    } else {
        validate_application_id(application_id)?;
    }

    let application_id = application_id.trim().to_owned();

    // Reject application-id collisions across active modes.
    let active_types = manager.active_types();
    if active_types
        .iter()
        .any(|t| t.instance_id() != mode.instance_id() && app_id_for_type(t) == application_id)
    {
        return Err(
            "Each active RPC mode needs a different Discord Application ID.".into(),
        );
    }

    // Resolve the connection method for this mode. Default to LocalIpc.
    let connection_method = mode_flags.connection_method();

    // If this mode is already active, just update/clear presence on it.
    let already_active = manager
        .active_types()
        .iter()
        .any(|t| t.instance_id() == mode.instance_id());
    if already_active {
        match presence {
            Some(p) => {
                let application_id = manager
                    .application_id_for(mode.rpc_type(), connection_method)
                    .unwrap_or_else(|| mode.instance_id().to_owned());
                let common = draft_to_common(p, &application_id);
                match manager.update_presence(
                    mode.instance_id(),
                    &common,
                    true,
                    None,
                    false,
                    100,
                ) {
                    Ok(true) => set_ui_state(
                        ui,
                        mode_flags,
                        false,
                        format!("{} RPC activity updated.", mode.label()),
                    ),
                    Ok(false) => {} // deduped: no change
                    Err(error) => {
                        let _ = manager.stop_instance(mode.instance_id());
                        set_ui_state(
                            ui,
                            mode_flags,
                            false,
                            format!("Could not update {} RPC activity: {error}", mode.label()),
                        );
                    }
                }
            }
            None => {
                if let Err(error) = manager.clear_presence(mode.instance_id()) {
                    set_ui_state(
                        ui,
                        mode_flags,
                        false,
                        format!("Could not clear {} RPC activity: {error}", mode.label()),
                    );
                }
            }
        }
        set_ui_state(
            ui,
            mode_flags,
            false,
            format!("{} RPC connected to Discord.", mode.label()),
        );
        return Ok(());
    }

    // Connect a new isolated session for this mode.
    match mode.rpc_type() {
        RpcType::Media | RpcType::Manual | RpcType::Custom | RpcType::AppDetection => {
            // Resolve token for Gateway method.
            let token = if connection_method == ConnectionMethod::Gateway {
                Some(
                    token_store::load()?
                        .map(|t| (*t).clone())
                        .ok_or_else(|| {
                            "No Discord bot token found. Log in via Gateway first.".to_string()
                        })?,
                )
            } else {
                None
            };

            let mut session =
                RpcSession::connect(&application_id, connection_method, token.as_deref())?;
            match presence {
                Some(p) => {
                    let common = draft_to_common(p, &application_id);
                    session.update_rpc(&common, true, None, false, 100)?;
                }
                None => {
                    session.clear_presence()?;
                }
            }
            // Register the session with the manager so future Update/Clear route to it.
            manager.register_session(
                mode.instance_id(),
                mode.rpc_type(),
                connection_method,
                &application_id,
                session,
            )?;
            // Mark the mode as active in the manager.
            let _ = manager.switch_to_one(
                mode.rpc_type(),
                true,
                connection_method,
                &application_id,
            );
            set_ui_state(
                ui,
                mode_flags,
                false,
                format!("{} RPC connected to Discord.", mode.label()),
            );
            Ok(())
        }
    }
}

/// Handle `Command::Update`.
fn handle_update(
    manager: &std::sync::Arc<RpcManager>,
    ui: &slint::Weak<MainWindow>,
    mode_flags: &std::sync::Arc<RpcModeFlags>,
    mode: Mode,
    presence: PresenceDraft,
) {
    if let Err(message) = validate_presence(&presence) {
        set_ui_state(ui, mode_flags, false, message);
        return;
    }
    let connection_method = mode_flags.connection_method();
    let application_id = manager
        .application_id_for(mode.rpc_type(), connection_method)
        .unwrap_or_else(|| mode.instance_id().to_owned());
    let common = draft_to_common(&presence, &application_id);
    let result = manager.update_presence(
        mode.instance_id(),
        &common,
        true,
        None,
        false,
        100,
    );
    match result {
        Ok(true) => set_ui_state(
            ui,
            mode_flags,
            false,
            format!("{} RPC activity updated.", mode.label()),
        ),
        Ok(false) => {} // deduped
        Err(error) => {
            let _ = manager.stop_instance(mode.instance_id());
            set_ui_state(
                ui,
                mode_flags,
                false,
                format!("Could not update desktop activity: {error}"),
            );
        }
    }
}

/// Handle `Command::Clear`.
fn handle_clear(
    manager: &std::sync::Arc<RpcManager>,
    ui: &slint::Weak<MainWindow>,
    mode_flags: &std::sync::Arc<RpcModeFlags>,
    mode: Mode,
) {
    if let Err(error) = manager.clear_presence(mode.instance_id()) {
        set_ui_state(
            ui,
            mode_flags,
            false,
            format!("Could not clear {} RPC activity: {error}", mode.label()),
        );
    }
}

/// Handle `Command::Stop`.
fn handle_stop(
    manager: &std::sync::Arc<RpcManager>,
    ui: &slint::Weak<MainWindow>,
    mode_flags: &std::sync::Arc<RpcModeFlags>,
    mode: Mode,
) {
    set_ui_connecting(ui, true, "Disconnecting...");
    let result = manager.stop_instance(mode.instance_id());
    match result {
        Ok(()) => set_ui_state(
            ui,
            mode_flags,
            false,
            format!("{} RPC disconnected.", mode.label()),
        ),
        Err(error) => set_ui_state(
            ui,
            mode_flags,
            false,
            format!("{} RPC disconnected with an error: {error}", mode.label()),
        ),
    }
}

/// Returns the configured application id for an [`RpcType`] (placeholder key).
fn app_id_for_type(rpc_type: &RpcType) -> String {
    rpc_type.instance_id().to_owned()
}

/// Converts a [`PresenceDraft`] into a [`CommonRpc`] for dispatch.
fn draft_to_common(draft: &PresenceDraft, application_id: &str) -> CommonRpc {
    let activity_type = match draft.activity_type {
        2 => activity_type::LISTENING,
        3 => activity_type::WATCHING,
        5 => activity_type::COMPETING,
        _ => activity_type::PLAYING,
    };

    let mut buttons = Vec::new();
    if !draft.button1_label.trim().is_empty() && !draft.button1_url.trim().is_empty() {
        buttons.push((
            Some(draft.button1_label.trim().to_owned()),
            Some(draft.button1_url.trim().to_owned()),
        ));
    }
    if !draft.button2_label.trim().is_empty() && !draft.button2_url.trim().is_empty() {
        buttons.push((
            Some(draft.button2_label.trim().to_owned()),
            Some(draft.button2_url.trim().to_owned()),
        ));
    }

    let large_image = if !draft.large_image.trim().is_empty() {
        Some(RpcImage::ExternalImage {
            image: draft.large_image.trim().to_owned(),
        })
    } else {
        None
    };
    let small_image = if !draft.small_url.trim().is_empty() {
        Some(RpcImage::ExternalImage {
            image: draft.small_url.trim().to_owned(),
        })
    } else {
        None
    };

    let timestamps = draft.timestamps();
    let (start_offset, end_offset) = match timestamps {
        Some((start, end)) => (
            start.map(|ms| std::time::Duration::from_millis(ms as u64)),
            end.map(|ms| std::time::Duration::from_millis(ms as u64)),
        ),
        None => (None, None),
    };

    CommonRpc {
        name: draft.name.trim().to_owned(),
        type_: activity_type,
        details: nonempty(&draft.details),
        details_url: nonempty(&draft.details_url),
        state: nonempty(&draft.state),
        state_url: nonempty(&draft.state_url),
        application_id: application_id.to_owned(),
        parent_application_id: String::new(),
        start_offset,
        end_offset,
        assets: None,
        party: None,
        secrets: None,
        buttons: buttons
            .into_iter()
            .map(|(l, u)| ActivityButton {
                label: l.unwrap_or_default(),
                url: u.unwrap_or_default(),
            })
            .collect(),
        platform: None,
        flags: 0,
        url: nonempty(&draft.large_url).or_else(|| nonempty(&draft.details_url)),
        status_display_type: status_display_code(&draft.status_display_type),
        status: None,
        source: "desktop".into(),
        large_image,
        small_image,
        large_text: nonempty(&draft.large_text),
        small_text: None,
        large_url: nonempty(&draft.large_url),
        small_url: nonempty(&draft.small_url),
        small_image_channel_url: None,
        package_name: String::new(),
        app_package: String::new(),
        app_name: draft.name.trim().to_owned(),
        media_url: nonempty(&draft.details_url),
        album_url: None,
        playlist_url: None,
        large_text_is_playlist: false,
        channel_url: nonempty(&draft.state_url),
        playback_state: None,
        paused: false,
        paused_position_ms: None,
        party_current_size: None,
        party_max_size: None,
        is_music_metadata: false,
    }
}

/// Validate that the application id is numeric and non-empty.
fn validate_application_id(application_id: &str) -> Result<(), String> {
    let application_id = application_id.trim();
    if application_id.is_empty() || !application_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("Enter the numeric Application ID from the Discord Developer Portal.".into());
    }
    Ok(())
}

/// Validate a presence draft.
fn validate_presence(presence: &PresenceDraft) -> Result<(), String> {
    presence.validate()?;
    if presence.details.trim().is_empty() && presence.state.trim().is_empty() {
        return Err("Enter activity details or state before connecting.".into());
    }
    Ok(())
}

/// Returns `Some(status_display_code)` for a known display type label.
fn status_display_code(value: &str) -> Option<i32> {
    match value {
        "Name" => Some(0),
        "State" => Some(1),
        "Details" => Some(2),
        _ => None,
    }
}

/// Returns `Some(trimmed)` when the string is non-empty after trimming.
fn nonempty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn set_ui_connecting(ui: &slint::Weak<MainWindow>, connecting: bool, message: &str) {
    let ui = ui.clone();
    let message = message.to_owned();
    if let Err(error) = slint::invoke_from_event_loop(move || {
        if let Some(window) = ui.upgrade() {
            window.set_connecting(connecting);
            window.set_connection_status(message.into());
        }
    }) {
        eprintln!("Could not update the Discord connection status: {error}");
    }
}

fn set_ui_state(
    ui: &slint::Weak<MainWindow>,
    mode_flags: &std::sync::Arc<RpcModeFlags>,
    connecting: bool,
    message: String,
) {
    let media_enabled = mode_flags.media.load(Ordering::Relaxed);
    let manual_enabled = mode_flags.manual.load(Ordering::Relaxed);
    let custom_enabled = mode_flags.custom.load(Ordering::Relaxed);
    let app_detection_enabled = mode_flags.app_detection.load(Ordering::Relaxed);

    let ui = ui.clone();
    if let Err(error) = slint::invoke_from_event_loop(move || {
        if let Some(window) = ui.upgrade() {
            window.set_connected(manual_enabled);
            window.set_connecting(connecting);
            window.set_rpc_media_enabled(media_enabled);
            window.set_rpc_manual_enabled(manual_enabled);
            window.set_rpc_custom_enabled(custom_enabled);
            window.set_connection_status(message.into());
        }
    }) {
        eprintln!("Could not update the Discord connection status: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presence::{PresenceDraft, TimestampMode};

    fn presence() -> PresenceDraft {
        PresenceDraft {
            name: "Discord Rich Presence Desktop (UnOfficial)".into(),
            details: "Listening to music".into(),
            state: String::new(),
            activity_type: 2,
            playing: false,
            position_seconds: 0,
            duration_seconds: 0,
            large_image: String::new(),
            large_text: String::new(),
            details_url: String::new(),
            state_url: String::new(),
            large_url: String::new(),
            small_url: String::new(),
            status_display_type: String::new(),
            button1_label: String::new(),
            button1_url: String::new(),
            button2_label: String::new(),
            button2_url: String::new(),
            timestamp_mode: TimestampMode::Media,
            custom_start_timestamp_ms: None,
            custom_end_timestamp_ms: None,
        }
    }

    #[test]
    fn requires_a_numeric_application_id() {
        assert!(validate_application_id("123456789012345678").is_ok());
        assert!(validate_application_id("not-an-id").is_err());
        assert!(validate_application_id("").is_err());
    }

    #[test]
    fn rejects_empty_or_invalid_activity() {
        let mut invalid = presence();
        invalid.details.clear();
        assert!(validate_presence(&invalid).is_err());

        invalid.details = "Listening".into();
        invalid.button1_label = "Open".into();
        assert!(validate_presence(&invalid).is_err());
    }

    #[test]
    fn parses_supported_rpc_modes() {
        assert_eq!(Mode::parse("Media"), Some(Mode::Media));
        assert_eq!(Mode::parse("Manual"), Some(Mode::Manual));
        assert_eq!(Mode::parse("Custom"), Some(Mode::Custom));
        assert_eq!(Mode::parse("App Detection"), Some(Mode::AppDetection));
        assert_eq!(Mode::parse("Unknown"), None);
    }

    #[test]
    fn draft_to_common_maps_fields() {
        let draft = presence();
        let common = draft_to_common(&draft, "123456789012345678");
        assert_eq!(common.name, "Discord Rich Presence Desktop (UnOfficial)");
        assert_eq!(common.type_, activity_type::LISTENING);
        assert_eq!(common.application_id, "123456789012345678");
        assert_eq!(common.details.as_deref(), Some("Listening to music"));
    }
}
