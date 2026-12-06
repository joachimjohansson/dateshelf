use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Persistent user choices for a scan and organization session.
///
/// Strings keep the on-disk format portable across operating systems. Missing
/// fields use `Default`, so older settings files remain usable as options grow.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    /// Root folder searched for images; an empty value means not configured.
    pub source: String,
    /// Destination folder; an empty value means not configured.
    pub target: String,
    /// Optional ExifTool executable path; empty selects the app's normal lookup.
    pub exiftool: String,
    /// Whether package libraries such as Photos/iPhoto libraries are included.
    pub move_library: bool,
    /// Whether empty or recognized junk-only source folders may be cleaned up.
    pub clean_empty: bool,
    /// UI language code. Swedish is the stable default for existing installs.
    pub language: String,
    /// "sort" (the original job) or "rename".
    pub mode: String,
    /// The naming dialog's state, owned by the window and read by the worker as the template.
    pub rename: serde_json::Value,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            source: String::new(),
            target: String::new(),
            exiftool: String::new(),
            move_library: false,
            clean_empty: true,
            language: "sv".to_owned(),
            mode: "sort".to_owned(),
            rename: serde_json::Value::Null,
        }
    }
}

/// Loads persisted settings, using safe defaults when the file does not exist.
pub(crate) fn load() -> io::Result<Settings> {
    load_from(&settings_path()?)
}

/// Saves settings through a synced temporary file followed by an atomic rename.
pub(crate) fn save(settings: &Settings) -> io::Result<()> {
    save_to(settings, &settings_path()?)
}

/// Resolves the per-user settings location without requiring a writable app folder.
pub(crate) fn settings_path() -> io::Result<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("LOCALAPPDATA").ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA is not set")
        })?;
        // Keep the installed Windows location so existing user preferences migrate in place.
        return Ok(PathBuf::from(base).join("Bildsorteraren").join("settings.json"));
    }

    #[cfg(target_os = "macos")]
    {
        let home = home_dir()?;
        return Ok(home
            .join("Library")
            .join("Application Support")
            .join("Bildsorteraren")
            .join("settings.json"));
    }

    #[cfg(target_os = "linux")]
    {
        let base = match std::env::var_os("XDG_CONFIG_HOME") {
            Some(value) if !value.is_empty() => PathBuf::from(value),
            _ => home_dir()?.join(".config"),
        };
        return Ok(base.join("bildsorteraren").join("settings.json"));
    }

    #[allow(unreachable_code)]
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "settings path is not defined for this operating system",
    ))
}

/// Returns HOME as a path or a clear error instead of silently using a relative path.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn home_dir() -> io::Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))
}

/// Reads JSON from an explicit path, which also makes legacy files easy to verify.
fn load_from(path: &Path) -> io::Result<Settings> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Settings::default()),
        Err(error) => return Err(error),
    };
    serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// Writes beside the destination so rename stays on the same filesystem.
fn save_to(settings: &Settings, path: &Path) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "settings path has no parent directory")
    })?;
    fs::create_dir_all(parent)?;

    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temporary, settings)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    temporary.write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Settings, load_from, save_to};

    #[test]
    fn settings_round_trip_and_old_files_receive_new_defaults() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested").join("settings.json");
        let settings = Settings {
            source: "source with åäö".to_owned(),
            target: "archive".to_owned(),
            exiftool: "exiftool".to_owned(),
            move_library: true,
            clean_empty: false,
            language: "en".to_owned(),
            mode: "rename".to_owned(),
            rename: serde_json::json!({"client": "GHP", "digits": 4}),
        };

        save_to(&settings, &path).unwrap();
        assert_eq!(load_from(&path).unwrap(), settings);

        // This is the shape used by prior installations before language existed.
        std::fs::write(
            &path,
            br#"{"source":"old source","target":"old target","exiftool":"tool","move_library":true,"clean_empty":false}"#,
        )
        .unwrap();
        let old = load_from(&path).unwrap();
        assert_eq!(old.source, "old source");
        assert!(old.move_library);
        assert!(!old.clean_empty);
        assert_eq!(old.language, "sv");
    }

    #[test]
    fn missing_file_uses_defaults_and_invalid_json_is_reported() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.json");
        assert_eq!(load_from(&path).unwrap(), Settings::default());

        std::fs::write(&path, br#"{"source":"kept"}"#).unwrap();
        let partial = load_from(&path).unwrap();
        assert_eq!(partial.source, "kept");
        assert!(partial.clean_empty);
        assert_eq!(partial.language, "sv");

        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(
            load_from(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    use std::io;
}
