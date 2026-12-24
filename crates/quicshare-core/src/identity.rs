use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Mutex;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

use crate::error::IdentityError;

const SECRET_KEY_LEN: usize = 32;
const PUBLIC_KEY_LEN: usize = 32;
const HEX_LEN: usize = PUBLIC_KEY_LEN * 2;

/// Unique device identifier backed by a validated 32-byte Ed25519 public key.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId([u8; PUBLIC_KEY_LEN]);

impl DeviceId {
    /// Validates raw bytes as an Ed25519 verifying key and constructs a `DeviceId`.
    pub fn from_bytes(bytes: [u8; PUBLIC_KEY_LEN]) -> Result<Self, IdentityError> {
        VerifyingKey::from_bytes(&bytes).map_err(|_| IdentityError::InvalidPublicKey)?;
        Ok(Self(bytes))
    }

    /// Returns the raw 32-byte Ed25519 public key representation.
    pub fn as_bytes(&self) -> &[u8; PUBLIC_KEY_LEN] {
        &self.0
    }

    /// Reconstructs the `ed25519_dalek::VerifyingKey` for signature verification.
    pub fn verifying_key(&self) -> Result<VerifyingKey, IdentityError> {
        VerifyingKey::from_bytes(&self.0).map_err(|_| IdentityError::InvalidPublicKey)
    }

    /// Encodes the full 32-byte public key as lowercase hexadecimal.
    pub fn to_hex(&self) -> String {
        let mut out = String::with_capacity(HEX_LEN);
        for byte in &self.0 {
            use fmt::Write;
            let _ = write!(&mut out, "{byte:02x}");
        }
        out
    }

    /// Decodes a 64-character hex string and validates the resulting public key.
    pub fn from_hex(hex: &str) -> Result<Self, IdentityError> {
        if hex.len() != HEX_LEN {
            return Err(IdentityError::InvalidHex);
        }
        let mut bytes = [0u8; PUBLIC_KEY_LEN];
        let raw = hex.as_bytes();
        for (i, byte) in bytes.iter_mut().enumerate() {
            let hi = decode_hex_nibble(raw[i * 2]).ok_or(IdentityError::InvalidHex)?;
            let lo = decode_hex_nibble(raw[i * 2 + 1]).ok_or(IdentityError::InvalidHex)?;
            *byte = (hi << 4) | lo;
        }
        Self::from_bytes(bytes)
    }

    /// Returns a short, log-safe identifier (first 8 lowercase hex characters).
    pub fn short_id(&self) -> String {
        let mut out = String::with_capacity(8);
        for byte in &self.0[..4] {
            use fmt::Write;
            let _ = write!(&mut out, "{byte:02x}");
        }
        out
    }
}

fn decode_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceId({})", self.short_id())
    }
}

impl FromStr for DeviceId {
    type Err = IdentityError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_hex(s)
    }
}

impl Serialize for DeviceId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serde_bytes::Bytes::new(&self.0).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for DeviceId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let bytes: Vec<u8> = serde_bytes::deserialize(deserializer)?;
        let array: [u8; PUBLIC_KEY_LEN] = bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("expected 32-byte Ed25519 public key"))?;
        Self::from_bytes(array).map_err(|_| serde::de::Error::custom("invalid Ed25519 public key"))
    }
}

/// Device Ed25519 identity. The underlying signing key is zeroized on drop.
pub struct DeviceIdentity {
    signing_key: SigningKey,
}

impl fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceIdentity")
            .field("device_id", &self.device_id().short_id())
            .finish()
    }
}

impl DeviceIdentity {
    /// Generates a new random Ed25519 device identity using the OS CSPRNG.
    pub fn generate() -> Result<Self, IdentityError> {
        let mut seed = Zeroizing::new([0u8; SECRET_KEY_LEN]);
        getrandom::fill(seed.as_mut()).map_err(|_| IdentityError::RandomGeneration)?;
        Ok(Self::from_secret_bytes(&seed))
    }

    /// Reconstructs a `DeviceIdentity` from a 32-byte Ed25519 secret seed.
    pub fn from_secret_bytes(secret: &[u8; SECRET_KEY_LEN]) -> Self {
        Self {
            signing_key: SigningKey::from_bytes(secret),
        }
    }

    /// Exports the 32-byte secret seed wrapped in `Zeroizing`.
    pub fn secret_bytes(&self) -> Zeroizing<[u8; SECRET_KEY_LEN]> {
        Zeroizing::new(self.signing_key.to_bytes())
    }

    /// Returns this device's public `DeviceId`.
    pub fn device_id(&self) -> DeviceId {
        DeviceId(self.signing_key.verifying_key().to_bytes())
    }

    /// Returns the `ed25519_dalek::VerifyingKey` for this device.
    pub fn verifying_key(&self) -> VerifyingKey {
        self.signing_key.verifying_key()
    }

    /// Signs a message with this device's Ed25519 private key.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing_key.sign(message).to_bytes()
    }

    /// Strictly verifies an Ed25519 signature against `device_id`.
    pub fn verify_strict(
        device_id: &DeviceId,
        message: &[u8],
        signature: &[u8; 64],
    ) -> Result<(), IdentityError> {
        let key = device_id.verifying_key()?;
        let sig = Signature::from_bytes(signature);
        key.verify_strict(message, &sig)
            .map_err(|_| IdentityError::InvalidSignature)
    }

    /// Loads an existing identity from `store`, or generates and persists a new one.
    pub fn load_or_generate<S: KeyStore>(store: &S) -> Result<Self, IdentityError> {
        if let Some(secret) = store.load_secret()? {
            let identity = Self::from_secret_bytes(&secret);
            tracing::debug!(device = %identity.device_id().short_id(), "loaded device identity");
            return Ok(identity);
        }

        let identity = Self::generate()?;
        let secret = identity.secret_bytes();
        store.save_secret(&secret)?;
        tracing::info!(device = %identity.device_id().short_id(), "generated new device identity");
        Ok(identity)
    }
}

/// Persistence backend for the 32-byte Ed25519 device secret seed.
pub trait KeyStore {
    fn load_secret(&self) -> Result<Option<Zeroizing<[u8; SECRET_KEY_LEN]>>, IdentityError>;
    fn save_secret(&self, secret: &[u8; SECRET_KEY_LEN]) -> Result<(), IdentityError>;
    fn delete_secret(&self) -> Result<(), IdentityError>;
}

/// In-memory `KeyStore` implementation intended for tests and ephemeral sessions.
#[derive(Default)]
pub struct MemoryKeyStore {
    secret: Mutex<Option<Zeroizing<[u8; SECRET_KEY_LEN]>>>,
}

impl MemoryKeyStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl KeyStore for MemoryKeyStore {
    fn load_secret(&self) -> Result<Option<Zeroizing<[u8; SECRET_KEY_LEN]>>, IdentityError> {
        let guard = self
            .secret
            .lock()
            .map_err(|_| IdentityError::LockPoisoned)?;
        Ok(guard.as_ref().map(|s| Zeroizing::new(**s)))
    }

    fn save_secret(&self, secret: &[u8; SECRET_KEY_LEN]) -> Result<(), IdentityError> {
        let mut guard = self
            .secret
            .lock()
            .map_err(|_| IdentityError::LockPoisoned)?;
        *guard = Some(Zeroizing::new(*secret));
        Ok(())
    }

    fn delete_secret(&self) -> Result<(), IdentityError> {
        let mut guard = self
            .secret
            .lock()
            .map_err(|_| IdentityError::LockPoisoned)?;
        *guard = None;
        Ok(())
    }
}

/// File-backed `KeyStore` using atomic temp-file replacement and `0o600` permissions on Unix.
pub struct FileKeyStore {
    path: PathBuf,
}

impl FileKeyStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl KeyStore for FileKeyStore {
    fn load_secret(&self) -> Result<Option<Zeroizing<[u8; SECRET_KEY_LEN]>>, IdentityError> {
        let mut file = match File::open(&self.path) {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(IdentityError::StorageIo(err)),
        };

        let metadata = file.metadata()?;
        if metadata.len() != SECRET_KEY_LEN as u64 {
            return Err(IdentityError::InvalidSecretLength(
                usize::try_from(metadata.len()).unwrap_or(usize::MAX),
            ));
        }

        let mut buf = Zeroizing::new(vec![0u8; SECRET_KEY_LEN]);
        file.read_exact(buf.as_mut_slice())?;
        let mut out = Zeroizing::new([0u8; SECRET_KEY_LEN]);
        out.copy_from_slice(buf.as_slice());
        Ok(Some(out))
    }

    fn save_secret(&self, secret: &[u8; SECRET_KEY_LEN]) -> Result<(), IdentityError> {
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
        tmp.write_all(secret)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.path)
            .map_err(|err| IdentityError::StorageIo(err.error))?;
        Ok(())
    }

    fn delete_secret(&self) -> Result<(), IdentityError> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(IdentityError::StorageIo(err)),
        }
    }
}

#[cfg(unix)]
fn set_owner_only_file_permissions(file: &File) -> Result<(), IdentityError> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_owner_only_file_permissions(_file: &File) -> Result<(), IdentityError> {
    Ok(())
}

#[cfg(unix)]
fn set_owner_only_dir_permissions(dir: &Path) -> Result<(), IdentityError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_owner_only_dir_permissions(_dir: &Path) -> Result<(), IdentityError> {
    Ok(())
}

/// OS credential store backend for desktop platforms (`keyring`).
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub struct OsKeyringStore {
    service: String,
    account: String,
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
impl OsKeyringStore {
    pub const DEFAULT_SERVICE: &'static str = "quicshare";
    pub const DEFAULT_ACCOUNT: &'static str = "device-identity-ed25519";

    pub fn new(service: impl Into<String>, account: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            account: account.into(),
        }
    }

    fn entry(&self) -> Result<keyring::Entry, IdentityError> {
        keyring::Entry::new(&self.service, &self.account)
            .map_err(|err| IdentityError::KeyStore(err.to_string()))
    }
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
impl Default for OsKeyringStore {
    fn default() -> Self {
        Self::new(Self::DEFAULT_SERVICE, Self::DEFAULT_ACCOUNT)
    }
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
impl KeyStore for OsKeyringStore {
    fn load_secret(&self) -> Result<Option<Zeroizing<[u8; SECRET_KEY_LEN]>>, IdentityError> {
        let entry = self.entry()?;
        match entry.get_secret() {
            Ok(raw) => {
                let raw = Zeroizing::new(raw);
                if raw.len() != SECRET_KEY_LEN {
                    return Err(IdentityError::InvalidSecretLength(raw.len()));
                }
                let mut out = Zeroizing::new([0u8; SECRET_KEY_LEN]);
                out.copy_from_slice(raw.as_slice());
                Ok(Some(out))
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(IdentityError::KeyStore(err.to_string())),
        }
    }

    fn save_secret(&self, secret: &[u8; SECRET_KEY_LEN]) -> Result<(), IdentityError> {
        let entry = self.entry()?;
        entry
            .set_secret(secret)
            .map_err(|err| IdentityError::KeyStore(err.to_string()))
    }

    fn delete_secret(&self) -> Result<(), IdentityError> {
        let entry = self.entry()?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(IdentityError::KeyStore(err.to_string())),
        }
    }
}

/// Attempts a primary `KeyStore` first and falls back to a secondary store if the primary fails.
pub struct FallbackKeyStore<P, F> {
    primary: P,
    fallback: F,
}

impl<P, F> FallbackKeyStore<P, F> {
    pub fn new(primary: P, fallback: F) -> Self {
        Self { primary, fallback }
    }
}

impl<P: KeyStore, F: KeyStore> KeyStore for FallbackKeyStore<P, F> {
    fn load_secret(&self) -> Result<Option<Zeroizing<[u8; SECRET_KEY_LEN]>>, IdentityError> {
        match self.primary.load_secret() {
            Ok(Some(secret)) => Ok(Some(secret)),
            Ok(None) => self.fallback.load_secret(),
            Err(err) => {
                tracing::warn!(error = %err, "primary key store unavailable, falling back");
                self.fallback.load_secret()
            }
        }
    }

    fn save_secret(&self, secret: &[u8; SECRET_KEY_LEN]) -> Result<(), IdentityError> {
        match self.primary.save_secret(secret) {
            Ok(()) => Ok(()),
            Err(err) => {
                tracing::warn!(error = %err, "primary key store write failed, falling back");
                self.fallback.save_secret(secret)
            }
        }
    }

    fn delete_secret(&self) -> Result<(), IdentityError> {
        let primary_res = self.primary.delete_secret();
        let fallback_res = self.fallback.delete_secret();
        match (primary_res, fallback_res) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(_), Ok(())) | (Ok(()), Err(_)) => Ok(()),
            (Err(err), Err(_)) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingKeyStore;

    impl KeyStore for FailingKeyStore {
        fn load_secret(&self) -> Result<Option<Zeroizing<[u8; SECRET_KEY_LEN]>>, IdentityError> {
            Err(IdentityError::KeyStore("unavailable".into()))
        }

        fn save_secret(&self, _secret: &[u8; SECRET_KEY_LEN]) -> Result<(), IdentityError> {
            Err(IdentityError::KeyStore("unavailable".into()))
        }

        fn delete_secret(&self) -> Result<(), IdentityError> {
            Err(IdentityError::KeyStore("unavailable".into()))
        }
    }

    #[test]
    fn device_id_hex_round_trip_and_validation() {
        let id = DeviceIdentity::generate().expect("generate").device_id();
        let hex = id.to_hex();
        assert_eq!(hex.len(), 64);
        assert_eq!(DeviceId::from_hex(&hex).expect("parse"), id);
        assert_eq!(DeviceId::from_hex(&hex.to_uppercase()).expect("parse"), id);
        assert!(DeviceId::from_hex("abcd").is_err());
        assert!(DeviceId::from_hex(&"z".repeat(64)).is_err());
    }

    #[test]
    fn identity_debug_redacts_secret_bytes() {
        let identity = DeviceIdentity::generate().expect("generate");
        let secret_hex = {
            let s = identity.secret_bytes();
            let mut h = String::with_capacity(64);
            for b in s.iter() {
                use fmt::Write;
                let _ = write!(&mut h, "{b:02x}");
            }
            h
        };
        let debug = format!("{identity:?}");
        assert!(debug.contains(&identity.device_id().short_id()));
        assert!(!debug.contains(&secret_hex));
    }

    #[test]
    fn file_keystore_persists_and_reloads_identity() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("keys").join("identity.key");
        let store = FileKeyStore::new(&path);

        let first = DeviceIdentity::load_or_generate(&store).expect("create");
        let second = DeviceIdentity::load_or_generate(&store).expect("reload");
        assert_eq!(first.device_id(), second.device_id());
        assert_eq!(
            first.secret_bytes().as_ref(),
            second.secret_bytes().as_ref()
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        store.delete_secret().expect("delete");
        assert!(store.load_secret().expect("load after delete").is_none());
    }

    #[test]
    fn fallback_keystore_uses_secondary_when_primary_fails() {
        let fallback = FallbackKeyStore::new(FailingKeyStore, MemoryKeyStore::new());
        let first = DeviceIdentity::load_or_generate(&fallback).expect("generate via fallback");
        let second = DeviceIdentity::load_or_generate(&fallback).expect("reload via fallback");
        assert_eq!(first.device_id(), second.device_id());
    }

    #[test]
    fn sign_and_verify_strict_round_trip() {
        let identity = DeviceIdentity::generate().expect("generate");
        let msg = b"quicshare identity test";
        let sig = identity.sign(msg);
        DeviceIdentity::verify_strict(&identity.device_id(), msg, &sig).expect("valid signature");
        assert!(DeviceIdentity::verify_strict(&identity.device_id(), b"tampered", &sig).is_err());
    }
}
