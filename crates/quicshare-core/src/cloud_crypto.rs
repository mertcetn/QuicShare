use std::fmt;
use std::io::{Read, Write};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::error::CloudCryptoError;

/// Magic header identifying QuicShare chunked AES-256-GCM cloud blobs (`QSE1`).
pub const CLOUD_BLOB_MAGIC: &[u8; 4] = b"QSE1";

/// Format version of the `QSE1` chunked cloud blob envelope.
pub const CLOUD_BLOB_VERSION: u8 = 1;

/// Fixed byte length of the `QSE1` blob header.
pub const CLOUD_BLOB_HEADER_LEN: usize = 32;

/// Default plaintext chunk size (256 KiB).
pub const DEFAULT_CLOUD_CHUNK_SIZE: usize = 256 * 1024;

/// Maximum permitted plaintext chunk size (4 MiB) enforced before allocation on decode.
pub const MAX_CLOUD_CHUNK_SIZE: usize = 4 * 1024 * 1024;

/// AES-256-GCM authentication tag size in bytes.
pub const AES_GCM_TAG_LEN: usize = 16;

/// AES-256-GCM nonce size in bytes.
pub const AES_GCM_NONCE_LEN: usize = 12;

/// Domain separation AAD for encrypted metadata blobs.
const META_AAD: &[u8] = b"QSE1-META";

/// 256-bit client-side encryption key for optional E2E cloud drop-box storage.
///
/// The server never receives or stores this key in plaintext. Zeroized on drop.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct VaultKey([u8; 32]);

impl fmt::Debug for VaultKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("VaultKey").field(&"[REDACTED]").finish()
    }
}

impl VaultKey {
    /// Generates a fresh cryptographically random 256-bit `VaultKey`.
    pub fn generate() -> Result<Self, CloudCryptoError> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| CloudCryptoError::Random(e.to_string()))?;
        Ok(Self(bytes))
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Encodes the key as unpadded URL-safe Base64 for QR codes and manual entry.
    pub fn to_base64_url(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }

    /// Parses an unpadded URL-safe Base64 string (ignoring surrounding whitespace).
    pub fn from_base64_url(encoded: &str) -> Result<Self, CloudCryptoError> {
        let decoded = URL_SAFE_NO_PAD
            .decode(encoded.trim())
            .map_err(|_| CloudCryptoError::InvalidKey)?;
        let bytes: [u8; 32] = decoded
            .try_into()
            .map_err(|_| CloudCryptoError::InvalidKey)?;
        Ok(Self(bytes))
    }
}

fn derive_chunk_nonce(
    base_nonce: &[u8; AES_GCM_NONCE_LEN],
    chunk_idx: u64,
) -> [u8; AES_GCM_NONCE_LEN] {
    let mut nonce = *base_nonce;
    let idx_bytes = chunk_idx.to_be_bytes();
    for i in 0..8 {
        nonce[4 + i] ^= idx_bytes[i];
    }
    nonce
}

fn chunk_aad(chunk_idx: u64, is_final: bool) -> [u8; 14] {
    let mut aad = [0u8; 14];
    aad[0..4].copy_from_slice(CLOUD_BLOB_MAGIC);
    aad[4] = CLOUD_BLOB_VERSION;
    aad[5..13].copy_from_slice(&chunk_idx.to_be_bytes());
    aad[13] = u8::from(is_final);
    aad
}

/// Encrypts a stream into the WebCrypto-compatible `QSE1` chunked AES-256-GCM format.
///
/// Header (32 bytes): `QSE1` (4) | version (1) | flags (1) | chunk_size BE (4) |
/// base_nonce (12) | reserved zeros (10).
/// Each chunk frame: `ct_len: u32 BE` | ciphertext || 16-byte GCM tag.
/// Empty plaintext always emits a single final empty chunk so truncation is detected.
pub fn encrypt_blob_stream<R: Read, W: Write>(
    key: &VaultKey,
    mut reader: R,
    mut writer: W,
    chunk_size: usize,
) -> Result<u64, CloudCryptoError> {
    if chunk_size == 0 || chunk_size > MAX_CLOUD_CHUNK_SIZE {
        return Err(CloudCryptoError::InvalidChunkSize(chunk_size));
    }
    let cipher =
        Aes256Gcm::new_from_slice(key.as_bytes()).map_err(|_| CloudCryptoError::InvalidKey)?;
    let mut base_nonce = [0u8; AES_GCM_NONCE_LEN];
    getrandom::fill(&mut base_nonce).map_err(|e| CloudCryptoError::Random(e.to_string()))?;

    let mut header = [0u8; CLOUD_BLOB_HEADER_LEN];
    header[0..4].copy_from_slice(CLOUD_BLOB_MAGIC);
    header[4] = CLOUD_BLOB_VERSION;
    header[5] = 0;
    header[6..10].copy_from_slice(&(chunk_size as u32).to_be_bytes());
    header[10..22].copy_from_slice(&base_nonce);
    writer.write_all(&header)?;

    let mut buf = vec![0u8; chunk_size];
    let mut next_buf = vec![0u8; chunk_size];
    let mut cur_len = read_full_or_eof(&mut reader, &mut buf)?;
    let mut chunk_idx = 0u64;
    let mut total_plaintext = 0u64;

    loop {
        let next_len = if cur_len == 0 {
            0
        } else {
            read_full_or_eof(&mut reader, &mut next_buf)?
        };
        let is_final = next_len == 0;

        let nonce_bytes = derive_chunk_nonce(&base_nonce, chunk_idx);
        let aad = chunk_aad(chunk_idx, is_final);
        let ct = cipher
            .encrypt(
                &Nonce::from(nonce_bytes),
                Payload {
                    msg: &buf[..cur_len],
                    aad: &aad,
                },
            )
            .map_err(|_| CloudCryptoError::Encrypt)?;

        let ct_len = u32::try_from(ct.len())
            .map_err(|_| CloudCryptoError::InvalidFormat("chunk too large"))?;
        writer.write_all(&ct_len.to_be_bytes())?;
        writer.write_all(&ct)?;
        total_plaintext = total_plaintext.saturating_add(cur_len as u64);

        if is_final {
            break;
        }
        std::mem::swap(&mut buf, &mut next_buf);
        cur_len = next_len;
        chunk_idx = chunk_idx
            .checked_add(1)
            .ok_or(CloudCryptoError::InvalidFormat("chunk index overflow"))?;
    }

    writer.flush()?;
    Ok(total_plaintext)
}

/// Decrypts and authenticates a `QSE1` chunked AES-256-GCM stream using bounded memory.
pub fn decrypt_blob_stream<R: Read, W: Write>(
    key: &VaultKey,
    mut reader: R,
    mut writer: W,
) -> Result<u64, CloudCryptoError> {
    let cipher =
        Aes256Gcm::new_from_slice(key.as_bytes()).map_err(|_| CloudCryptoError::InvalidKey)?;
    let mut header = [0u8; CLOUD_BLOB_HEADER_LEN];
    reader
        .read_exact(&mut header)
        .map_err(|_| CloudCryptoError::InvalidFormat("truncated header"))?;

    if &header[0..4] != CLOUD_BLOB_MAGIC {
        return Err(CloudCryptoError::InvalidFormat("bad magic"));
    }
    if header[4] != CLOUD_BLOB_VERSION {
        return Err(CloudCryptoError::UnsupportedVersion(header[4]));
    }
    let chunk_size = u32::from_be_bytes([header[6], header[7], header[8], header[9]]) as usize;
    if chunk_size == 0 || chunk_size > MAX_CLOUD_CHUNK_SIZE {
        return Err(CloudCryptoError::InvalidChunkSize(chunk_size));
    }
    let mut base_nonce = [0u8; AES_GCM_NONCE_LEN];
    base_nonce.copy_from_slice(&header[10..22]);
    let max_ct_len = chunk_size + AES_GCM_TAG_LEN;

    let mut chunk_idx = 0u64;
    let mut total_plaintext = 0u64;
    let mut ct_buf = Vec::new();
    let mut len_buf = [0u8; 4];

    loop {
        if let Err(err) = reader.read_exact(&mut len_buf) {
            if err.kind() == std::io::ErrorKind::UnexpectedEof {
                return Err(CloudCryptoError::InvalidFormat("missing final chunk"));
            }
            return Err(CloudCryptoError::Io(err));
        }
        let ct_len = u32::from_be_bytes(len_buf) as usize;
        if ct_len < AES_GCM_TAG_LEN || ct_len > max_ct_len {
            return Err(CloudCryptoError::InvalidFormat("invalid chunk length"));
        }

        ct_buf.resize(ct_len, 0);
        reader
            .read_exact(&mut ct_buf)
            .map_err(|_| CloudCryptoError::InvalidFormat("truncated chunk"))?;

        let nonce_bytes = derive_chunk_nonce(&base_nonce, chunk_idx);
        let nonce = Nonce::from(nonce_bytes);
        let is_short = ct_len < max_ct_len;

        // First try matching expected finality (`is_final = true` if short, else try `false` then `true`
        // for exact-multiple final chunks).
        let (pt, was_final) = if is_short {
            let aad = chunk_aad(chunk_idx, true);
            let pt = cipher
                .decrypt(
                    &nonce,
                    Payload {
                        msg: &ct_buf,
                        aad: &aad,
                    },
                )
                .map_err(|_| CloudCryptoError::Decrypt)?;
            (pt, true)
        } else {
            let aad_cont = chunk_aad(chunk_idx, false);
            if let Ok(pt) = cipher.decrypt(
                &nonce,
                Payload {
                    msg: &ct_buf,
                    aad: &aad_cont,
                },
            ) {
                (pt, false)
            } else {
                let aad_fin = chunk_aad(chunk_idx, true);
                let pt = cipher
                    .decrypt(
                        &nonce,
                        Payload {
                            msg: &ct_buf,
                            aad: &aad_fin,
                        },
                    )
                    .map_err(|_| CloudCryptoError::Decrypt)?;
                (pt, true)
            }
        };

        writer.write_all(&pt)?;
        total_plaintext = total_plaintext.saturating_add(pt.len() as u64);

        if was_final {
            // Reject any trailing unauthenticated bytes after the final chunk.
            let mut probe = [0u8; 1];
            match reader.read(&mut probe) {
                Ok(0) => break,
                Ok(_) => return Err(CloudCryptoError::InvalidFormat("unexpected trailing data")),
                Err(err) => return Err(CloudCryptoError::Io(err)),
            }
        }
        chunk_idx = chunk_idx
            .checked_add(1)
            .ok_or(CloudCryptoError::InvalidFormat("chunk index overflow"))?;
    }

    writer.flush()?;
    Ok(total_plaintext)
}

/// Encrypts small metadata bytes (e.g. JSON filename/MIME) with a random 12-byte nonce + AES-256-GCM.
pub fn encrypt_metadata(key: &VaultKey, plaintext: &[u8]) -> Result<Vec<u8>, CloudCryptoError> {
    let cipher =
        Aes256Gcm::new_from_slice(key.as_bytes()).map_err(|_| CloudCryptoError::InvalidKey)?;
    let mut nonce_bytes = [0u8; AES_GCM_NONCE_LEN];
    getrandom::fill(&mut nonce_bytes).map_err(|e| CloudCryptoError::Random(e.to_string()))?;
    let ct = cipher
        .encrypt(
            &Nonce::from(nonce_bytes),
            Payload {
                msg: plaintext,
                aad: META_AAD,
            },
        )
        .map_err(|_| CloudCryptoError::Encrypt)?;
    let mut out = Vec::with_capacity(AES_GCM_NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Decrypts metadata bytes produced by `encrypt_metadata`.
pub fn decrypt_metadata(key: &VaultKey, data: &[u8]) -> Result<Vec<u8>, CloudCryptoError> {
    if data.len() < AES_GCM_NONCE_LEN + AES_GCM_TAG_LEN {
        return Err(CloudCryptoError::InvalidFormat("metadata too short"));
    }
    let cipher =
        Aes256Gcm::new_from_slice(key.as_bytes()).map_err(|_| CloudCryptoError::InvalidKey)?;
    let nonce = Nonce::try_from(&data[..AES_GCM_NONCE_LEN])
        .map_err(|_| CloudCryptoError::InvalidFormat("invalid metadata nonce"))?;
    cipher
        .decrypt(
            &nonce,
            Payload {
                msg: &data[AES_GCM_NONCE_LEN..],
                aad: META_AAD,
            },
        )
        .map_err(|_| CloudCryptoError::Decrypt)
}

fn read_full_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<usize, CloudCryptoError> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(CloudCryptoError::Io(e)),
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_key_base64_round_trip_and_redacted_debug() {
        let key = VaultKey::generate().expect("gen");
        let encoded = key.to_base64_url();
        let parsed = VaultKey::from_base64_url(&format!("  {encoded}\n")).expect("parse");
        assert_eq!(key.as_bytes(), parsed.as_bytes());
        assert_eq!(format!("{key:?}"), "VaultKey(\"[REDACTED]\")");
        assert!(VaultKey::from_base64_url("not-a-valid-key").is_err());
    }

    #[test]
    fn encrypt_decrypt_empty_small_exact_multiple_and_multi_chunk() {
        let key = VaultKey::generate().expect("gen");
        let cases = [
            vec![],
            b"secret quicshare cloud drop box payload".to_vec(),
            vec![0x42u8; 64],
            vec![0xABu8; 64 * 3 + 17],
        ];
        for plain in cases {
            let mut enc = Vec::new();
            let written = encrypt_blob_stream(&key, &plain[..], &mut enc, 64).expect("encrypt");
            assert_eq!(written, plain.len() as u64);

            if plain.len() >= 16 {
                assert!(
                    !enc.windows(plain.len()).any(|w| w == plain.as_slice()),
                    "ciphertext must not contain plaintext"
                );
            }

            let mut dec = Vec::new();
            let read = decrypt_blob_stream(&key, &enc[..], &mut dec).expect("decrypt");
            assert_eq!(read, plain.len() as u64);
            assert_eq!(dec, plain);
        }
    }

    #[test]
    fn tampered_truncated_and_wrong_key_blobs_fail() {
        let key = VaultKey::generate().expect("gen");
        let other = VaultKey::generate().expect("other");
        let plain = b"important encrypted data across multiple chunks!".to_vec();
        let mut enc = Vec::new();
        encrypt_blob_stream(&key, &plain[..], &mut enc, 16).expect("encrypt");

        // Wrong key.
        let mut out = Vec::new();
        assert!(decrypt_blob_stream(&other, &enc[..], &mut out).is_err());

        // Single bit flip in ciphertext.
        let mut tampered = enc.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        out.clear();
        assert!(decrypt_blob_stream(&key, &tampered[..], &mut out).is_err());

        // Truncated before final chunk.
        let truncated = &enc[..CLOUD_BLOB_HEADER_LEN + 4];
        out.clear();
        assert!(decrypt_blob_stream(&key, truncated, &mut out).is_err());

        // Trailing garbage byte after final chunk.
        let mut trailing = enc.clone();
        trailing.push(0x99);
        out.clear();
        assert!(decrypt_blob_stream(&key, &trailing[..], &mut out).is_err());
    }

    #[test]
    fn metadata_encrypt_decrypt_round_trip() {
        let key = VaultKey::generate().expect("gen");
        let meta = br#"{"name":"report.pdf","mime":"application/pdf"}"#;
        let enc = encrypt_metadata(&key, meta).expect("enc");
        assert!(!enc.windows(6).any(|w| w == b"report"));
        let dec = decrypt_metadata(&key, &enc).expect("dec");
        assert_eq!(dec, meta);
    }
}
