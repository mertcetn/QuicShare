use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use quicshare_core::validate_device_name;
use serde::{Deserialize, Serialize};

const MAX_SETTINGS_FILE_BYTES: u64 = 64 * 1024;
const SETTINGS_FILE_NAME: &str = "desktop.json";

/// Persistent desktop application preferences stored under `<data_dir>/desktop.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopSettings {
    pub device_name: String,
    pub download_dir: PathBuf,
    #[serde(default)]
    pub last_drop_target: Option<String>,
}

impl DesktopSettings {
    pub fn default_for_data_dir(data_dir: &Path) -> Self {
        Self {
            device_name: default_device_name(),
            download_dir: default_download_dir(data_dir),
            last_drop_target: None,
        }
    }
}

/// Resolves the QuicShare data directory, honoring `QUICSHARE_DATA_DIR` and matching `quicshare-cli`.
pub fn default_data_dir() -> Result<PathBuf, String> {
    if let Some(explicit) = std::env::var_os("QUICSHARE_DATA_DIR")
        && !explicit.is_empty()
    {
        return Ok(PathBuf::from(explicit));
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(app_data) = std::env::var_os("APPDATA") {
            return Ok(PathBuf::from(app_data).join("QuicShare"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return Ok(PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("QuicShare"));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            return Ok(PathBuf::from(xdg).join("quicshare"));
        }
        if let Some(home) = std::env::var_os("HOME") {
            return Ok(PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("quicshare"));
        }
    }
    Err("could not determine default data directory; set QUICSHARE_DATA_DIR".into())
}

/// Resolves the default received-files directory (`<data_dir>/received` when `QUICSHARE_DATA_DIR`
/// is explicitly set, otherwise `Downloads/QuicShare` when available).
pub fn default_download_dir(data_dir: &Path) -> PathBuf {
    if std::env::var_os("QUICSHARE_DATA_DIR").is_some_and(|v| !v.is_empty()) {
        return data_dir.join("received");
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            let downloads = PathBuf::from(profile).join("Downloads");
            if downloads.is_dir() {
                return downloads.join("QuicShare");
            }
        }
    }
    #[cfg(unix)]
    {
        if let Some(home) = std::env::var_os("HOME") {
            let downloads = PathBuf::from(home).join("Downloads");
            if downloads.is_dir() {
                return downloads.join("QuicShare");
            }
        }
    }
    data_dir.join("received")
}

/// Resolves the initial display name for this desktop device.
pub fn default_device_name() -> String {
    let raw = std::env::var("QUICSHARE_DEVICE_NAME")
        .ok()
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "QuicShare Desktop".into());
    validate_device_name(&raw).unwrap_or_else(|_| "QuicShare Desktop".into())
}

/// Atomic JSON store for `DesktopSettings`.
pub struct DesktopSettingsStore {
    path: PathBuf,
    default_dir: PathBuf,
    lock: Mutex<()>,
}

impl DesktopSettingsStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(SETTINGS_FILE_NAME),
            default_dir: data_dir.to_path_buf(),
            lock: Mutex::new(()),
        }
    }

    pub fn load(&self) -> Result<DesktopSettings, String> {
        let _guard = self.lock.lock().map_err(|_| "settings lock poisoned")?;
        self.load_unlocked()
    }

    pub fn save(&self, settings: &DesktopSettings) -> Result<(), String> {
        let valid_name = validate_device_name(&settings.device_name).map_err(|e| e.to_string())?;
        let normalized = DesktopSettings {
            device_name: valid_name,
            download_dir: settings.download_dir.clone(),
            last_drop_target: settings.last_drop_target.clone(),
        };
        let encoded =
            serde_json::to_vec_pretty(&normalized).map_err(|e| format!("encode settings: {e}"))?;
        if encoded.len() as u64 > MAX_SETTINGS_FILE_BYTES {
            return Err("settings payload exceeds maximum allowed size".into());
        }

        let _guard = self.lock.lock().map_err(|_| "settings lock poisoned")?;
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if !parent.exists() {
            fs::create_dir_all(parent).map_err(|e| format!("create settings dir: {e}"))?;
            set_owner_only_dir_permissions(parent)?;
        }

        let tmp_name = format!(".{SETTINGS_FILE_NAME}.tmp.{}", std::process::id());
        let tmp_path = parent.join(tmp_name);
        {
            let mut file = File::create(&tmp_path).map_err(|e| format!("create temp file: {e}"))?;
            set_owner_only_file_permissions(&file)?;
            file.write_all(&encoded)
                .map_err(|e| format!("write settings: {e}"))?;
            file.sync_all().map_err(|e| format!("sync settings: {e}"))?;
        }
        if let Err(err) = fs::rename(&tmp_path, &self.path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("commit settings: {err}"));
        }
        Ok(())
    }

    fn load_unlocked(&self) -> Result<DesktopSettings, String> {
        let file = match File::open(&self.path) {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(DesktopSettings::default_for_data_dir(&self.default_dir));
            }
            Err(err) => return Err(format!("open settings: {err}")),
        };
        let len = file
            .metadata()
            .map_err(|e| format!("stat settings: {e}"))?
            .len();
        if len > MAX_SETTINGS_FILE_BYTES {
            return Err("settings file exceeds maximum allowed size".into());
        }
        let mut settings: DesktopSettings =
            serde_json::from_reader(file).map_err(|e| format!("parse settings: {e}"))?;
        settings.device_name =
            validate_device_name(&settings.device_name).map_err(|e| e.to_string())?;
        Ok(settings)
    }
}

#[cfg(unix)]
fn set_owner_only_file_permissions(file: &File) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("chmod settings file: {e}"))
}

#[cfg(not(unix))]
fn set_owner_only_file_permissions(_file: &File) -> Result<(), String> {
    Ok(())
}

#[cfg(unix)]
fn set_owner_only_dir_permissions(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("chmod settings dir: {e}"))
}

#[cfg(not(unix))]
fn set_owner_only_dir_permissions(_dir: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_store_defaults_persists_and_validates() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = DesktopSettingsStore::new(dir.path());

        let initial = store.load().expect("default load");
        assert!(!initial.device_name.is_empty());
        assert!(initial.last_drop_target.is_none());

        let custom = DesktopSettings {
            device_name: "  Studio PC  ".into(),
            download_dir: dir.path().join("custom-dl"),
            last_drop_target: Some("abcd1234".into()),
        };
        store.save(&custom).expect("save");

        let reloaded = store.load().expect("reload");
        assert_eq!(reloaded.device_name, "Studio PC");
        assert_eq!(reloaded.download_dir, dir.path().join("custom-dl"));
        assert_eq!(reloaded.last_drop_target.as_deref(), Some("abcd1234"));

        let bad = DesktopSettings {
            device_name: "bad\nname".into(),
            download_dir: dir.path().to_path_buf(),
            last_drop_target: None,
        };
        assert!(store.save(&bad).is_err());
    }
}
