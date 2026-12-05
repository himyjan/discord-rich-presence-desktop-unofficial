use serde::Deserialize;
use std::{
    collections::HashMap,
    env, fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

include!(concat!(env!("OUT_DIR"), "/localization_bundle.rs"));

#[derive(Clone, Debug, Deserialize)]
pub struct Language {
    pub code: String,
    pub label: String,
}

#[derive(Deserialize)]
struct Bundle {
    languages: Vec<Language>,
    translations: HashMap<String, HashMap<String, String>>,
}

pub struct Localizer {
    languages: Vec<Language>,
    translations: HashMap<String, HashMap<String, String>>,
}

impl Localizer {
    pub fn bundled() -> Self {
        let bundle: Bundle = serde_json::from_str(LOCALIZATION_BUNDLE)
            .expect("the generated localization bundle must be valid JSON");
        Self {
            languages: bundle.languages,
            translations: bundle.translations,
        }
    }

    pub fn languages(&self) -> &[Language] {
        &self.languages
    }

    pub fn label_for_code(&self, code: &str) -> Option<&str> {
        self.languages
            .iter()
            .find(|language| language.code == code)
            .map(|language| language.label.as_str())
    }

    pub fn code_for_label(&self, label: &str) -> Option<&str> {
        self.languages
            .iter()
            .find(|language| language.label == label)
            .map(|language| language.code.as_str())
    }

    pub fn translate(&self, code: &str, source: &str) -> String {
        self.translations
            .get(code)
            .and_then(|strings| strings.get(source))
            .cloned()
            .unwrap_or_else(|| source.to_owned())
    }

    pub fn load_saved_language(&self) -> String {
        match read_preference_file("language") {
            Ok(code) if self.label_for_code(code.trim()).is_some() => code.trim().to_owned(),
            Ok(code) => {
                eprintln!("Ignoring unsupported saved language code: {}", code.trim());
                "en".to_owned()
            }
            Err(error) if error.kind() == ErrorKind::NotFound => "en".to_owned(),
            Err(error) => {
                eprintln!("Could not read the saved language preference: {error}");
                "en".to_owned()
            }
        }
    }

    pub fn save_language(&self, code: &str) -> io::Result<()> {
        if self.label_for_code(code).is_none() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!("unsupported language code: {code}"),
            ));
        }

        let path = preference_path("language")?;
        let parent = path.parent().ok_or_else(|| {
            io::Error::new(
                ErrorKind::InvalidInput,
                "language preference path has no parent",
            )
        })?;
        fs::create_dir_all(parent)?;
        fs::write(path, code)
    }
}

pub(crate) fn preference_path(file_name: &str) -> io::Result<PathBuf> {
    preference_path_in(file_name, "discord-rich-presence-desktop-unofficial")
}

pub(crate) fn legacy_preference_path(file_name: &str) -> io::Result<PathBuf> {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let directory_name = "Music Presence";
    #[cfg(all(unix, not(target_os = "macos")))]
    let directory_name = "music-presence";

    preference_path_in(file_name, directory_name)
}

pub(crate) fn read_preference_file(file_name: &str) -> io::Result<String> {
    let current = preference_path(file_name)?;
    let legacy = legacy_preference_path(file_name)?;
    read_file_with_legacy(&current, &legacy)
}

fn preference_path_in(file_name: &str, directory_name: &str) -> io::Result<PathBuf> {
    if Path::new(file_name).components().count() != 1 {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "preference file name must be a single path component",
        ));
    }

    #[cfg(target_os = "windows")]
    let directory = env::var_os("APPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "APPDATA is not set"))?
        .join(directory_name);

    #[cfg(target_os = "macos")]
    let directory = env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "HOME is not set"))?
        .join("Library/Application Support")
        .join(directory_name);

    #[cfg(all(unix, not(target_os = "macos")))]
    let directory = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or_else(|| {
            io::Error::new(
                ErrorKind::NotFound,
                "neither XDG_CONFIG_HOME nor HOME is set",
            )
        })?
        .join(directory_name);

    Ok(directory.join(file_name))
}

fn read_file_with_legacy(current: &Path, legacy: &Path) -> io::Result<String> {
    match fs::read_to_string(current) {
        Err(error) if error.kind() == ErrorKind::NotFound => fs::read_to_string(legacy),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::{Localizer, read_file_with_legacy};
    use std::fs;

    #[test]
    fn reads_legacy_preferences_after_the_product_rename() {
        let directory = tempfile::tempdir().expect("temporary directory should be available");
        let current = directory.path().join("new").join("language");
        let legacy = directory.path().join("old").join("language");
        fs::create_dir_all(legacy.parent().unwrap()).expect("legacy directory should be created");
        fs::write(&legacy, "fr").expect("legacy preference should be written");

        assert_eq!(
            read_file_with_legacy(&current, &legacy).expect("legacy preference should load"),
            "fr"
        );
    }

    #[test]
    fn prefers_current_preferences_over_legacy_values() {
        let directory = tempfile::tempdir().expect("temporary directory should be available");
        let current = directory.path().join("new").join("language");
        let legacy = directory.path().join("old").join("language");
        fs::create_dir_all(current.parent().unwrap()).expect("current directory should be created");
        fs::create_dir_all(legacy.parent().unwrap()).expect("legacy directory should be created");
        fs::write(&current, "en").expect("current preference should be written");
        fs::write(&legacy, "fr").expect("legacy preference should be written");

        assert_eq!(
            read_file_with_legacy(&current, &legacy).expect("current preference should load"),
            "en"
        );
    }

    #[test]
    fn embeds_eighty_eight_language_choices() {
        assert_eq!(Localizer::bundled().languages().len(), 88);
    }

    #[test]
    fn translates_available_strings_and_falls_back_to_english() {
        let localizer = Localizer::bundled();
        assert_ne!(localizer.translate("es", "Language"), "Language");
        assert_eq!(
            localizer.translate("es", "An app-specific string without a translation"),
            "An app-specific string without a translation"
        );
    }
}
