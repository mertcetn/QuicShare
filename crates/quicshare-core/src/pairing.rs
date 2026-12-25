use std::fmt;
use std::net::SocketAddr;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use serde::{Deserialize, Serialize};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use zeroize::Zeroizing;

use crate::error::PairingError;
use crate::identity::{DeviceId, DeviceIdentity};
use crate::store::{PairedDevice, PairedDeviceStore, validate_device_name};

/// Default lifetime of a generated pairing code (2 minutes).
pub const DEFAULT_CODE_TTL: Duration = Duration::from_secs(120);

/// Default maximum number of pairing attempts before lockout.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 5;

/// Default maximum allowed byte length of any single pairing wire message.
pub const DEFAULT_MAX_MESSAGE_BYTES: usize = 4096;

/// Number of decimal digits in a pairing code.
pub const PAIRING_CODE_DIGITS: usize = 6;

const PAIRING_CODE_SPACE: u32 = 1_000_000;
const NONCE_LEN: usize = 12;
const SIGNATURE_LEN: usize = 64;
const ROLE_INITIATOR: u8 = 0x01;
const ROLE_RESPONDER: u8 = 0x02;

const SPAKE_ID_INITIATOR: &[u8] = b"quicshare-pair-v1-initiator";
const SPAKE_ID_RESPONDER: &[u8] = b"quicshare-pair-v1-responder";
const TRANSCRIPT_DOMAIN: &[u8] = b"quicshare-pairing-v1-transcript";
const KDF_CONTEXT_A_TO_B: &str = "quicshare pairing v1 a->b aead key";
const KDF_CONTEXT_B_TO_A: &str = "quicshare pairing v1 b->a aead key";
const SIG_CONTEXT: &[u8] = b"quicshare-pairing-v1-identity-proof";

/// Configuration governing pairing code lifetime, attempt limiting, and wire limits.
#[derive(Debug, Clone, Copy)]
pub struct PairingConfig {
    pub code_ttl: Duration,
    pub max_attempts: u32,
    pub max_message_bytes: usize,
}

impl Default for PairingConfig {
    fn default() -> Self {
        Self {
            code_ttl: DEFAULT_CODE_TTL,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            max_message_bytes: DEFAULT_MAX_MESSAGE_BYTES,
        }
    }
}

/// Short, single-use pairing code stored in zeroizing memory and redacted in `Debug`.
#[derive(Clone)]
pub struct PairingCode {
    digits: Zeroizing<String>,
}

impl fmt::Debug for PairingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PairingCode([REDACTED])")
    }
}

impl PairingCode {
    /// Generates a uniformly distributed 6-digit decimal pairing code using rejection sampling.
    pub fn generate() -> Result<Self, PairingError> {
        // Largest multiple of 1_000_000 fitting in u32 to eliminate modulo bias.
        const LIMIT: u32 = (u32::MAX / PAIRING_CODE_SPACE) * PAIRING_CODE_SPACE;

        let mut buf = [0u8; 4];
        loop {
            getrandom::fill(&mut buf).map_err(|_| PairingError::RandomGeneration)?;
            let candidate = u32::from_be_bytes(buf);
            if candidate < LIMIT {
                let value = candidate % PAIRING_CODE_SPACE;
                let digits = format!("{value:0width$}", width = PAIRING_CODE_DIGITS);
                return Ok(Self {
                    digits: Zeroizing::new(digits),
                });
            }
        }
    }

    /// Parses a user-entered pairing code, ignoring ASCII whitespace and `-` separators.
    pub fn parse(input: &str) -> Result<Self, PairingError> {
        let mut cleaned = Zeroizing::new(String::with_capacity(PAIRING_CODE_DIGITS));
        for ch in input.chars() {
            if ch.is_ascii_whitespace() || ch == '-' {
                continue;
            }
            if !ch.is_ascii_digit() {
                return Err(PairingError::InvalidCodeFormat);
            }
            cleaned.push(ch);
        }
        if cleaned.len() != PAIRING_CODE_DIGITS {
            return Err(PairingError::InvalidCodeFormat);
        }
        Ok(Self { digits: cleaned })
    }

    /// Returns the human-readable grouped representation (`XXX-XXX`).
    pub fn display_code(&self) -> String {
        format!("{}-{}", &self.digits[..3], &self.digits[3..])
    }

    /// Constant-time equality comparison for pairing codes.
    pub fn constant_time_eq(&self, other: &Self) -> bool {
        bool::from(self.digits.as_bytes().ct_eq(other.digits.as_bytes()))
    }

    fn as_bytes(&self) -> &[u8] {
        self.digits.as_bytes()
    }
}

/// CBOR-encoded messages exchanged during pairing.
#[derive(Debug, Serialize, Deserialize)]
pub enum PairingWireMessage {
    InitiatorHello {
        #[serde(with = "serde_bytes")]
        spake_msg: Vec<u8>,
    },
    ResponderFinish {
        #[serde(with = "serde_bytes")]
        spake_msg: Vec<u8>,
        nonce: [u8; NONCE_LEN],
        #[serde(with = "serde_bytes")]
        encrypted_identity: Vec<u8>,
    },
    InitiatorFinish {
        nonce: [u8; NONCE_LEN],
        #[serde(with = "serde_bytes")]
        encrypted_identity: Vec<u8>,
    },
}

#[derive(Serialize, Deserialize)]
struct IdentityProof {
    device_id: DeviceId,
    device_name: String,
    #[serde(with = "serde_bytes")]
    transcript_sig: Vec<u8>,
}

/// Encodes a pairing wire message to CBOR and enforces `max_bytes`.
pub fn encode_wire_message(
    msg: &PairingWireMessage,
    max_bytes: usize,
) -> Result<Vec<u8>, PairingError> {
    let mut out = Vec::new();
    ciborium::into_writer(msg, &mut out).map_err(|_| PairingError::InvalidMessage)?;
    if out.len() > max_bytes {
        return Err(PairingError::MessageTooLarge { max_bytes });
    }
    Ok(out)
}

/// Decodes a pairing wire message from CBOR, checking `max_bytes` before parsing.
pub fn decode_wire_message(
    bytes: &[u8],
    max_bytes: usize,
) -> Result<PairingWireMessage, PairingError> {
    if bytes.len() > max_bytes {
        return Err(PairingError::MessageTooLarge { max_bytes });
    }
    ciborium::from_reader(bytes).map_err(|_| PairingError::InvalidMessage)
}

/// In-flight state for a single Side A pairing attempt.
pub struct PendingOfferAttempt {
    spake: Spake2<Ed25519Group>,
    spake_msg_a: Vec<u8>,
}

/// Side A pairing offer (displays a short, single-use code with expiry and attempt limits).
pub struct PairingOffer {
    code: Option<PairingCode>,
    local_name: String,
    config: PairingConfig,
    created_at: Instant,
    attempts: u32,
    used: bool,
}

impl fmt::Debug for PairingOffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingOffer")
            .field("local_name", &self.local_name)
            .field("attempts", &self.attempts)
            .field("max_attempts", &self.config.max_attempts)
            .field("used", &self.used)
            .field("has_code", &self.code.is_some())
            .finish()
    }
}

impl PairingOffer {
    /// Creates a new pairing offer using `Instant::now()` as creation time.
    pub fn new(local_name: impl AsRef<str>, config: PairingConfig) -> Result<Self, PairingError> {
        Self::new_at(local_name, config, Instant::now())
    }

    /// Creates a new pairing offer with an explicit creation timestamp (useful for tests).
    pub fn new_at(
        local_name: impl AsRef<str>,
        config: PairingConfig,
        now: Instant,
    ) -> Result<Self, PairingError> {
        let local_name = validate_device_name(local_name.as_ref())?;
        let code = PairingCode::generate()?;
        Ok(Self {
            code: Some(code),
            local_name,
            config,
            created_at: now,
            attempts: 0,
            used: false,
        })
    }

    /// Returns the grouped code (`XXX-XXX`) if the offer is still active.
    pub fn display_code(&self) -> Result<String, PairingError> {
        self.display_code_at(Instant::now())
    }

    /// Returns the grouped code (`XXX-XXX`) if still active at `now`.
    pub fn display_code_at(&self, now: Instant) -> Result<String, PairingError> {
        if self.used {
            return Err(PairingError::CodeAlreadyUsed);
        }
        if self.is_expired_at(now) {
            return Err(PairingError::CodeExpired);
        }
        if self.attempts >= self.config.max_attempts {
            return Err(PairingError::TooManyAttempts {
                max_attempts: self.config.max_attempts,
            });
        }
        self.code
            .as_ref()
            .map(PairingCode::display_code)
            .ok_or(PairingError::CodeAlreadyUsed)
    }

    pub fn attempts_used(&self) -> u32 {
        self.attempts
    }

    pub fn attempts_remaining(&self) -> u32 {
        self.config.max_attempts.saturating_sub(self.attempts)
    }

    pub fn is_used(&self) -> bool {
        self.used
    }

    pub fn is_expired_at(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.created_at) >= self.config.code_ttl
    }

    pub fn remaining_ttl_at(&self, now: Instant) -> Duration {
        self.config
            .code_ttl
            .saturating_sub(now.saturating_duration_since(self.created_at))
    }

    /// Starts one SPAKE2 attempt as Side A and returns `(state, InitiatorHello bytes)`.
    pub fn begin_attempt(&mut self) -> Result<(PendingOfferAttempt, Vec<u8>), PairingError> {
        self.begin_attempt_at(Instant::now())
    }

    /// Starts one SPAKE2 attempt as Side A at timestamp `now`.
    pub fn begin_attempt_at(
        &mut self,
        now: Instant,
    ) -> Result<(PendingOfferAttempt, Vec<u8>), PairingError> {
        if self.used {
            self.code = None;
            return Err(PairingError::CodeAlreadyUsed);
        }
        if self.is_expired_at(now) {
            self.code = None;
            return Err(PairingError::CodeExpired);
        }
        if self.attempts >= self.config.max_attempts {
            self.code = None;
            return Err(PairingError::TooManyAttempts {
                max_attempts: self.config.max_attempts,
            });
        }

        let Some(code_ref) = self.code.as_ref() else {
            return Err(PairingError::TooManyAttempts {
                max_attempts: self.config.max_attempts,
            });
        };

        let (spake, spake_msg_a) = Spake2::<Ed25519Group>::start_a(
            &Password::new(code_ref.as_bytes()),
            &Identity::new(SPAKE_ID_INITIATOR),
            &Identity::new(SPAKE_ID_RESPONDER),
        );

        self.attempts += 1;
        // Clear the code from memory as soon as the final allowed attempt begins.
        if self.attempts >= self.config.max_attempts {
            self.code = None;
        }

        let wire = encode_wire_message(
            &PairingWireMessage::InitiatorHello {
                spake_msg: spake_msg_a.clone(),
            },
            self.config.max_message_bytes,
        )?;
        Ok((PendingOfferAttempt { spake, spake_msg_a }, wire))
    }

    /// Completes Side A verification of Side B's `ResponderFinish`, stores Side B,
    /// invalidates the pairing code, and returns `(paired_device, InitiatorFinish bytes)`.
    pub fn complete_attempt(
        &mut self,
        attempt: PendingOfferAttempt,
        responder_wire: &[u8],
        identity: &DeviceIdentity,
        store: &impl PairedDeviceStore,
    ) -> Result<(PairedDevice, Vec<u8>), PairingError> {
        self.complete_attempt_at(attempt, responder_wire, identity, store, Instant::now())
    }

    /// Completes Side A verification at timestamp `now`.
    pub fn complete_attempt_at(
        &mut self,
        attempt: PendingOfferAttempt,
        responder_wire: &[u8],
        identity: &DeviceIdentity,
        store: &impl PairedDeviceStore,
        now: Instant,
    ) -> Result<(PairedDevice, Vec<u8>), PairingError> {
        if self.used {
            self.code = None;
            return Err(PairingError::CodeAlreadyUsed);
        }
        if self.is_expired_at(now) {
            self.code = None;
            return Err(PairingError::CodeExpired);
        }

        let (spake_msg_b, nonce_b, encrypted_b) =
            match decode_wire_message(responder_wire, self.config.max_message_bytes)? {
                PairingWireMessage::ResponderFinish {
                    spake_msg,
                    nonce,
                    encrypted_identity,
                } => (spake_msg, nonce, encrypted_identity),
                _ => return Err(PairingError::InvalidMessage),
            };

        let shared_key = Zeroizing::new(
            attempt
                .spake
                .finish(&spake_msg_b)
                .map_err(|_| PairingError::AuthenticationFailed)?,
        );
        let transcript = compute_transcript(&attempt.spake_msg_a, &spake_msg_b);
        let (key_a_to_b, key_b_to_a) = derive_directional_keys(shared_key.as_slice(), &transcript);

        let peer_proof = decrypt_identity_proof(&key_b_to_a, &nonce_b, &encrypted_b, &transcript)?;
        let peer_name = validate_device_name(&peer_proof.device_name)?;
        if peer_proof.device_id == identity.device_id() {
            return Err(PairingError::SelfPairing);
        }
        verify_identity_proof(
            ROLE_RESPONDER,
            &attempt.spake_msg_a,
            &spake_msg_b,
            &peer_proof,
            &peer_name,
        )?;

        let (nonce_a, encrypted_a) = encrypt_identity_proof(
            &key_a_to_b,
            ROLE_INITIATOR,
            &attempt.spake_msg_a,
            &spake_msg_b,
            identity,
            &self.local_name,
            &transcript,
        )?;

        let paired = PairedDevice::new(peer_proof.device_id, peer_name, unix_timestamp_now())?;
        store.add(paired.clone())?;

        // Single-use code: permanently mark used and clear secret material.
        self.used = true;
        self.code = None;

        tracing::info!(peer = %paired.device_id.short_id(), "pairing offer completed");

        let wire = encode_wire_message(
            &PairingWireMessage::InitiatorFinish {
                nonce: nonce_a,
                encrypted_identity: encrypted_a,
            },
            self.config.max_message_bytes,
        )?;
        Ok((paired, wire))
    }
}

/// In-flight state for Side B waiting for Side A's final confirmation message.
pub struct PendingJoiner {
    key_a_to_b: Zeroizing<[u8; 32]>,
    transcript: [u8; 32],
    spake_msg_a: Vec<u8>,
    spake_msg_b: Vec<u8>,
    local_device_id: DeviceId,
    max_message_bytes: usize,
}

impl PendingJoiner {
    /// Verifies Side A's `InitiatorFinish` and persists Side A into `store`.
    pub fn finish(
        self,
        initiator_finish_wire: &[u8],
        store: &impl PairedDeviceStore,
    ) -> Result<PairedDevice, PairingError> {
        let (nonce_a, encrypted_a) =
            match decode_wire_message(initiator_finish_wire, self.max_message_bytes)? {
                PairingWireMessage::InitiatorFinish {
                    nonce,
                    encrypted_identity,
                } => (nonce, encrypted_identity),
                _ => return Err(PairingError::InvalidMessage),
            };

        let peer_proof =
            decrypt_identity_proof(&self.key_a_to_b, &nonce_a, &encrypted_a, &self.transcript)?;
        let peer_name = validate_device_name(&peer_proof.device_name)?;
        if peer_proof.device_id == self.local_device_id {
            return Err(PairingError::SelfPairing);
        }
        verify_identity_proof(
            ROLE_INITIATOR,
            &self.spake_msg_a,
            &self.spake_msg_b,
            &peer_proof,
            &peer_name,
        )?;

        let paired = PairedDevice::new(peer_proof.device_id, peer_name, unix_timestamp_now())?;
        store.add(paired.clone())?;
        tracing::info!(peer = %paired.device_id.short_id(), "pairing join completed");
        Ok(paired)
    }
}

/// Side B pairing joiner (accepts user-entered code and runs SPAKE2 responder role).
pub struct PairingJoiner;

impl PairingJoiner {
    /// Processes Side A's `InitiatorHello` and returns `(pending_state, ResponderFinish bytes)`.
    pub fn start(
        code: PairingCode,
        local_name: impl AsRef<str>,
        config: PairingConfig,
        identity: &DeviceIdentity,
        initiator_hello_wire: &[u8],
    ) -> Result<(PendingJoiner, Vec<u8>), PairingError> {
        let local_name = validate_device_name(local_name.as_ref())?;
        let spake_msg_a = match decode_wire_message(initiator_hello_wire, config.max_message_bytes)?
        {
            PairingWireMessage::InitiatorHello { spake_msg } => spake_msg,
            _ => return Err(PairingError::InvalidMessage),
        };

        let (spake, spake_msg_b) = Spake2::<Ed25519Group>::start_b(
            &Password::new(code.as_bytes()),
            &Identity::new(SPAKE_ID_INITIATOR),
            &Identity::new(SPAKE_ID_RESPONDER),
        );
        drop(code);

        let shared_key = Zeroizing::new(
            spake
                .finish(&spake_msg_a)
                .map_err(|_| PairingError::AuthenticationFailed)?,
        );
        let transcript = compute_transcript(&spake_msg_a, &spake_msg_b);
        let (key_a_to_b, key_b_to_a) = derive_directional_keys(shared_key.as_slice(), &transcript);

        let (nonce_b, encrypted_b) = encrypt_identity_proof(
            &key_b_to_a,
            ROLE_RESPONDER,
            &spake_msg_a,
            &spake_msg_b,
            identity,
            &local_name,
            &transcript,
        )?;

        let wire = encode_wire_message(
            &PairingWireMessage::ResponderFinish {
                spake_msg: spake_msg_b.clone(),
                nonce: nonce_b,
                encrypted_identity: encrypted_b,
            },
            config.max_message_bytes,
        )?;

        Ok((
            PendingJoiner {
                key_a_to_b,
                transcript,
                spake_msg_a,
                spake_msg_b,
                local_device_id: identity.device_id(),
                max_message_bytes: config.max_message_bytes,
            },
            wire,
        ))
    }
}

/// Runs a complete pairing handshake between an active `PairingOffer` (Side A)
/// and a joiner (Side B) over an in-process byte-message channel.
pub fn pair_in_process(
    offer: &mut PairingOffer,
    identity_a: &DeviceIdentity,
    store_a: &impl PairedDeviceStore,
    entered_code: PairingCode,
    name_b: impl AsRef<str>,
    identity_b: &DeviceIdentity,
    store_b: &impl PairedDeviceStore,
) -> Result<(PairedDevice, PairedDevice), PairingError> {
    pair_in_process_at(
        offer,
        identity_a,
        store_a,
        entered_code,
        name_b,
        identity_b,
        store_b,
        Instant::now(),
    )
}

/// Runs an in-process pairing handshake at an explicit timestamp `now`.
#[allow(clippy::too_many_arguments)]
pub fn pair_in_process_at(
    offer: &mut PairingOffer,
    identity_a: &DeviceIdentity,
    store_a: &impl PairedDeviceStore,
    entered_code: PairingCode,
    name_b: impl AsRef<str>,
    identity_b: &DeviceIdentity,
    store_b: &impl PairedDeviceStore,
    now: Instant,
) -> Result<(PairedDevice, PairedDevice), PairingError> {
    let (a_to_b_tx, a_to_b_rx) = mpsc::channel::<Vec<u8>>();
    let (b_to_a_tx, b_to_a_rx) = mpsc::channel::<Vec<u8>>();

    let config = offer.config;
    let (pending_a, hello_wire) = offer.begin_attempt_at(now)?;
    a_to_b_tx
        .send(hello_wire)
        .map_err(|_| PairingError::ChannelClosed)?;

    let received_hello = a_to_b_rx.recv().map_err(|_| PairingError::ChannelClosed)?;
    let (pending_b, responder_wire) =
        PairingJoiner::start(entered_code, name_b, config, identity_b, &received_hello)?;
    b_to_a_tx
        .send(responder_wire)
        .map_err(|_| PairingError::ChannelClosed)?;

    let received_responder = b_to_a_rx.recv().map_err(|_| PairingError::ChannelClosed)?;
    let (paired_b_on_a, finish_wire) =
        offer.complete_attempt_at(pending_a, &received_responder, identity_a, store_a, now)?;
    a_to_b_tx
        .send(finish_wire)
        .map_err(|_| PairingError::ChannelClosed)?;

    let received_finish = a_to_b_rx.recv().map_err(|_| PairingError::ChannelClosed)?;
    let paired_a_on_b = pending_b.finish(&received_finish, store_b)?;

    Ok((paired_b_on_a, paired_a_on_b))
}

fn compute_transcript(msg_a: &[u8], msg_b: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(TRANSCRIPT_DOMAIN);
    hasher.update(&(msg_a.len() as u32).to_be_bytes());
    hasher.update(msg_a);
    hasher.update(&(msg_b.len() as u32).to_be_bytes());
    hasher.update(msg_b);
    *hasher.finalize().as_bytes()
}

fn derive_directional_keys(
    shared_key: &[u8],
    transcript: &[u8; 32],
) -> (Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>) {
    let mut ikm = Zeroizing::new(Vec::with_capacity(shared_key.len() + transcript.len()));
    ikm.extend_from_slice(shared_key);
    ikm.extend_from_slice(transcript);
    let key_a_to_b = Zeroizing::new(blake3::derive_key(KDF_CONTEXT_A_TO_B, &ikm));
    let key_b_to_a = Zeroizing::new(blake3::derive_key(KDF_CONTEXT_B_TO_A, &ikm));
    (key_a_to_b, key_b_to_a)
}

fn build_signature_input(
    role: u8,
    msg_a: &[u8],
    msg_b: &[u8],
    device_id: &DeviceId,
    device_name: &str,
) -> Vec<u8> {
    let name_bytes = device_name.as_bytes();
    let mut buf = Vec::with_capacity(
        SIG_CONTEXT.len() + 1 + 4 + msg_a.len() + 4 + msg_b.len() + 32 + 4 + name_bytes.len(),
    );
    buf.extend_from_slice(SIG_CONTEXT);
    buf.push(role);
    buf.extend_from_slice(&(msg_a.len() as u32).to_be_bytes());
    buf.extend_from_slice(msg_a);
    buf.extend_from_slice(&(msg_b.len() as u32).to_be_bytes());
    buf.extend_from_slice(msg_b);
    buf.extend_from_slice(device_id.as_bytes());
    buf.extend_from_slice(&(name_bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(name_bytes);
    buf
}

fn encrypt_identity_proof(
    key: &[u8; 32],
    role: u8,
    msg_a: &[u8],
    msg_b: &[u8],
    identity: &DeviceIdentity,
    device_name: &str,
    transcript: &[u8; 32],
) -> Result<([u8; NONCE_LEN], Vec<u8>), PairingError> {
    let device_id = identity.device_id();
    let sig_input = build_signature_input(role, msg_a, msg_b, &device_id, device_name);
    let sig = identity.sign(&sig_input);
    let proof = IdentityProof {
        device_id,
        device_name: device_name.to_owned(),
        transcript_sig: sig.to_vec(),
    };

    let mut plaintext = Zeroizing::new(Vec::new());
    ciborium::into_writer(&proof, &mut *plaintext).map_err(|_| PairingError::InvalidMessage)?;

    let mut nonce_bytes = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce_bytes).map_err(|_| PairingError::RandomGeneration)?;
    let cipher =
        ChaCha20Poly1305::new_from_slice(key).map_err(|_| PairingError::AuthenticationFailed)?;
    let ciphertext = cipher
        .encrypt(
            &Nonce::from(nonce_bytes),
            Payload {
                msg: plaintext.as_slice(),
                aad: transcript,
            },
        )
        .map_err(|_| PairingError::AuthenticationFailed)?;
    Ok((nonce_bytes, ciphertext))
}

fn decrypt_identity_proof(
    key: &[u8; 32],
    nonce: &[u8; NONCE_LEN],
    ciphertext: &[u8],
    transcript: &[u8; 32],
) -> Result<IdentityProof, PairingError> {
    let cipher =
        ChaCha20Poly1305::new_from_slice(key).map_err(|_| PairingError::AuthenticationFailed)?;
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                &Nonce::from(*nonce),
                Payload {
                    msg: ciphertext,
                    aad: transcript,
                },
            )
            .map_err(|_| PairingError::AuthenticationFailed)?,
    );
    ciborium::from_reader(plaintext.as_slice()).map_err(|_| PairingError::InvalidMessage)
}

fn verify_identity_proof(
    expected_role: u8,
    msg_a: &[u8],
    msg_b: &[u8],
    proof: &IdentityProof,
    validated_name: &str,
) -> Result<(), PairingError> {
    let sig: [u8; SIGNATURE_LEN] = proof
        .transcript_sig
        .as_slice()
        .try_into()
        .map_err(|_| PairingError::AuthenticationFailed)?;
    let sig_input = build_signature_input(
        expected_role,
        msg_a,
        msg_b,
        &proof.device_id,
        validated_name,
    );
    DeviceIdentity::verify_strict(&proof.device_id, &sig_input, &sig)
        .map_err(|_| PairingError::AuthenticationFailed)
}

fn unix_timestamp_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

const PAIRING_IO_TIMEOUT: Duration = Duration::from_secs(10);

async fn write_pairing_frame(
    stream: &mut TcpStream,
    payload: &[u8],
    max_bytes: usize,
) -> Result<(), PairingError> {
    if payload.len() > max_bytes {
        return Err(PairingError::MessageTooLarge { max_bytes });
    }
    let len =
        u32::try_from(payload.len()).map_err(|_| PairingError::MessageTooLarge { max_bytes })?;
    tokio::time::timeout(PAIRING_IO_TIMEOUT, async {
        stream
            .write_all(&len.to_be_bytes())
            .await
            .map_err(|_| PairingError::ChannelClosed)?;
        stream
            .write_all(payload)
            .await
            .map_err(|_| PairingError::ChannelClosed)?;
        stream
            .flush()
            .await
            .map_err(|_| PairingError::ChannelClosed)
    })
    .await
    .map_err(|_| PairingError::ChannelClosed)?
}

async fn read_pairing_frame(
    stream: &mut TcpStream,
    max_bytes: usize,
) -> Result<Vec<u8>, PairingError> {
    tokio::time::timeout(PAIRING_IO_TIMEOUT, async {
        let mut len_buf = [0u8; 4];
        stream
            .read_exact(&mut len_buf)
            .await
            .map_err(|_| PairingError::ChannelClosed)?;
        let declared_len = u32::from_be_bytes(len_buf) as usize;
        if declared_len == 0 {
            return Err(PairingError::InvalidMessage);
        }
        if declared_len > max_bytes {
            return Err(PairingError::MessageTooLarge { max_bytes });
        }
        let mut buf = vec![0u8; declared_len];
        stream
            .read_exact(&mut buf)
            .await
            .map_err(|_| PairingError::ChannelClosed)?;
        Ok(buf)
    })
    .await
    .map_err(|_| PairingError::ChannelClosed)?
}

/// Temporary TCP listener hosting a single-use `PairingOffer` outside the paired-only QUIC endpoint.
pub struct PairingOfferServer {
    listener: TcpListener,
    offer: PairingOffer,
}

impl PairingOfferServer {
    /// Binds a temporary pairing listener and generates a fresh short pairing code.
    pub async fn bind(
        bind_addr: SocketAddr,
        local_name: impl AsRef<str>,
        config: PairingConfig,
    ) -> Result<Self, PairingError> {
        let offer = PairingOffer::new(local_name, config)?;
        let listener = TcpListener::bind(bind_addr)
            .await
            .map_err(|_| PairingError::ChannelClosed)?;
        Ok(Self { listener, offer })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, PairingError> {
        self.listener
            .local_addr()
            .map_err(|_| PairingError::ChannelClosed)
    }

    pub fn display_code(&self) -> Result<String, PairingError> {
        self.offer.display_code()
    }

    /// Accepts incoming pairing attempts until one succeeds, the code expires,
    /// or the maximum attempt limit is exhausted.
    pub async fn accept_until_paired(
        mut self,
        identity: &DeviceIdentity,
        store: &impl PairedDeviceStore,
    ) -> Result<PairedDevice, PairingError> {
        let max_bytes = self.offer.config.max_message_bytes;
        let max_attempts = self.offer.config.max_attempts;

        loop {
            let remaining = self.offer.remaining_ttl_at(Instant::now());
            if remaining.is_zero() {
                return Err(PairingError::CodeExpired);
            }

            let accept_res = tokio::time::timeout(remaining, self.listener.accept()).await;
            let (mut stream, peer_addr) = match accept_res {
                Ok(Ok(pair)) => pair,
                Ok(Err(_)) => return Err(PairingError::ChannelClosed),
                Err(_) => return Err(PairingError::CodeExpired),
            };

            let (pending, hello_wire) = self.offer.begin_attempt()?;
            if write_pairing_frame(&mut stream, &hello_wire, max_bytes)
                .await
                .is_err()
            {
                if self.offer.attempts_remaining() == 0 {
                    return Err(PairingError::TooManyAttempts { max_attempts });
                }
                continue;
            }

            let resp_wire = match read_pairing_frame(&mut stream, max_bytes).await {
                Ok(buf) => buf,
                Err(_) => {
                    if self.offer.attempts_remaining() == 0 {
                        return Err(PairingError::TooManyAttempts { max_attempts });
                    }
                    continue;
                }
            };

            match self
                .offer
                .complete_attempt(pending, &resp_wire, identity, store)
            {
                Ok((paired, finish_wire)) => {
                    write_pairing_frame(&mut stream, &finish_wire, max_bytes).await?;
                    return Ok(paired);
                }
                Err(PairingError::AuthenticationFailed)
                | Err(PairingError::InvalidMessage)
                | Err(PairingError::MessageTooLarge { .. }) => {
                    tracing::warn!(
                        %peer_addr,
                        remaining = self.offer.attempts_remaining(),
                        "rejected failed pairing attempt"
                    );
                    if self.offer.attempts_remaining() == 0 {
                        return Err(PairingError::TooManyAttempts { max_attempts });
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }
}

/// Joins a remote `PairingOfferServer` over TCP using the user-entered pairing code.
pub async fn join_over_tcp(
    addr: SocketAddr,
    code: PairingCode,
    local_name: impl AsRef<str>,
    config: PairingConfig,
    identity: &DeviceIdentity,
    store: &impl PairedDeviceStore,
) -> Result<PairedDevice, PairingError> {
    let mut stream = tokio::time::timeout(PAIRING_IO_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| PairingError::ChannelClosed)?
        .map_err(|_| PairingError::ChannelClosed)?;

    let max_bytes = config.max_message_bytes;
    let hello_wire = read_pairing_frame(&mut stream, max_bytes).await?;
    let (pending, resp_wire) =
        PairingJoiner::start(code, local_name, config, identity, &hello_wire)?;
    write_pairing_frame(&mut stream, &resp_wire, max_bytes).await?;

    let finish_wire = read_pairing_frame(&mut stream, max_bytes).await?;
    pending.finish(&finish_wire, store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryPairedDeviceStore;

    #[test]
    fn pairing_code_format_parse_and_redaction() {
        let code = PairingCode::generate().expect("generate code");
        let grouped = code.display_code();
        assert_eq!(grouped.len(), 7);
        assert_eq!(&grouped[3..4], "-");

        let parsed = PairingCode::parse(&format!("  {grouped} ")).expect("parse");
        assert!(code.constant_time_eq(&parsed));

        let debug = format!("{code:?}");
        assert!(debug.contains("REDACTED"));
        assert!(!debug.contains(&grouped));
        assert!(!debug.contains(&grouped.replace('-', "")));

        assert!(PairingCode::parse("12345").is_err());
        assert!(PairingCode::parse("12345a").is_err());
        assert!(PairingCode::parse("1234567").is_err());
    }

    #[test]
    fn wire_message_size_limit_enforced_before_decode() {
        let huge = vec![0u8; DEFAULT_MAX_MESSAGE_BYTES + 1];
        assert!(matches!(
            decode_wire_message(&huge, DEFAULT_MAX_MESSAGE_BYTES),
            Err(PairingError::MessageTooLarge { .. })
        ));
    }

    #[tokio::test]
    async fn tcp_pairing_retries_after_wrong_code_and_pairs() {
        let id_a = DeviceIdentity::generate().expect("id a");
        let id_b = DeviceIdentity::generate().expect("id b");
        let store_a = MemoryPairedDeviceStore::new();
        let store_b = MemoryPairedDeviceStore::new();
        let config = PairingConfig::default();

        let bind_addr: SocketAddr = "127.0.0.1:0".parse().expect("addr");
        let server = PairingOfferServer::bind(bind_addr, "Alice", config)
            .await
            .expect("bind");
        let server_addr = server.local_addr().expect("local addr");
        let code_str = server.display_code().expect("code");
        let correct = PairingCode::parse(&code_str).expect("parse correct");
        let wrong_num = (code_str.replace('-', "").parse::<u32>().expect("num") + 1) % 1_000_000;
        let wrong = PairingCode::parse(&format!("{wrong_num:06}")).expect("parse wrong");

        let server_task =
            tokio::spawn(async move { server.accept_until_paired(&id_a, &store_a).await });

        let err = join_over_tcp(server_addr, wrong, "Bob", config, &id_b, &store_b)
            .await
            .expect_err("wrong code must fail");
        assert!(matches!(
            err,
            PairingError::AuthenticationFailed | PairingError::ChannelClosed
        ));

        let paired_a = join_over_tcp(server_addr, correct, "Bob", config, &id_b, &store_b)
            .await
            .expect("correct code should pair");
        let paired_b = server_task
            .await
            .expect("join server")
            .expect("server paired");

        assert_eq!(paired_a.device_name, "Alice");
        assert_eq!(paired_b.device_name, "Bob");
        assert!(store_b.contains(&paired_a.device_id).expect("contains a"));
    }
}
