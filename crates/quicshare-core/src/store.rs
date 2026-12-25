use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::error::StoreError;
use crate::identity::DeviceId;

/// Maximum permitted length of a device display name in Unicode scalar values.
pub const MAX_DEVICE_NAME_CHARS: usize = 128;

/// Maximum permitted size of the CBOR paired-device store file on disk (1 MiB).
pub const MAX_STORE_FILE_BYTES: u64 = 1024 * 1024;

const STORE_FILE_VERSION: u32 = 1;

/// Validates and normalizes a user- or peer-supplied device display name.
pub fn validate_device_name(name: &str) -> Result<String, StoreError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(StoreError::InvalidDeviceName("must not be empty"));
    }
    if trimmed.chars().count() > MAX_DEVICE_NAME_CHARS {
        return Err(StoreError::InvalidDeviceName("exceeds 128 characters"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(StoreError::InvalidDeviceName(
            "must not contain control characters",
        ));
    }
    Ok(trimmed.to_owned())
}

/// Metadata stored for a paired peer device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDevice {
    pub device_id: DeviceId,
    pub device_name: String,
    pub paired_at_unix: u64,
    #[serde(default)]
    pub auto_accept: bool,
    #[serde(default)]
    pub clipboard_sync: bool,
}

impl PairedDevice {
    /// Creates a new `PairedDevice` record after validating `device_name`.
    pub fn new(
        device_id: DeviceId,
        device_name: impl AsRef<str>,
        paired_at_unix: u64,
    ) -> Result<Self, StoreError> {
        let device_name = validate_device_name(device_name.as_ref())?;
        Ok(Self {
            device_id,
            device_name,
            paired_at_unix,
            auto_accept: false,
            clipboard_sync: false,
        })
    }
}

/// Storage interface for paired peer devices and their pinned public keys.
pub trait PairedDeviceStore {
    fn add(&self, device: PairedDevice) -> Result<(), StoreError>;
    fn get(&self, device_id: &DeviceId) -> Result<Option<PairedDevice>, StoreError>;
    fn list(&self) -> Result<Vec<PairedDevice>, StoreError>;
    fn remove(&self, device_id: &DeviceId) -> Result<bool, StoreError>;
    fn set_clipboard_sync(&self, device_id: &DeviceId, enabled: bool) -> Result<bool, StoreError>;
    fn set_auto_accept(&self, device_id: &DeviceId, enabled: bool) -> Result<bool, StoreError>;

    fn contains(&self, device_id: &DeviceId) -> Result<bool, StoreError> {
        Ok(self.get(device_id)?.is_some())
    }
}

/// In-memory `PairedDeviceStore` implementation.
#[derive(Default)]
pub struct MemoryPairedDeviceStore {
    devices: Mutex<BTreeMap<DeviceId, PairedDevice>>,
}

impl MemoryPairedDeviceStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl PairedDeviceStore for MemoryPairedDeviceStore {
    fn add(&self, mut device: PairedDevice) -> Result<(), StoreError> {
        device.device_name = validate_device_name(&device.device_name)?;
        let mut guard = self.devices.lock().map_err(|_| StoreError::LockPoisoned)?;
        guard.insert(device.device_id, device);
        Ok(())
    }

    fn get(&self, device_id: &DeviceId) -> Result<Option<PairedDevice>, StoreError> {
        let guard = self.devices.lock().map_err(|_| StoreError::LockPoisoned)?;
        Ok(guard.get(device_id).cloned())
    }

    fn list(&self) -> Result<Vec<PairedDevice>, StoreError> {
        let guard = self.devices.lock().map_err(|_| StoreError::LockPoisoned)?;
        Ok(sorted_devices(guard.values().cloned()))
    }

    fn remove(&self, device_id: &DeviceId) -> Result<bool, StoreError> {
        let mut guard = self.devices.lock().map_err(|_| StoreError::LockPoisoned)?;
        Ok(guard.remove(device_id).is_some())
    }

    fn set_clipboard_sync(&self, device_id: &DeviceId, enabled: bool) -> Result<bool, StoreError> {
        let mut guard = self.devices.lock().map_err(|_| StoreError::LockPoisoned)?;
        if let Some(device) = guard.get_mut(device_id) {
            device.clipboard_sync = enabled;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn set_auto_accept(&self, device_id: &DeviceId, enabled: bool) -> Result<bool, StoreError> {
        let mut guard = self.devices.lock().map_err(|_| StoreError::LockPoisoned)?;
        if let Some(device) = guard.get_mut(device_id) {
            device.auto_accept = enabled;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct StoreFileV1 {
    version: u32,
    devices: Vec<PairedDevice>,
}

/// File-backed `PairedDeviceStore` persisting records in a versioned CBOR envelope.
pub struct FilePairedDeviceStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl FilePairedDeviceStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load_map(&self) -> Result<BTreeMap<DeviceId, PairedDevice>, StoreError> {
        let file = match File::open(&self.path) {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BTreeMap::new());
            }
            Err(err) => return Err(StoreError::Io(err)),
        };

        let len = file.metadata()?.len();
        if len > MAX_STORE_FILE_BYTES {
            return Err(StoreError::FileTooLarge {
                max_bytes: MAX_STORE_FILE_BYTES,
            });
        }

        let envelope: StoreFileV1 = ciborium::from_reader(file)
            .map_err(|err| StoreError::Serialization(err.to_string()))?;
        if envelope.version != STORE_FILE_VERSION {
            return Err(StoreError::UnsupportedVersion(envelope.version));
        }

        let mut map = BTreeMap::new();
        for mut device in envelope.devices {
            device.device_name = validate_device_name(&device.device_name)?;
            map.insert(device.device_id, device);
        }
        Ok(map)
    }

    fn save_map(&self, map: &BTreeMap<DeviceId, PairedDevice>) -> Result<(), StoreError> {
        let envelope = StoreFileV1 {
            version: STORE_FILE_VERSION,
            devices: sorted_devices(map.values().cloned()),
        };

        let mut encoded = Vec::new();
        ciborium::into_writer(&envelope, &mut encoded)
            .map_err(|err| StoreError::Serialization(err.to_string()))?;
        if encoded.len() as u64 > MAX_STORE_FILE_BYTES {
            return Err(StoreError::FileTooLarge {
                max_bytes: MAX_STORE_FILE_BYTES,
            });
        }

        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if !parent.exists() {
            fs::create_dir_all(parent)?;
            set_owner_only_dir_permissions(parent)?;
        }

        let mut tmp = NamedTempFile::new_in(parent)?;
        set_owner_only_file_permissions(tmp.as_file())?;
        tmp.write_all(&encoded)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.path)
            .map_err(|err| StoreError::Io(err.error))?;
        Ok(())
    }
}

fn sorted_devices(iter: impl Iterator<Item = PairedDevice>) -> Vec<PairedDevice> {
    let mut devices: Vec<PairedDevice> = iter.collect();
    devices.sort_by_key(|d| (d.paired_at_unix, d.device_id));
    devices
}

#[cfg(unix)]
fn set_owner_only_file_permissions(file: &File) -> Result<(), StoreError> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_owner_only_file_permissions(_file: &File) -> Result<(), StoreError> {
    Ok(())
}

#[cfg(unix)]
fn set_owner_only_dir_permissions(dir: &Path) -> Result<(), StoreError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_owner_only_dir_permissions(_dir: &Path) -> Result<(), StoreError> {
    Ok(())
}

impl PairedDeviceStore for FilePairedDeviceStore {
    fn add(&self, mut device: PairedDevice) -> Result<(), StoreError> {
        device.device_name = validate_device_name(&device.device_name)?;
        let _guard = self.lock.lock().map_err(|_| StoreError::LockPoisoned)?;
        let mut map = self.load_map()?;
        map.insert(device.device_id, device);
        self.save_map(&map)
    }

    fn get(&self, device_id: &DeviceId) -> Result<Option<PairedDevice>, StoreError> {
        let _guard = self.lock.lock().map_err(|_| StoreError::LockPoisoned)?;
        let map = self.load_map()?;
        Ok(map.get(device_id).cloned())
    }

    fn list(&self) -> Result<Vec<PairedDevice>, StoreError> {
        let _guard = self.lock.lock().map_err(|_| StoreError::LockPoisoned)?;
        let map = self.load_map()?;
        Ok(sorted_devices(map.into_values()))
    }

    fn remove(&self, device_id: &DeviceId) -> Result<bool, StoreError> {
        let _guard = self.lock.lock().map_err(|_| StoreError::LockPoisoned)?;
        let mut map = self.load_map()?;
        let removed = map.remove(device_id).is_some();
        if removed {
            self.save_map(&map)?;
        }
        Ok(removed)
    }

    fn set_clipboard_sync(&self, device_id: &DeviceId, enabled: bool) -> Result<bool, StoreError> {
        let _guard = self.lock.lock().map_err(|_| StoreError::LockPoisoned)?;
        let mut map = self.load_map()?;
        if let Some(device) = map.get_mut(device_id) {
            device.clipboard_sync = enabled;
            self.save_map(&map)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn set_auto_accept(&self, device_id: &DeviceId, enabled: bool) -> Result<bool, StoreError> {
        let _guard = self.lock.lock().map_err(|_| StoreError::LockPoisoned)?;
        let mut map = self.load_map()?;
        if let Some(device) = map.get_mut(device_id) {
            device.auto_accept = enabled;
            self.save_map(&map)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::DeviceIdentity;

    #[test]
    fn device_name_validation_rejects_bad_inputs() {
        assert_eq!(validate_device_name("  Laptop  ").expect("ok"), "Laptop");
        assert!(validate_device_name("").is_err());
        assert!(validate_device_name("   ").is_err());
        assert!(validate_device_name("bad\nname").is_err());
        assert!(validate_device_name("bad\0name").is_err());
        assert!(validate_device_name(&"a".repeat(MAX_DEVICE_NAME_CHARS + 1)).is_err());
    }

    #[test]
    fn memory_store_add_get_list_remove_and_upsert() {
        let store = MemoryPairedDeviceStore::new();
        let a = DeviceIdentity::generate().expect("gen").device_id();
        let b = DeviceIdentity::generate().expect("gen").device_id();

        store
            .add(PairedDevice::new(a, "Alpha", 20).expect("device"))
            .expect("add");
        store
            .add(PairedDevice::new(b, "Beta", 10).expect("device"))
            .expect("add");

        assert!(store.contains(&a).expect("contains"));
        assert_eq!(store.list().expect("list").len(), 2);
        assert_eq!(store.list().expect("list")[0].device_id, b);

        // Upsert updates existing entry.
        store
            .add(PairedDevice::new(a, "Alpha Renamed", 25).expect("device"))
            .expect("upsert");
        assert_eq!(
            store.get(&a).expect("get").expect("present").device_name,
            "Alpha Renamed"
        );

        assert!(store.remove(&a).expect("remove"));
        assert!(!store.remove(&a).expect("remove again"));
        assert!(!store.contains(&a).expect("contains after remove"));
    }

    #[test]
    fn file_store_persists_across_reloads_and_rejects_oversized_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state").join("devices.cbor");
        let a = DeviceIdentity::generate().expect("gen").device_id();

        let store = FilePairedDeviceStore::new(&path);
        store
            .add(PairedDevice::new(a, "Workstation", 1_700_000_000).expect("device"))
            .expect("add");

        let reloaded = FilePairedDeviceStore::new(&path);
        let found = reloaded.get(&a).expect("get").expect("present");
        assert_eq!(found.device_name, "Workstation");
        assert_eq!(found.device_id, a);
        assert!(!found.clipboard_sync);

        assert!(reloaded.set_clipboard_sync(&a, true).expect("enable sync"));
        assert!(reloaded.set_auto_accept(&a, true).expect("enable auto"));
        let reloaded_again = FilePairedDeviceStore::new(&path);
        let reloaded_a = reloaded_again.get(&a).expect("get").expect("present");
        assert!(reloaded_a.clipboard_sync);
        assert!(reloaded_a.auto_accept);
        let missing = DeviceIdentity::generate().expect("gen").device_id();
        assert!(
            !reloaded_again
                .set_clipboard_sync(&missing, true)
                .expect("missing")
        );
        assert!(
            !reloaded_again
                .set_auto_accept(&missing, true)
                .expect("missing")
        );

        assert!(reloaded.remove(&a).expect("remove"));
        assert!(reloaded.list().expect("list").is_empty());

        // Oversized file must be rejected before deserialization.
        let oversized = dir.path().join("oversized.cbor");
        fs::write(&oversized, vec![0u8; (MAX_STORE_FILE_BYTES as usize) + 1]).expect("write");
        let bad_store = FilePairedDeviceStore::new(&oversized);
        assert!(matches!(
            bad_store.list(),
            Err(StoreError::FileTooLarge { .. })
        ));
    }
}
