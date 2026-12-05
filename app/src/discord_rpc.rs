use discord_rich_presence::{DiscordIpc, DiscordIpcClient};
use std::{collections::HashMap, sync::mpsc};

use crate::{MainWindow, presence::PresenceDraft};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Mode {
    Media,
    Manual,
    Custom,
}

impl Mode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "Media" => Some(Self::Media),
            "Manual" => Some(Self::Manual),
            "Custom" => Some(Self::Custom),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Media => "Media",
            Self::Manual => "Manual",
            Self::Custom => "Custom",
        }
    }
}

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

struct Session {
    application_id: String,
    client: DiscordIpcClient,
}

pub fn run_worker(
    commands: mpsc::Receiver<Command>,
    ui: slint::Weak<MainWindow>,
    mode_flags: std::sync::Arc<crate::RpcModeFlags>,
) {
    let mut sessions = HashMap::<Mode, Session>::new();

    while let Ok(command) = commands.recv() {
        match command {
            Command::Start {
                mode,
                application_id,
                presence,
            } => {
                set_ui_connecting(&ui, true, "Connecting to Discord desktop...");

                if let Some(presence) = presence.as_ref()
                    && let Err(message) = validate(&application_id, presence)
                {
                    set_ui_state(&ui, &sessions, &mode_flags, false, message);
                    continue;
                }
                if presence.is_none()
                    && let Err(message) = validate_application_id(&application_id)
                {
                    set_ui_state(&ui, &sessions, &mode_flags, false, message);
                    continue;
                }

                let application_id = application_id.trim().to_owned();
                if application_id_conflicts(
                    sessions.iter().map(|(active_mode, session)| {
                        (*active_mode, session.application_id.as_str())
                    }),
                    mode,
                    &application_id,
                ) {
                    set_ui_state(
                        &ui,
                        &sessions,
                        &mode_flags,
                        false,
                        "Each active RPC mode needs a different Discord Application ID.".into(),
                    );
                    continue;
                }

                let reuse_session = sessions
                    .get(&mode)
                    .is_some_and(|session| session.application_id == application_id);
                if reuse_session {
                    let result = sessions.get_mut(&mode).map(|session| match presence {
                        Some(presence) => session.client.set_activity(presence.ipc_activity()),
                        None => session.client.clear_activity(),
                    });
                    match result {
                        Some(Ok(())) => set_ui_state(
                            &ui,
                            &sessions,
                            &mode_flags,
                            false,
                            format!("{} RPC connected to Discord desktop.", mode.label()),
                        ),
                        Some(Err(error)) => {
                            let message = match remove_session(&mut sessions, mode) {
                                Ok(()) => format!(
                                    "Could not update {} RPC activity: {error}",
                                    mode.label()
                                ),
                                Err(close_error) => format!(
                                    "Could not update {} RPC activity: {error}; closing its session also failed: {close_error}",
                                    mode.label()
                                ),
                            };
                            set_ui_state(&ui, &sessions, &mode_flags, false, message);
                        }
                        None => {}
                    }
                    continue;
                }

                let mut next = DiscordIpcClient::new(&application_id);
                if let Err(error) = next.connect() {
                    set_ui_state(
                        &ui,
                        &sessions,
                        &mode_flags,
                        false,
                        format!(
                            "Could not connect to Discord desktop. Make sure Discord is running: {error}"
                        ),
                    );
                    continue;
                }

                if let Some(presence) = presence
                    && let Err(error) = next.set_activity(presence.ipc_activity())
                {
                    let close_error = next.close().err();
                    let message = match close_error {
                        Some(close_error) => {
                            format!(
                                "Could not set activity: {error}; closing IPC also failed: {close_error}"
                            )
                        }
                        None => format!("Could not set activity: {error}"),
                    };
                    set_ui_state(&ui, &sessions, &mode_flags, false, message);
                    continue;
                }

                let previous = sessions.insert(
                    mode,
                    Session {
                        application_id,
                        client: next,
                    },
                );
                if let Some(mut previous) = previous
                    && let Err(error) = close_client(&mut previous.client)
                {
                    eprintln!("Failed to close replaced {mode:?} Discord IPC: {error}");
                }
                set_ui_state(
                    &ui,
                    &sessions,
                    &mode_flags,
                    false,
                    format!("{} RPC connected to Discord desktop.", mode.label()),
                );
            }
            Command::Update { mode, presence } => {
                if let Err(message) = validate_presence(&presence) {
                    set_ui_state(&ui, &sessions, &mode_flags, false, message);
                    continue;
                }
                let result = sessions
                    .get_mut(&mode)
                    .map(|session| session.client.set_activity(presence.ipc_activity()));
                match result {
                    Some(Ok(())) => set_ui_state(
                        &ui,
                        &sessions,
                        &mode_flags,
                        false,
                        format!("{} RPC activity updated.", mode.label()),
                    ),
                    None => {}
                    Some(Err(error)) => {
                        let message = match remove_session(&mut sessions, mode) {
                            Ok(()) => format!("Could not update desktop activity: {error}"),
                            Err(close_error) => format!(
                                "Could not update desktop activity: {error}; closing its session also failed: {close_error}"
                            ),
                        };
                        set_ui_state(&ui, &sessions, &mode_flags, false, message);
                    }
                }
            }
            Command::Clear(mode) => {
                if let Some(session) = sessions.get_mut(&mode)
                    && let Err(error) = session.client.clear_activity()
                {
                    set_ui_state(
                        &ui,
                        &sessions,
                        &mode_flags,
                        false,
                        format!("Could not clear {} RPC activity: {error}", mode.label()),
                    );
                }
            }
            Command::Stop(mode) => {
                set_ui_connecting(&ui, true, "Disconnecting...");
                let result = remove_session(&mut sessions, mode);
                match result {
                    Ok(()) => set_ui_state(
                        &ui,
                        &sessions,
                        &mode_flags,
                        false,
                        format!("{} RPC disconnected.", mode.label()),
                    ),
                    Err(error) => {
                        set_ui_state(
                            &ui,
                            &sessions,
                            &mode_flags,
                            false,
                            format!("{} RPC disconnected with an error: {error}", mode.label()),
                        );
                    }
                }
            }
        }
    }

    fn remove_session(sessions: &mut HashMap<Mode, Session>, mode: Mode) -> Result<(), String> {
        match sessions.remove(&mode) {
            Some(mut session) => close_client(&mut session.client),
            None => Ok(()),
        }
    }

    for (mode, mut session) in sessions {
        if let Err(error) = close_client(&mut session.client) {
            eprintln!("Failed to close {mode:?} Discord IPC during shutdown: {error}");
        }
    }
}

fn close_client(client: &mut DiscordIpcClient) -> Result<(), String> {
    let clear_result = client.clear_activity().map_err(|error| error.to_string());
    let close_result = client.close().map_err(|error| error.to_string());

    match (clear_result, close_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(clear_error), Ok(())) => Err(format!("could not clear activity: {clear_error}")),
        (Ok(()), Err(close_error)) => Err(format!("could not close IPC: {close_error}")),
        (Err(clear_error), Err(close_error)) => Err(format!(
            "could not clear activity: {clear_error}; could not close IPC: {close_error}"
        )),
    }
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
    sessions: &HashMap<Mode, Session>,
    mode_flags: &crate::RpcModeFlags,
    connecting: bool,
    message: String,
) {
    let media_enabled = sessions.contains_key(&Mode::Media);
    let manual_enabled = sessions.contains_key(&Mode::Manual);
    let custom_enabled = sessions.contains_key(&Mode::Custom);
    mode_flags.set(Mode::Media, media_enabled);
    mode_flags.set(Mode::Manual, manual_enabled);
    mode_flags.set(Mode::Custom, custom_enabled);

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

fn validate(application_id: &str, presence: &PresenceDraft) -> Result<(), String> {
    validate_application_id(application_id)?;
    validate_presence(presence)
}

fn validate_application_id(application_id: &str) -> Result<(), String> {
    let application_id = application_id.trim();
    if application_id.is_empty() || !application_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("Enter the numeric Application ID from the Discord Developer Portal.".into());
    }
    Ok(())
}

fn validate_presence(presence: &PresenceDraft) -> Result<(), String> {
    presence.validate()?;
    if presence.details.trim().is_empty() && presence.state.trim().is_empty() {
        return Err("Enter activity details or state before connecting.".into());
    }
    Ok(())
}

fn application_id_conflicts<'a>(
    active_sessions: impl IntoIterator<Item = (Mode, &'a str)>,
    mode: Mode,
    application_id: &str,
) -> bool {
    active_sessions
        .into_iter()
        .any(|(active_mode, active_id)| active_mode != mode && active_id == application_id)
}

#[cfg(test)]
mod tests {
    use super::{Mode, application_id_conflicts, validate, validate_presence};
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
        assert!(validate("123456789012345678", &presence()).is_ok());
        assert!(validate("not-an-id", &presence()).is_err());
        assert!(validate("", &presence()).is_err());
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
    fn simultaneous_modes_require_distinct_application_ids() {
        let active_sessions = [(Mode::Media, "123")];
        assert!(application_id_conflicts(
            active_sessions,
            Mode::Manual,
            "123"
        ));
        assert!(!application_id_conflicts(
            active_sessions,
            Mode::Manual,
            "456"
        ));
        assert!(!application_id_conflicts(
            active_sessions,
            Mode::Media,
            "123"
        ));
    }

    #[test]
    fn parses_supported_rpc_modes() {
        assert_eq!(Mode::parse("Media"), Some(Mode::Media));
        assert_eq!(Mode::parse("Manual"), Some(Mode::Manual));
        assert_eq!(Mode::parse("Custom"), Some(Mode::Custom));
        assert_eq!(Mode::parse("Unknown"), None);
    }
}
