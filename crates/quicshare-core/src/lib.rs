pub mod conn_manager;
pub mod discovery;
pub mod error;
pub mod identity;
pub mod pairing;
pub mod store;
pub mod transport;

pub use conn_manager::{
    BackoffPolicy, ConnectionDirection, ConnectionEvent, ConnectionManager, ConnectionManagerHandle,
};
pub use discovery::{
    DiscoveredPeer, DiscoveryEvent, MDNS_PROTOCOL_VERSION, MDNS_SERVICE_TYPE, MdnsDiscovery,
    device_id_hash, is_valid_device_id_hash, parse_discovered_service, resolve_paired_peer,
};
pub use error::{
    CoreError, DiscoveryError, IdentityError, PairingError, StoreError, TransportError,
};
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
pub use transport::{
    ERR_CODE_UNPAIRED_PEER, QUICSHARE_ALPN, QuicShareEndpoint, TransportConfig,
    device_id_from_endpoint_id,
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
