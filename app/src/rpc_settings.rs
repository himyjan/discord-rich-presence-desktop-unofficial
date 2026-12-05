use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{ErrorKind, Write},
    sync::mpsc::{self, Receiver},
    time::Duration,
};

use crate::localization::preference_path;

const FILE_NAME: &str = "rpc-application-ids.json";
const SAVE_DEBOUNCE: Duration = Duration::from_millis(400);

#[derive(Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct ApplicationIds {
    pub media: String,
    pub manual: String,
    pub custom: String,
}

impl ApplicationIds {
    fn normalize(&mut self) {
        self.media = self.media.trim().to_owned();
        self.manual = self.manual.trim().to_owned();
        self.custom = self.custom.trim().to_owned();
    }

    fn validate(&self) -> Result<(), String> {
        for (mode, application_id) in [
            ("Media", self.media.as_str()),
            ("Manual", self.manual.as_str()),
            ("Custom", self.custom.as_str()),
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

pub fn load() -> Result<ApplicationIds, String> {
    let path = preference_path(FILE_NAME)
        .map_err(|error| format!("Could not locate saved RPC settings: {error}"))?;
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(ApplicationIds::default());
        }
        Err(error) => return Err(format!("Could not read saved RPC settings: {error}")),
    };

    parse(&contents)
}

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
    fn normalizes_and_round_trips_application_ids() {
        let parsed =
            parse(r#"{"media":" 123456789012345678 ","manual":"","custom":"987654321098765432"}"#)
                .expect("numeric settings should parse");
        assert_eq!(parsed.media, "123456789012345678");
        assert_eq!(parsed.custom, "987654321098765432");
    }

    #[test]
    fn atomically_replaces_saved_settings() {
        let directory = tempfile::tempdir().expect("temporary directory should be available");
        let path = directory.path().join("rpc-application-ids.json");
        fs::write(&path, br#"{"media":"111","manual":"","custom":""}"#)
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
