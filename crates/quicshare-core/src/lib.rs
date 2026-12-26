pub mod clipboard;
pub mod clipboard_sync;
pub mod cloud_crypto;
pub mod conn_manager;
pub mod discovery;
pub mod error;
pub mod identity;
pub mod pairing;
pub mod protocol;
pub mod server_auth;
pub mod store;
pub mod transfer;
pub mod transport;

pub use clipboard::{
    ClipboardBackend, ClipboardContent, ClipboardEventSource, ClipboardRead, ClipboardSettings,
    ClipboardSettingsStore, ClipboardWatchGuard, DEFAULT_MAX_INLINE_CLIPBOARD_BYTES,
    FileClipboardSettingsStore, MAX_DECODED_RGBA_BYTES, MAX_PNG_DIMENSION, MIME_IMAGE_PNG,
    MIME_TEXT_PLAIN, MemoryClipboardSettingsStore, MockClipboard, decode_png_to_rgba,
    encode_rgba_to_png, is_concealed_format_name,
};
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub use clipboard::{DesktopClipboard, DesktopClipboardWatcher};
pub use clipboard_sync::{ClipboardSyncEngine, ClipboardSyncEvent, send_clipboard_update};
pub use cloud_crypto::{
    AES_GCM_NONCE_LEN, AES_GCM_TAG_LEN, CLOUD_BLOB_HEADER_LEN, CLOUD_BLOB_MAGIC,
    CLOUD_BLOB_VERSION, DEFAULT_CLOUD_CHUNK_SIZE, MAX_CLOUD_CHUNK_SIZE, VaultKey,
    decrypt_blob_stream, decrypt_metadata, encrypt_blob_stream, encrypt_metadata,
};
pub use conn_manager::{
    BackoffPolicy, ConnectionDirection, ConnectionEvent, ConnectionManager, ConnectionManagerHandle,
};
pub use discovery::{
    DiscoveredPeer, DiscoveryEvent, MDNS_PROTOCOL_VERSION, MDNS_SERVICE_TYPE, MdnsDiscovery,
    device_id_hash, is_valid_device_id_hash, parse_discovered_service, resolve_paired_peer,
};
pub use error::{
    ClipboardError, CloudCryptoError, CoreError, DiscoveryError, IdentityError, PairingError,
    StoreError, TransferError, TransportError,
};
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
pub use identity::OsKeyringStore;
pub use identity::{
    DeviceId, DeviceIdentity, FallbackKeyStore, FileKeyStore, KeyStore, MemoryKeyStore,
};
pub use iroh::endpoint::Connection;
pub use pairing::{
    DEFAULT_CODE_TTL, DEFAULT_MAX_ATTEMPTS, DEFAULT_MAX_MESSAGE_BYTES, PairingCode, PairingConfig,
    PairingJoiner, PairingOffer, PairingOfferServer, PairingWireMessage, PendingJoiner,
    PendingOfferAttempt, join_over_tcp, pair_in_process, pair_in_process_at,
};
pub use protocol::{
    ClipboardPayload, ControlMessage, DEFAULT_CHUNK_SIZE, DEFAULT_MAX_CONCURRENT_TRANSFERS,
    DEFAULT_MAX_CONTROL_MESSAGE_BYTES, DEFAULT_MAX_DATA_HEADER_BYTES, DEFAULT_MAX_FILENAME_BYTES,
    DEFAULT_MAX_FILES_PER_OFFER, DataStreamHeader, FileMetadata, PROTOCOL_VERSION, ProtocolLimits,
    TransferId, decode_control_message, decode_data_header, encode_control_message,
    encode_data_header, extract_safe_filename, read_control_message, read_data_header,
    validate_filename, validate_transfer_offer, write_control_message, write_data_header,
};
pub use server_auth::{
    HEADER_DEVICE_ID, HEADER_NONCE, HEADER_SIGNATURE, HEADER_TIMESTAMP, SignedRequestHeaders,
    body_blake3_hex, bytes_to_hex, canonical_request_bytes, sign_enrollment_token,
    sign_server_request, verify_enrollment_token, verify_server_request,
};
pub use store::{
    FilePairedDeviceStore, MemoryPairedDeviceStore, PairedDevice, PairedDeviceStore,
    validate_device_name,
};
pub use transfer::{
    FileCollisionPolicy, ReceivedFile, SendSummary, StreamFileSource, TransferCancelHandle,
    TransferOfferInfo, TransferProgressEvent, TransferReceiver, TransferSummary, cancel_channel,
    hash_file_streaming, resume_part_path, send_files, send_stream_sources,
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
