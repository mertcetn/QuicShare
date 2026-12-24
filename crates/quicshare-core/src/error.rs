use thiserror::Error;

/// Errors produced by device identity generation, encoding, verification, or key storage.
#[derive(Debug, Error)]
pub enum IdentityError {
    #[error("failed to generate cryptographically secure random bytes")]
    RandomGeneration,

    #[error("invalid Ed25519 public key bytes")]
    InvalidPublicKey,

    #[error("invalid hex encoding for device ID")]
    InvalidHex,

    #[error("invalid stored secret key length: expected 32 bytes, got {0}")]
    InvalidSecretLength(usize),

    #[error("invalid Ed25519 signature")]
    InvalidSignature,

    #[error("key storage I/O error: {0}")]
    StorageIo(#[from] std::io::Error),

    #[error("key storage error: {0}")]
    KeyStore(String),

    #[error("key storage lock poisoned")]
    LockPoisoned,
}

/// Errors produced by the paired-device store.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("invalid device name: {0}")]
    InvalidDeviceName(&'static str),

    #[error("paired-device store exceeds maximum size of {max_bytes} bytes")]
    FileTooLarge { max_bytes: u64 },

    #[error("unsupported paired-device store version: {0}")]
    UnsupportedVersion(u32),

    #[error("paired-device store serialization failed: {0}")]
    Serialization(String),

    #[error("paired-device store I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("paired-device store lock poisoned")]
    LockPoisoned,
}

/// Errors produced during pairing code handling or the SPAKE2 handshake.
#[derive(Debug, Error)]
pub enum PairingError {
    #[error("invalid pairing code format")]
    InvalidCodeFormat,

    #[error("pairing code has expired")]
    CodeExpired,

    #[error("pairing code has already been used")]
    CodeAlreadyUsed,

    #[error("maximum pairing attempts ({max_attempts}) exceeded; generate a new code")]
    TooManyAttempts { max_attempts: u32 },

    #[error("pairing wire message exceeds maximum size of {max_bytes} bytes")]
    MessageTooLarge { max_bytes: usize },

    #[error("unexpected or malformed pairing message")]
    InvalidMessage,

    #[error("pairing authentication failed")]
    AuthenticationFailed,

    #[error("cannot pair a device with itself")]
    SelfPairing,

    #[error("failed to generate random bytes for pairing")]
    RandomGeneration,

    #[error("pairing channel error")]
    ChannelClosed,

    #[error("identity error during pairing: {0}")]
    Identity(#[from] IdentityError),

    #[error("store error during pairing: {0}")]
    Store(#[from] StoreError),
}

/// Errors produced by LAN mDNS discovery.
#[derive(Debug, Error)]
pub enum DiscoveryError {
    #[error("mDNS error: {0}")]
    Mdns(String),

    #[error("invalid mDNS service info: {0}")]
    InvalidServiceInfo(String),

    #[error("discovery event channel closed")]
    ChannelClosed,

    #[error("store error during discovery: {0}")]
    Store(#[from] StoreError),
}

/// Errors produced by the authenticated `iroh` QUIC transport layer.
#[derive(Debug, Error)]
pub enum TransportError {
    #[error("invalid endpoint public key")]
    InvalidEndpointKey,

    #[error("failed to bind transport endpoint: {0}")]
    Bind(String),

    #[error("failed to connect to peer: {0}")]
    Connect(String),

    #[error("peer is not paired")]
    UnpairedPeer,

    #[error("no peer socket addresses provided")]
    NoAddresses,

    #[error("transport endpoint is closed")]
    EndpointClosed,

    #[error("identity error in transport: {0}")]
    Identity(#[from] IdentityError),

    #[error("store error in transport: {0}")]
    Store(#[from] StoreError),
}

/// Top-level error type aggregating all `quicshare-core` errors.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error(transparent)]
    Identity(#[from] IdentityError),

    #[error(transparent)]
    Store(#[from] StoreError),

    #[error(transparent)]
    Pairing(#[from] PairingError),

    #[error(transparent)]
    Discovery(#[from] DiscoveryError),

    #[error(transparent)]
    Transport(#[from] TransportError),
}
