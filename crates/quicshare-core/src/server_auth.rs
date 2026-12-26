use std::fmt::Write as _;

use crate::error::IdentityError;
use crate::identity::{DeviceId, DeviceIdentity};

/// HTTP header carrying the signer's 64-char hex Ed25519 `DeviceId`.
pub const HEADER_DEVICE_ID: &str = "x-quicshare-device";

/// HTTP header carrying the UNIX timestamp (seconds) of the signed request.
pub const HEADER_TIMESTAMP: &str = "x-quicshare-timestamp";

/// HTTP header carrying a single-use random 16-byte hex nonce.
pub const HEADER_NONCE: &str = "x-quicshare-nonce";

/// HTTP header carrying the 128-char hex Ed25519 signature.
pub const HEADER_SIGNATURE: &str = "x-quicshare-signature";

const SERVER_AUTH_DOMAIN: &str = "quicshare-server-auth-v1";

/// Signed headers attached to device-authenticated HTTP requests to `quicshare-server`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedRequestHeaders {
    pub device_id: String,
    pub timestamp: u64,
    pub nonce: String,
    pub signature: String,
}

/// Constructs the canonical byte payload signed for a server HTTP request.
pub fn canonical_request_bytes(
    method: &str,
    path_and_query: &str,
    timestamp: u64,
    nonce: &str,
    body_blake3_hex: &str,
) -> Vec<u8> {
    format!(
        "{SERVER_AUTH_DOMAIN}\n{}\n{path_and_query}\n{timestamp}\n{nonce}\n{}",
        method.to_ascii_uppercase(),
        body_blake3_hex.to_ascii_lowercase()
    )
    .into_bytes()
}

/// Computes the lowercase 64-char hex BLAKE3 hash of an HTTP request body.
pub fn body_blake3_hex(body: &[u8]) -> String {
    bytes_to_hex(blake3::hash(body).as_bytes())
}

/// Signs an outgoing HTTP request using the device's Ed25519 identity key.
pub fn sign_server_request(
    identity: &DeviceIdentity,
    method: &str,
    path_and_query: &str,
    timestamp: u64,
    body_blake3: &[u8; 32],
) -> Result<SignedRequestHeaders, IdentityError> {
    let mut nonce_bytes = [0u8; 16];
    getrandom::fill(&mut nonce_bytes).map_err(|_| IdentityError::RandomGeneration)?;
    let nonce = bytes_to_hex(&nonce_bytes);
    let body_hex = bytes_to_hex(body_blake3);
    let msg = canonical_request_bytes(method, path_and_query, timestamp, &nonce, &body_hex);
    let sig = identity.sign(&msg);
    Ok(SignedRequestHeaders {
        device_id: identity.device_id().to_hex(),
        timestamp,
        nonce,
        signature: bytes_to_hex(&sig),
    })
}

/// Verifies a signed device HTTP request using strict Ed25519 signature verification.
pub fn verify_server_request(
    device_id: &DeviceId,
    method: &str,
    path_and_query: &str,
    timestamp: u64,
    nonce: &str,
    body_blake3_hex: &str,
    signature_hex: &str,
) -> Result<(), IdentityError> {
    if nonce.len() < 16 || nonce.len() > 128 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(IdentityError::InvalidSignature);
    }
    let sig_bytes = decode_sig_hex(signature_hex)?;
    let msg = canonical_request_bytes(method, path_and_query, timestamp, nonce, body_blake3_hex);
    DeviceIdentity::verify_strict(device_id, &msg, &sig_bytes)
}

/// Signs a single-use device enrollment token to prove possession of the Ed25519 private key.
pub fn sign_enrollment_token(identity: &DeviceIdentity, token: &str) -> [u8; 64] {
    let msg = format!("{SERVER_AUTH_DOMAIN}:enroll:{token}");
    identity.sign(msg.as_bytes())
}

/// Verifies an enrollment-token signature against the presented `DeviceId`.
pub fn verify_enrollment_token(
    device_id: &DeviceId,
    token: &str,
    signature_hex: &str,
) -> Result<(), IdentityError> {
    let sig_bytes = decode_sig_hex(signature_hex)?;
    let msg = format!("{SERVER_AUTH_DOMAIN}:enroll:{token}");
    DeviceIdentity::verify_strict(device_id, msg.as_bytes(), &sig_bytes)
}

/// Encodes arbitrary bytes as lowercase hexadecimal.
pub fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn decode_sig_hex(hex: &str) -> Result<[u8; 64], IdentityError> {
    let trimmed = hex.trim();
    if trimmed.len() != 128 {
        return Err(IdentityError::InvalidSignature);
    }
    let mut out = [0u8; 64];
    for (i, slot) in out.iter_mut().enumerate() {
        let pair = &trimmed[i * 2..i * 2 + 2];
        *slot = u8::from_str_radix(pair, 16).map_err(|_| IdentityError::InvalidSignature)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_and_verify_request_rejects_tampering_and_wrong_key() {
        let alice = DeviceIdentity::generate().expect("alice");
        let bob = DeviceIdentity::generate().expect("bob");
        let body = b"hello server";
        let digest = *blake3::hash(body).as_bytes();
        let body_hex = bytes_to_hex(&digest);

        let headers = sign_server_request(
            &alice,
            "POST",
            "/api/v1/blobs/uploads",
            1_700_000_000,
            &digest,
        )
        .expect("sign");

        verify_server_request(
            &alice.device_id(),
            "POST",
            "/api/v1/blobs/uploads",
            headers.timestamp,
            &headers.nonce,
            &body_hex,
            &headers.signature,
        )
        .expect("valid signature");

        // Wrong key.
        assert!(
            verify_server_request(
                &bob.device_id(),
                "POST",
                "/api/v1/blobs/uploads",
                headers.timestamp,
                &headers.nonce,
                &body_hex,
                &headers.signature,
            )
            .is_err()
        );

        // Tampered path.
        assert!(
            verify_server_request(
                &alice.device_id(),
                "POST",
                "/api/v1/devices",
                headers.timestamp,
                &headers.nonce,
                &body_hex,
                &headers.signature,
            )
            .is_err()
        );

        // Tampered body hash.
        assert!(
            verify_server_request(
                &alice.device_id(),
                "POST",
                "/api/v1/blobs/uploads",
                headers.timestamp,
                &headers.nonce,
                &bytes_to_hex(blake3::hash(b"tampered").as_bytes()),
                &headers.signature,
            )
            .is_err()
        );

        // Enrollment token proof.
        let tok_sig = bytes_to_hex(&sign_enrollment_token(&alice, "tok-123"));
        verify_enrollment_token(&alice.device_id(), "tok-123", &tok_sig).expect("valid enroll sig");
        assert!(verify_enrollment_token(&alice.device_id(), "tok-999", &tok_sig).is_err());
    }
}
