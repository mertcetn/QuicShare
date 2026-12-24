use std::collections::HashSet;
use std::fmt;
use std::fmt::Write as _;
use std::path::Path;

use iroh::endpoint::{ReadExactError, RecvStream, SendStream};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::TransferError;
use crate::identity::DeviceId;

/// Current QuicShare control-protocol version.
pub const PROTOCOL_VERSION: u32 = 1;

/// Default streaming chunk size (256 KiB).
pub const DEFAULT_CHUNK_SIZE: usize = 256 * 1024;

/// Default maximum size of a single CBOR control message payload (256 KiB).
pub const DEFAULT_MAX_CONTROL_MESSAGE_BYTES: usize = 256 * 1024;

/// Default maximum number of files permitted in a single transfer offer.
pub const DEFAULT_MAX_FILES_PER_OFFER: usize = 1024;

/// Default maximum permitted filename length in UTF-8 bytes.
pub const DEFAULT_MAX_FILENAME_BYTES: usize = 255;

/// Default maximum concurrent incoming transfers per receiver instance.
pub const DEFAULT_MAX_CONCURRENT_TRANSFERS: usize = 4;

/// Maximum permitted byte size for a unidirectional data stream header frame.
pub const DEFAULT_MAX_DATA_HEADER_BYTES: usize = 256;

const LENGTH_PREFIX_BYTES: usize = 4;
const TRANSFER_ID_BYTES: usize = 16;

/// Limits enforced on incoming offers, protocol frames, and transfer streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtocolLimits {
    pub max_control_message_bytes: usize,
    pub max_files_per_offer: usize,
    pub max_filename_bytes: usize,
    pub max_concurrent_transfers: usize,
    pub chunk_size: usize,
}

impl Default for ProtocolLimits {
    fn default() -> Self {
        Self {
            max_control_message_bytes: DEFAULT_MAX_CONTROL_MESSAGE_BYTES,
            max_files_per_offer: DEFAULT_MAX_FILES_PER_OFFER,
            max_filename_bytes: DEFAULT_MAX_FILENAME_BYTES,
            max_concurrent_transfers: DEFAULT_MAX_CONCURRENT_TRANSFERS,
            chunk_size: DEFAULT_CHUNK_SIZE,
        }
    }
}

/// Unique 128-bit identifier for a file transfer session.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TransferId([u8; TRANSFER_ID_BYTES]);

impl TransferId {
    /// Generates a cryptographically random transfer ID.
    pub fn generate() -> Result<Self, TransferError> {
        let mut bytes = [0u8; TRANSFER_ID_BYTES];
        getrandom::fill(&mut bytes).map_err(|_| TransferError::RandomGeneration)?;
        Ok(Self(bytes))
    }

    pub fn from_bytes(bytes: [u8; TRANSFER_ID_BYTES]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; TRANSFER_ID_BYTES] {
        &self.0
    }

    pub fn to_hex(&self) -> String {
        let mut out = String::with_capacity(TRANSFER_ID_BYTES * 2);
        for byte in &self.0 {
            let _ = write!(&mut out, "{byte:02x}");
        }
        out
    }
}

impl fmt::Display for TransferId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for TransferId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TransferId({})", &self.to_hex()[..8])
    }
}

impl Serialize for TransferId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serde_bytes::Bytes::new(&self.0).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for TransferId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let bytes: Vec<u8> = serde_bytes::deserialize(deserializer)?;
        let array: [u8; TRANSFER_ID_BYTES] = bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("expected 16-byte transfer ID"))?;
        Ok(Self(array))
    }
}

mod opt_blake3_bytes {
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        value: &Option<[u8; 32]>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(bytes) => serializer.serialize_some(serde_bytes::Bytes::new(bytes)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<[u8; 32]>, D::Error> {
        let opt: Option<serde_bytes::ByteBuf> = serde::Deserialize::deserialize(deserializer)?;
        match opt {
            None => Ok(None),
            Some(buf) => {
                let array: [u8; 32] = buf
                    .into_vec()
                    .try_into()
                    .map_err(|_| serde::de::Error::custom("expected 32-byte BLAKE3 hash"))?;
                Ok(Some(array))
            }
        }
    }
}

/// Validates a single basename received over the network or extracted from a local path.
pub fn validate_filename(raw: &str, max_bytes: usize) -> Result<String, TransferError> {
    if raw.is_empty() || raw.trim().is_empty() {
        return Err(TransferError::InvalidFilename("must not be empty"));
    }
    if raw.len() > max_bytes {
        return Err(TransferError::InvalidFilename("exceeds maximum length"));
    }
    if raw == "." || raw == ".." {
        return Err(TransferError::InvalidFilename(
            "relative directory traversal name is forbidden",
        ));
    }
    if raw.chars().any(char::is_control) {
        return Err(TransferError::InvalidFilename(
            "must not contain control characters",
        ));
    }
    if raw
        .chars()
        .any(|c| matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return Err(TransferError::InvalidFilename(
            "contains forbidden path or reserved character",
        ));
    }
    if raw.ends_with('.') || raw.ends_with(' ') {
        return Err(TransferError::InvalidFilename(
            "must not end with a dot or space",
        ));
    }
    if is_reserved_windows_name(raw) {
        return Err(TransferError::InvalidFilename(
            "reserved Windows device name",
        ));
    }
    Ok(raw.to_owned())
}

fn is_reserved_windows_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || matches_indexed_device(&upper, "COM")
        || matches_indexed_device(&upper, "LPT")
}

fn matches_indexed_device(upper: &str, prefix: &str) -> bool {
    upper
        .strip_prefix(prefix)
        .is_some_and(|rest| rest.len() == 1 && rest.bytes().all(|b| b.is_ascii_digit()))
}

/// Strips directory components from a sender-side local path and validates the basename.
pub fn extract_safe_filename(path: &Path, max_bytes: usize) -> Result<String, TransferError> {
    let file_name = path
        .file_name()
        .ok_or(TransferError::InvalidFilename("path has no file name"))?
        .to_str()
        .ok_or(TransferError::InvalidFilename(
            "filename is not valid UTF-8",
        ))?;
    validate_filename(file_name, max_bytes)
}

/// File entry described in a `TransferOffer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMetadata {
    pub name: String,
    pub size: u64,
    #[serde(default, with = "opt_blake3_bytes")]
    pub blake3_hash: Option<[u8; 32]>,
}

/// Inline bytes or a server-stored blob reference for clipboard updates (used in Phase 5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipboardPayload {
    Inline(#[serde(with = "serde_bytes")] Vec<u8>),
    BlobRef(String),
}

/// Control-stream protocol messages (v1, CBOR-encoded, `u32` big-endian length-prefixed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlMessage {
    Hello {
        version: u32,
        device_id: DeviceId,
        device_name: String,
        #[serde(default)]
        capabilities: Vec<String>,
    },
    TransferOffer {
        transfer_id: TransferId,
        files: Vec<FileMetadata>,
    },
    OfferResponse {
        transfer_id: TransferId,
        accept: bool,
        #[serde(default)]
        reason: Option<String>,
        #[serde(default)]
        resume_offsets: Vec<u64>,
    },
    TransferProgress {
        transfer_id: TransferId,
        bytes: u64,
    },
    TransferDone {
        transfer_id: TransferId,
    },
    TransferAbort {
        transfer_id: TransferId,
        reason: String,
    },
    ClipboardUpdate {
        seq: u64,
        origin_device_id: DeviceId,
        mime: String,
        payload: ClipboardPayload,
    },
    Ping,
    Pong,
}

/// Header written at the start of each unidirectional file-transfer data stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataStreamHeader {
    pub transfer_id: TransferId,
    pub file_index: u32,
    pub offset: u64,
}

/// Validates receiver-side constraints on an incoming `TransferOffer`.
pub fn validate_transfer_offer(
    files: &[FileMetadata],
    limits: &ProtocolLimits,
) -> Result<(), TransferError> {
    if files.is_empty() {
        return Err(TransferError::EmptyOffer);
    }
    if files.len() > limits.max_files_per_offer {
        return Err(TransferError::TooManyFiles {
            count: files.len(),
            max: limits.max_files_per_offer,
        });
    }

    let mut seen = HashSet::with_capacity(files.len());
    for file in files {
        validate_filename(&file.name, limits.max_filename_bytes)?;
        let folded = file.name.to_ascii_lowercase();
        if !seen.insert(folded) {
            return Err(TransferError::DuplicateFilename);
        }
    }
    Ok(())
}

/// Encodes a serializable value as a `u32` big-endian length-prefixed CBOR frame.
pub fn encode_frame<T: Serialize>(value: &T, max_bytes: usize) -> Result<Vec<u8>, TransferError> {
    let mut payload = Vec::new();
    ciborium::into_writer(value, &mut payload)
        .map_err(|err| TransferError::InvalidFrame(err.to_string()))?;
    if payload.is_empty() {
        return Err(TransferError::InvalidFrame("encoded frame is empty".into()));
    }
    if payload.len() > max_bytes {
        return Err(TransferError::FrameTooLarge {
            size: payload.len(),
            max: max_bytes,
        });
    }

    let len_u32 = u32::try_from(payload.len()).map_err(|_| TransferError::FrameTooLarge {
        size: payload.len(),
        max: max_bytes,
    })?;
    let mut frame = Vec::with_capacity(LENGTH_PREFIX_BYTES + payload.len());
    frame.extend_from_slice(&len_u32.to_be_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Decodes a `u32` big-endian length-prefixed CBOR frame from a complete slice,
/// enforcing `max_bytes` before deserializing.
pub fn decode_frame<T: DeserializeOwned>(
    frame: &[u8],
    max_bytes: usize,
) -> Result<T, TransferError> {
    if frame.len() < LENGTH_PREFIX_BYTES {
        return Err(TransferError::InvalidFrame(
            "frame shorter than length prefix".into(),
        ));
    }
    let len_bytes: [u8; LENGTH_PREFIX_BYTES] = frame[..LENGTH_PREFIX_BYTES]
        .try_into()
        .map_err(|_| TransferError::InvalidFrame("invalid length prefix".into()))?;
    let declared_len = u32::from_be_bytes(len_bytes) as usize;
    if declared_len == 0 {
        return Err(TransferError::InvalidFrame("zero-length frame".into()));
    }
    if declared_len > max_bytes {
        return Err(TransferError::FrameTooLarge {
            size: declared_len,
            max: max_bytes,
        });
    }

    let payload = &frame[LENGTH_PREFIX_BYTES..];
    if payload.len() != declared_len {
        return Err(TransferError::InvalidFrame(
            "payload length does not match prefix".into(),
        ));
    }

    ciborium::from_reader(payload).map_err(|err| TransferError::InvalidFrame(err.to_string()))
}

pub fn encode_control_message(
    msg: &ControlMessage,
    max_bytes: usize,
) -> Result<Vec<u8>, TransferError> {
    encode_frame(msg, max_bytes)
}

pub fn decode_control_message(
    frame: &[u8],
    max_bytes: usize,
) -> Result<ControlMessage, TransferError> {
    decode_frame(frame, max_bytes)
}

pub fn encode_data_header(header: &DataStreamHeader) -> Result<Vec<u8>, TransferError> {
    encode_frame(header, DEFAULT_MAX_DATA_HEADER_BYTES)
}

pub fn decode_data_header(frame: &[u8]) -> Result<DataStreamHeader, TransferError> {
    decode_frame(frame, DEFAULT_MAX_DATA_HEADER_BYTES)
}

/// Writes a length-prefixed CBOR `ControlMessage` to a QUIC `SendStream`.
pub async fn write_control_message(
    stream: &mut SendStream,
    msg: &ControlMessage,
    max_bytes: usize,
) -> Result<(), TransferError> {
    let frame = encode_control_message(msg, max_bytes)?;
    stream
        .write_all(&frame)
        .await
        .map_err(|err| TransferError::StreamIo(err.to_string()))
}

/// Reads a length-prefixed CBOR `ControlMessage` from a QUIC `RecvStream`.
/// Returns `Ok(None)` on clean EOF before the 4-byte length prefix.
/// Enforces `max_bytes` before allocating the payload buffer.
pub async fn read_control_message(
    stream: &mut RecvStream,
    max_bytes: usize,
) -> Result<Option<ControlMessage>, TransferError> {
    read_frame_opt(stream, max_bytes).await
}

/// Writes a length-prefixed CBOR `DataStreamHeader` to a unidirectional QUIC `SendStream`.
pub async fn write_data_header(
    stream: &mut SendStream,
    header: &DataStreamHeader,
) -> Result<(), TransferError> {
    let frame = encode_data_header(header)?;
    stream
        .write_all(&frame)
        .await
        .map_err(|err| TransferError::StreamIo(err.to_string()))
}

/// Reads a length-prefixed CBOR `DataStreamHeader` from a unidirectional QUIC `RecvStream`.
pub async fn read_data_header(stream: &mut RecvStream) -> Result<DataStreamHeader, TransferError> {
    match read_frame_opt(stream, DEFAULT_MAX_DATA_HEADER_BYTES).await? {
        Some(header) => Ok(header),
        None => Err(TransferError::InvalidHeader(
            "stream ended before header".into(),
        )),
    }
}

async fn read_frame_opt<T: DeserializeOwned>(
    stream: &mut RecvStream,
    max_bytes: usize,
) -> Result<Option<T>, TransferError> {
    let mut len_buf = [0u8; LENGTH_PREFIX_BYTES];
    let mut filled = 0usize;
    while filled < LENGTH_PREFIX_BYTES {
        match stream.read(&mut len_buf[filled..]).await {
            Ok(Some(n)) => filled += n,
            Ok(None) if filled == 0 => return Ok(None),
            Ok(None) => return Err(TransferError::StreamClosed),
            Err(err) => return Err(TransferError::StreamIo(err.to_string())),
        }
    }

    let declared_len = u32::from_be_bytes(len_buf) as usize;
    if declared_len == 0 {
        return Err(TransferError::InvalidFrame("zero-length frame".into()));
    }
    if declared_len > max_bytes {
        return Err(TransferError::FrameTooLarge {
            size: declared_len,
            max: max_bytes,
        });
    }

    let mut payload = vec![0u8; declared_len];
    match stream.read_exact(&mut payload).await {
        Ok(()) => {}
        Err(ReadExactError::FinishedEarly(_)) => return Err(TransferError::StreamClosed),
        Err(ReadExactError::ReadError(err)) => {
            return Err(TransferError::StreamIo(err.to_string()));
        }
    }

    ciborium::from_reader(payload.as_slice())
        .map(Some)
        .map_err(|err| TransferError::InvalidFrame(err.to_string()))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::identity::DeviceIdentity;

    #[test]
    fn filename_validation_accepts_safe_names_and_rejects_malicious_ones() {
        for good in [
            "photo.png",
            "report_2026-12.pdf",
            "archive.tar.gz",
            "dosya adı.txt",
        ] {
            assert_eq!(
                validate_filename(good, DEFAULT_MAX_FILENAME_BYTES).expect(good),
                good
            );
        }

        let too_long = "a".repeat(DEFAULT_MAX_FILENAME_BYTES + 1);
        let bad_cases = [
            "",
            "   ",
            ".",
            "..",
            "../secret.txt",
            "..\\secret.txt",
            "/etc/passwd",
            "C:\\Windows\\System32\\cmd.exe",
            "dir/file.txt",
            "dir\\file.txt",
            "bad\0name.txt",
            "bad\nname.txt",
            "bad:stream.txt",
            "wild*.txt",
            "trailing.",
            "trailing ",
            "CON",
            "con.txt",
            "PRN",
            "AUX.log",
            "nul",
            "COM1",
            "com9.bin",
            "LPT0",
            "lpt4.prn",
            too_long.as_str(),
        ];
        for bad in bad_cases {
            assert!(
                validate_filename(bad, DEFAULT_MAX_FILENAME_BYTES).is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn transfer_offer_validation_enforces_limits_and_uniqueness() {
        let limits = ProtocolLimits {
            max_files_per_offer: 2,
            ..ProtocolLimits::default()
        };

        assert!(matches!(
            validate_transfer_offer(&[], &limits),
            Err(TransferError::EmptyOffer)
        ));

        let dup = vec![
            FileMetadata {
                name: "Report.txt".into(),
                size: 10,
                blake3_hash: None,
            },
            FileMetadata {
                name: "report.txt".into(),
                size: 10,
                blake3_hash: None,
            },
        ];
        assert!(matches!(
            validate_transfer_offer(&dup, &limits),
            Err(TransferError::DuplicateFilename)
        ));

        let too_many = vec![
            FileMetadata {
                name: "a".into(),
                size: 1,
                blake3_hash: None,
            },
            FileMetadata {
                name: "b".into(),
                size: 1,
                blake3_hash: None,
            },
            FileMetadata {
                name: "c".into(),
                size: 1,
                blake3_hash: None,
            },
        ];
        assert!(matches!(
            validate_transfer_offer(&too_many, &limits),
            Err(TransferError::TooManyFiles { count: 3, max: 2 })
        ));
    }

    #[test]
    fn oversized_and_truncated_frames_are_rejected() {
        let mut huge_header = Vec::new();
        huge_header.extend_from_slice(&u32::MAX.to_be_bytes());
        huge_header.extend_from_slice(&[0x00]);
        assert!(matches!(
            decode_control_message(&huge_header, DEFAULT_MAX_CONTROL_MESSAGE_BYTES),
            Err(TransferError::FrameTooLarge { .. })
        ));

        assert!(decode_control_message(&[0, 1], DEFAULT_MAX_CONTROL_MESSAGE_BYTES).is_err());
        assert!(decode_control_message(&[0, 0, 0, 0], DEFAULT_MAX_CONTROL_MESSAGE_BYTES).is_err());
    }

    #[test]
    fn hello_and_clipboard_control_messages_round_trip() {
        let id = DeviceIdentity::generate().expect("id").device_id();
        let hello = ControlMessage::Hello {
            version: PROTOCOL_VERSION,
            device_id: id,
            device_name: "Test Device".into(),
            capabilities: vec!["transfer".into(), "clipboard".into()],
        };
        let encoded = encode_control_message(&hello, DEFAULT_MAX_CONTROL_MESSAGE_BYTES)
            .expect("encode hello");
        let decoded = decode_control_message(&encoded, DEFAULT_MAX_CONTROL_MESSAGE_BYTES)
            .expect("decode hello");
        assert_eq!(hello, decoded);

        let clip = ControlMessage::ClipboardUpdate {
            seq: 42,
            origin_device_id: id,
            mime: "text/plain".into(),
            payload: ClipboardPayload::Inline(b"sample".to_vec()),
        };
        let encoded =
            encode_control_message(&clip, DEFAULT_MAX_CONTROL_MESSAGE_BYTES).expect("encode clip");
        let decoded = decode_control_message(&encoded, DEFAULT_MAX_CONTROL_MESSAGE_BYTES)
            .expect("decode clip");
        assert_eq!(clip, decoded);
    }

    proptest! {
        #[test]
        fn data_stream_header_round_trips(
            id_bytes in any::<[u8; 16]>(),
            file_index in any::<u32>(),
            offset in any::<u64>(),
        ) {
            let header = DataStreamHeader {
                transfer_id: TransferId::from_bytes(id_bytes),
                file_index,
                offset,
            };
            let encoded = encode_data_header(&header).expect("encode header");
            let decoded = decode_data_header(&encoded).expect("decode header");
            prop_assert_eq!(header, decoded);
        }

        #[test]
        fn transfer_offer_round_trips(
            id_bytes in any::<[u8; 16]>(),
            size in any::<u64>(),
            hash in any::<Option<[u8; 32]>>(),
            name_stem in "[a-zA-Z0-9_-]{1,32}",
        ) {
            let msg = ControlMessage::TransferOffer {
                transfer_id: TransferId::from_bytes(id_bytes),
                files: vec![FileMetadata {
                    name: format!("{name_stem}.bin"),
                    size,
                    blake3_hash: hash,
                }],
            };
            let encoded = encode_control_message(&msg, DEFAULT_MAX_CONTROL_MESSAGE_BYTES)
                .expect("encode offer");
            let decoded = decode_control_message(&encoded, DEFAULT_MAX_CONTROL_MESSAGE_BYTES)
                .expect("decode offer");
            prop_assert_eq!(msg, decoded);
        }

        #[test]
        fn arbitrary_bytes_never_panic_decoders(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
            let _ = decode_control_message(&bytes, DEFAULT_MAX_CONTROL_MESSAGE_BYTES);
            let _ = decode_data_header(&bytes);
        }
    }
}
