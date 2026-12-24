# Protocol Specification

> **Status:** Pairing (Phase 1) and LAN discovery / authenticated transport (Phase 2) are implemented in `quicshare-core`. Control-stream messaging and file transfer sections (Phase 3+) remain **draft / not yet implemented**.
>
> **Finalized decisions:**
> - **D1 (Transport):** `iroh` (`1.x`) — public relays/discovery disabled by default; see [ADR 0002](adr/0002-transport-iroh.md).
> - **D2 (Wire format):** CBOR (RFC 8949) via `ciborium`; see [ADR 0003](adr/0003-wire-format-cbor.md).

## Pairing Protocol (Phase 1 — Implemented)

Pairing binds two devices' Ed25519 identities over an untrusted temporary byte-message channel using a short, single-use, user-entered code.

- **Pairing code:** 6 decimal ASCII digits (displayed as `XXX-XXX`), generated via `getrandom` with rejection sampling (no modulo bias). Default TTL: **120 seconds**. Default attempt limit: **5 attempts** before lockout. Single-use: cleared and zeroized immediately upon completion, expiry, or final attempt start.
- **PAKE:** SPAKE2 over `Ed25519Group` (`spake2 0.4.0`), with domain-separated identities:
  - Initiator (Side A, displays code): `quicshare-pair-v1-initiator`
  - Responder (Side B, enters code): `quicshare-pair-v1-responder`
- **Transcript & key derivation:**
  - `transcript = BLAKE3("quicshare-pairing-v1-transcript" || len_be32(msg_a) || msg_a || len_be32(msg_b) || msg_b)`
  - `key_a_to_b = BLAKE3::derive_key("quicshare pairing v1 a->b aead key", shared_key || transcript)`
  - `key_b_to_a = BLAKE3::derive_key("quicshare pairing v1 b->a aead key", shared_key || transcript)`
- **Key confirmation & identity binding:** Each side constructs a CBOR `IdentityProof { device_id, device_name, transcript_sig }`, where `transcript_sig` is a 64-byte Ed25519 signature over `quicshare-pairing-v1-identity-proof || role_byte || len_be32(msg_a) || msg_a || len_be32(msg_b) || msg_b || device_id || len_be32(device_name) || device_name`. The proof is encrypted with ChaCha20-Poly1305 using the directional key, a fresh random 12-byte nonce, and `aad = transcript`. Receivers verify the signature using `VerifyingKey::verify_strict` and reject self-pairing (`peer_id == local_id`).
- **Wire messages (CBOR, max 4096 bytes by default enforced before decoding):**
  1. `A → B`: `InitiatorHello { spake_msg }`
  2. `B → A`: `ResponderFinish { spake_msg, nonce, encrypted_identity }`
  3. `A → B`: `InitiatorFinish { nonce, encrypted_identity }`
- **Failure behavior:** Wrong code or tampered ciphertext fails AEAD authentication with a generic `AuthenticationFailed` error and never leaks the expected code.

## LAN Discovery (Phase 2 — Implemented)

- **Service type:** `_quicshare._udp.local.`
- **Instance / host naming:** Opaque `qs-<first 16 hex chars of id hash>` (no device name exposed).
- **TXT records:**
  - `v`: `"1"` (protocol version)
  - `id`: 32 lowercase hex characters — first 16 bytes of `BLAKE3("quicshare-mdns-v1-device-id-hash" || device_id)`
- Peers filter out self-advertisements, unknown versions, malformed hashes, zero ports, and unspecified IP addresses. Discovered hashes are matched locally against the paired-device store; unpaired hashes are ignored.

## Transport (Phase 2 — Implemented)

- **ALPN identifier:** `quicshare/1`
- **Foundation:** `iroh` (`1.7.0`) built from `Endpoint::builder(presets::Minimal)` (`RelayMode::Disabled`, no public DNS/Pkarr discovery).
- **Authentication & allowlist:** Mutual Ed25519 TLS authentication. `EndpointHooks` checks the paired-device store in both `before_connect` and `after_handshake`, rejecting any unpaired peer with application error code `0x1001` (`unpaired device`) before application streams are exposed.
- **Connection management:** Event-driven accept and discovery tasks with exponential backoff reconnect (`initial = 500ms`, `max = 30s`, `multiplier = 2`).

## Control Stream (Phase 3 — Draft / Not Yet Implemented)

- First bidirectional stream opened on a connection. Messages are length-prefixed (`u32` big-endian) and CBOR-encoded (`ciborium`).

### Planned v1 Messages

- `Hello { version, device_id, device_name, capabilities }`
- `TransferOffer { transfer_id, files: [{ name, size, blake3_root? }] }`
- `OfferResponse { transfer_id, accept: bool, reason? }`
- `TransferProgress { transfer_id, bytes }` (optional, rate limited)
- `TransferDone { transfer_id }` / `TransferAbort { transfer_id, reason }`
- `ClipboardUpdate { seq, origin_device_id, mime, payload | blob_ref }`
- `Ping` / `Pong`

## Data Streams (Phase 3 — Draft / Not Yet Implemented)

- One unidirectional stream per file.
- Stream starts with a header containing `(transfer_id, file_index, offset)`, followed by raw chunks (e.g., 256 KiB).
- Receiver streams directly to a temporary file, verifies the BLAKE3 hash of the entire file upon completion, and atomically renames it.

## Resume (Phase 3 — Draft)

- Receiver reports the number of bytes already verified.
- Sender restarts streaming from that offset.

## Limits (Enforced by Receiver)

- Maximum pairing wire message size: `4096` bytes (implemented in Phase 1).
- Maximum paired-device store file size: `1 MiB` (implemented in Phase 1).
- Maximum control message size, files per offer, filename length, and concurrent transfers will be finalized in Phase 3.

## Filename Safety (Phase 3 — Draft)

Receiver must never trust sender-provided paths:

- Strip directory/path components.
- Reject `..`, absolute paths, reserved Windows device names, and control characters.

## Fallback Transport (Phase 7 — Draft)

- If UDP/QUIC is blocked on a network, fall back to a self-hosted `iroh-relay` (see [ADR 0002](adr/0002-transport-iroh.md)).
