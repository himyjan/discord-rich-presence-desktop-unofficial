use crate::presence::PresenceDraft;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::Path,
};

use crate::localization::preference_path;

const FILE_NAME: &str = "rpc-presets.json";
const FORMAT_VERSION: u8 = 1;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_PRESETS: usize = 64;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetMode {
    Manual,
    Custom,
}

impl PresetMode {
    pub fn from_label(label: &str) -> Option<Self> {
        match label {
            "Manual" => Some(Self::Manual),
            "Custom" => Some(Self::Custom),
            _ => None,
        }
    }

    fn key(self, name: &str) -> String {
        let mode = match self {
            Self::Manual => "manual",
            Self::Custom => "custom",
        };
        format!("{mode}:{name}")
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::Custom => "Custom",
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct SavedPreset {
    mode: PresetMode,
    draft: PresenceDraft,
}

#[derive(Debug, Deserialize, Serialize)]
struct PresetStore {
    format_version: u8,
    presets: BTreeMap<String, SavedPreset>,
}

impl Default for PresetStore {
    fn default() -> Self {
        Self {
            format_version: FORMAT_VERSION,
            presets: BTreeMap::new(),
        }
    }
}

pub fn save(name: &str, mode: PresetMode, draft: &PresenceDraft) -> Result<(), String> {
    let path = settings_path()?;
    save_to_path(&path, name, mode, draft)
}

pub fn load(name: &str, mode: PresetMode) -> Result<Option<PresenceDraft>, String> {
    let path = settings_path()?;
    load_from_path(&path, name, mode)
}

fn settings_path() -> Result<std::path::PathBuf, String> {
    preference_path(FILE_NAME).map_err(|error| format!("Could not locate RPC presets: {error}"))
}

fn save_to_path(
    path: &Path,
    name: &str,
    mode: PresetMode,
    draft: &PresenceDraft,
) -> Result<(), String> {
    let name = validate_name(name)?;
    draft.validate()?;
    let mut store = read_store(path)?;
    let key = mode.key(&name);
    if !store.presets.contains_key(&key) && store.presets.len() >= MAX_PRESETS {
        return Err(format!("You can save at most {MAX_PRESETS} RPC presets."));
    }
    store.presets.insert(
        key,
        SavedPreset {
            mode,
            draft: draft.clone(),
        },
    );
    write_store(path, &store)
}

fn load_from_path(
    path: &Path,
    name: &str,
    mode: PresetMode,
) -> Result<Option<PresenceDraft>, String> {
    let name = validate_name(name)?;
    let store = read_store(path)?;
    let Some(preset) = store.presets.get(&mode.key(&name)) else {
        return Ok(None);
    };
    if preset.mode != mode {
        return Err("Saved RPC preset mode does not match the requested mode.".into());
    }
    preset
        .draft
        .validate()
        .map_err(|error| format!("Saved RPC preset is invalid: {error}"))?;
    Ok(Some(preset.draft.clone()))
}

fn validate_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Enter a preset name.".into());
    }
    if name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(
            "Preset names must be at most 64 characters and contain no control characters.".into(),
        );
    }
    Ok(name.to_owned())
}

fn read_store(path: &Path) -> Result<PresetStore, String> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(PresetStore::default()),
        Err(error) => return Err(format!("Could not read RPC presets: {error}")),
    };
    let mut contents = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut contents)
        .map_err(|error| format!("Could not read RPC presets: {error}"))?;
    if contents.len() as u64 > MAX_FILE_BYTES {
        return Err("Saved RPC presets exceeded the size limit.".into());
    }
    let store: PresetStore = serde_json::from_slice(&contents)
        .map_err(|error| format!("Saved RPC presets are invalid: {error}"))?;
    if store.format_version != FORMAT_VERSION {
        return Err("Saved RPC presets use an unsupported format version.".into());
    }
    if store.presets.len() > MAX_PRESETS {
        return Err(format!(
            "Saved RPC presets exceed the limit of {MAX_PRESETS}."
        ));
    }
    Ok(store)
}

fn write_store(path: &Path, store: &PresetStore) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "RPC presets path has no parent directory.".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Could not create the RPC settings directory: {error}"))?;
    let contents = serde_json::to_vec(store)
        .map_err(|error| format!("Could not encode RPC presets: {error}"))?;
    if contents.len() as u64 > MAX_FILE_BYTES {
        return Err("RPC presets exceeded the size limit.".into());
    }
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("Could not create a temporary RPC presets file: {error}"))?;
    temporary
        .write_all(&contents)
        .map_err(|error| format!("Could not write RPC presets: {error}"))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| format!("Could not flush RPC presets: {error}"))?;
    temporary
        .persist(path)
        .map(|_| ())
        .map_err(|error| format!("Could not atomically save RPC presets: {}", error.error))
}

#[cfg(test)]
mod tests {
    use super::{MAX_FILE_BYTES, MAX_PRESETS, PresetMode, load_from_path, save_to_path};
    use crate::presence::{PresenceDraft, TimestampMode};
    use std::fs;

    fn draft() -> PresenceDraft {
        PresenceDraft {
            name: "Desktop app".into(),
            details: "Listening to music".into(),
            state: "Artist".into(),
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
            timestamp_mode: TimestampMode::CurrentTime,
            custom_start_timestamp_ms: None,
            custom_end_timestamp_ms: None,
        }
    }

    #[test]
    fn saves_and_loads_mode_specific_presets_atomically() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("rpc-presets.json");
        let manual = draft();
        let custom = PresenceDraft {
            name: "Custom app".into(),
            ..draft()
        };

        save_to_path(&path, "Music", PresetMode::Manual, &manual).unwrap();
        save_to_path(&path, "Music", PresetMode::Custom, &custom).unwrap();

        assert_eq!(
            load_from_path(&path, "Music", PresetMode::Manual).unwrap(),
            Some(manual)
        );
        assert_eq!(
            load_from_path(&path, "Music", PresetMode::Custom).unwrap(),
            Some(custom)
        );
    }

    #[test]
    fn rejects_empty_or_unsafe_names_and_missing_presets() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("rpc-presets.json");

        assert!(save_to_path(&path, "  ", PresetMode::Manual, &draft()).is_err());
        assert!(save_to_path(&path, "Bad\nname", PresetMode::Manual, &draft()).is_err());
        assert_eq!(
            load_from_path(&path, "Unknown", PresetMode::Manual).unwrap(),
            None
        );
    }

    #[test]
    fn enforces_preset_count_and_file_size_limits() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("rpc-presets.json");

        for index in 0..MAX_PRESETS {
            save_to_path(
                &path,
                &format!("Preset {index}"),
                PresetMode::Manual,
                &draft(),
            )
            .unwrap();
        }

        assert!(
            save_to_path(&path, "Preset 0", PresetMode::Manual, &draft()).is_ok(),
            "updating an existing preset should remain possible at capacity"
        );
        assert!(save_to_path(&path, "One too many", PresetMode::Manual, &draft()).is_err());

        fs::write(&path, vec![b' '; MAX_FILE_BYTES as usize + 1]).unwrap();
        assert!(
            load_from_path(&path, "Preset 0", PresetMode::Manual)
                .unwrap_err()
                .contains("size limit")
        );
    }
}
