pub mod error;
pub mod identity;
pub mod pairing;
pub mod store;

pub use error::{CoreError, IdentityError, PairingError, StoreError};
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub use identity::OsKeyringStore;
pub use identity::{
    DeviceId, DeviceIdentity, FallbackKeyStore, FileKeyStore, KeyStore, MemoryKeyStore,
};
pub use pairing::{
    DEFAULT_CODE_TTL, DEFAULT_MAX_ATTEMPTS, DEFAULT_MAX_MESSAGE_BYTES, PairingCode, PairingConfig,
    PairingJoiner, PairingOffer, PairingWireMessage, PendingJoiner, PendingOfferAttempt,
    pair_in_process, pair_in_process_at,
};
pub use store::{
    FilePairedDeviceStore, MemoryPairedDeviceStore, PairedDevice, PairedDeviceStore,
    validate_device_name,
};

/// Returns the crate version of `quicshare-core`.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_non_empty() {
        assert!(!version().is_empty());
    }
}
