//! RPC application-id settings persistence.
//!
//! Stores per-mode Discord Application IDs (Media, Manual, Custom, Gateway)
//! in a JSON preference file with atomic writes and debounced saves.
//!
//! All comments are in English following Rust team best practices.

use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{ErrorKind, Write},
    sync::mpsc::{self, Receiver},
    time::Duration,
};

use crate::localization::{preference_path, read_preference_file};

const FILE_NAME: &str = "rpc-application-ids.json";
const SAVE_DEBOUNCE: Duration = Duration::from_millis(400);

/// Saved Discord Application IDs per RPC mode.
///
/// Each field holds the numeric Application ID from the Discord Developer Portal.
/// An empty string means "fall back to the global Application ID".
#[derive(Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct ApplicationIds {
    /// Media RPC application id.
    pub media: String,
    /// Manual RPC application id.
    pub manual: String,
    /// Custom RPC application id.
    pub custom: String,
    /// Gateway (Bot) RPC application id.
    pub gateway: String,
}

impl ApplicationIds {
    /// Trims whitespace from every field.
    fn normalize(&mut self) {
        self.media = self.media.trim().to_owned();
        self.manual = self.manual.trim().to_owned();
        self.custom = self.custom.trim().to_owned();
        self.gateway = self.gateway.trim().to_owned();
    }

    /// Validates that every non-empty id contains only ASCII digits.
    fn validate(&self) -> Result<(), String> {
        for (mode, application_id) in [
            ("Media", self.media.as_str()),
            ("Manual", self.manual.as_str()),
            ("Custom", self.custom.as_str()),
            ("Gateway", self.gateway.as_str()),
        ] {
            if !application_id.is_empty()
                && !application_id.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(format!(
                    "Saved {mode} RPC Application ID must contain only digits."
                ));
            }
        }
        Ok(())
    }
}

/// Loads saved RPC application ids from the preference store.
///
/// Returns the default (all empty) when no file exists yet.
pub fn load() -> Result<ApplicationIds, String> {
    let contents = match read_preference_file(FILE_NAME) {
        Ok(contents) => contents,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(ApplicationIds::default());
        }
        Err(error) => return Err(format!("Could not read saved RPC settings: {error}")),
    };

    parse(&contents)
}

/// Persists RPC application ids to the preference store.
pub fn save(ids: &ApplicationIds) -> Result<(), String> {
    let path = settings_path()?;
    save_to_path(&path, ids)
}

fn settings_path() -> Result<std::path::PathBuf, String> {
    preference_path(FILE_NAME).map_err(|error| format!("Could not locate RPC settings: {error}"))
}

fn parse(contents: &str) -> Result<ApplicationIds, String> {
    let mut ids: ApplicationIds = serde_json::from_str(contents)
        .map_err(|error| format!("Saved RPC settings are invalid: {error}"))?;
    ids.normalize();
    ids.validate()?;
    Ok(ids)
}

fn save_to_path(path: &std::path::Path, ids: &ApplicationIds) -> Result<(), String> {
    let mut normalized = ApplicationIds {
        media: ids.media.clone(),
        manual: ids.manual.clone(),
        custom: ids.custom.clone(),
        gateway: ids.gateway.clone(),
    };
    normalized.normalize();
    normalized.validate()?;
    let parent = path
        .parent()
        .ok_or_else(|| "RPC settings path has no parent directory.".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Could not create the RPC settings directory: {error}"))?;
    let contents = serde_json::to_vec(&normalized)
        .map_err(|error| format!("Could not encode RPC settings: {error}"))?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("Could not create a temporary RPC settings file: {error}"))?;
    temporary
        .write_all(&contents)
        .map_err(|error| format!("Could not write RPC settings: {error}"))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| format!("Could not flush RPC settings: {error}"))?;
    temporary
        .persist(path)
        .map(|_| ())
        .map_err(|error| format!("Could not atomically save RPC settings: {}", error.error))
}

/// Background worker that debounces and persists [`ApplicationIds`].
///
/// Receives settings updates on `commands`, debounces them by `SAVE_DEBOUNCE`,
/// and writes to disk atomically via a temporary file + persist.
pub fn run_worker(commands: Receiver<ApplicationIds>, ui: slint::Weak<crate::MainWindow>) {
    let mut pending = match commands.recv() {
        Ok(settings) => settings,
        Err(_) => return,
    };

    loop {
        match commands.recv_timeout(SAVE_DEBOUNCE) {
            Ok(settings) => pending = settings,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                save_pending(&pending, &ui);
                pending = match commands.recv() {
                    Ok(settings) => settings,
                    Err(_) => return,
                };
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                save_pending(&pending, &ui);
                return;
            }
        }
    }
}

fn save_pending(settings: &ApplicationIds, ui: &slint::Weak<crate::MainWindow>) {
    if let Err(message) = save(settings) {
        let ui = ui.clone();
        if let Err(error) = slint::invoke_from_event_loop(move || {
            if let Some(window) = ui.upgrade() {
                window.set_rpc_mode_status(message.into());
            }
        }) {
            eprintln!("Could not report RPC settings save failure: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ApplicationIds, parse, save_to_path};
    use std::fs;

    fn ids() -> ApplicationIds {
        ApplicationIds {
            media: "123456789012345678".into(),
            manual: String::new(),
            custom: "987654321098765432".into(),
            gateway: String::new(),
        }
    }

    #[test]
    fn accepts_blank_or_numeric_application_ids() {
        assert!(ids().validate().is_ok());
    }

    #[test]
    fn rejects_non_numeric_application_ids() {
        let ids = ApplicationIds {
            media: "1234abc".into(),
            ..ApplicationIds::default()
        };
        assert!(ids.validate().is_err());
    }

    #[test]
    fn rejects_non_numeric_gateway_id() {
        let ids = ApplicationIds {
            gateway: "not-an-id".into(),
            ..ApplicationIds::default()
        };
        assert!(ids.validate().is_err());
    }

    #[test]
    fn normalizes_and_round_trips_application_ids() {
        let parsed = parse(
            r#"{"media":" 123456789012345678 ","manual":"","custom":"987654321098765432","gateway":""}"#,
        )
        .expect("numeric settings should parse");
        assert_eq!(parsed.media, "123456789012345678");
        assert_eq!(parsed.custom, "987654321098765432");
        assert_eq!(parsed.gateway, "");
    }

    #[test]
    fn atomically_replaces_saved_settings() {
        let directory = tempfile::tempdir().expect("temporary directory should be available");
        let path = directory.path().join("rpc-application-ids.json");
        fs::write(
            &path,
            br#"{"media":"111","manual":"","custom":"","gateway":""}"#,
        )
        .expect("initial file should be written");

        save_to_path(&path, &ids()).expect("settings should save");

        let saved = fs::read_to_string(path).expect("saved settings should be readable");
        let parsed = parse(&saved).expect("saved settings should parse");
        assert_eq!(parsed, ids());
    }

    #[test]
    fn older_settings_default_missing_mode_ids() {
        let mut ids: ApplicationIds =
            serde_json::from_str(r#"{"media":"123456789012345678"}"#).unwrap();
        ids.normalize();
        assert_eq!(
            ids,
            ApplicationIds {
                media: "123456789012345678".into(),
                ..ApplicationIds::default()
            }
        );
    }
}
