# Protocol Specification

> **Status:** Pairing (Phase 1), LAN discovery / authenticated transport (Phase 2), file transfer protocol (Phase 3), and clipboard sync (Phase 5) are implemented in `quicshare-core` and wired into `quicshare-cli`. Server relay/storage fallback (Phase 7) remains **draft / not yet implemented**.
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

## Control Stream (Phase 3 — Implemented)

- First bidirectional stream opened per transfer session. Messages are length-prefixed (`u32` big-endian) and CBOR-encoded (`ciborium`). Receivers validate the declared length against `max_control_message_bytes` before allocating.

### v1 Control Messages

- `Hello { version, device_id, device_name, capabilities }`
- `TransferOffer { transfer_id, files: [{ name, size, blake3_hash? }] }`
- `OfferResponse { transfer_id, accept, reason?, resume_offsets }`
- `TransferProgress { transfer_id, bytes }` (optional, rate limited)
- `TransferDone { transfer_id }` / `TransferAbort { transfer_id, reason }`
- `ClipboardUpdate { seq, origin_device_id, mime, payload }` (Phase 5 — inline text/PNG sync up to `192 KiB` default; larger items are offered as a regular `TransferOffer`)
- `Ping` / `Pong`

## Data Streams (Phase 3 — Implemented)

- One unidirectional QUIC stream per file (skipped when `resume_offset == size`).
- Stream starts with a length-prefixed CBOR `DataStreamHeader { transfer_id, file_index, offset }` (max `256` bytes), followed by raw file chunks (`256 KiB` default reusable buffer).
- Receiver streams into a deterministic partial file (`.quicshare-<16-byte BLAKE3 key>.part`), enforces exact offered byte length, calls `sync_all()`, verifies full-file BLAKE3 hash against `blake3_hash`, closes the handle, and atomically renames to the final destination (default collision policy: `Rename`).

## Resume (Phase 3 — Implemented)

- Receiver inspects any existing `.part` file matching `(peer_id, name, size, blake3_hash)` and returns `resume_offsets` inside `OfferResponse`.
- Sender seeks to each file's offset and transmits only remaining bytes.
- Receiver hashes the existing prefix `0..offset` sequentially using the reusable buffer before appending remaining chunks and verifying the full-file hash.

## Limits (Enforced by Receiver — Phase 3)

- Maximum pairing wire message size: `4096` bytes.
- Maximum paired-device store file size: `1 MiB`.
- Maximum control message payload size: `256 KiB`.
- Maximum data-stream header payload size: `256` bytes.
- Maximum files per offer: `1024`.
- Maximum filename length: `255` UTF-8 bytes.
- Maximum concurrent incoming transfers: `4`.
- Default streaming chunk size: `256 KiB`.

## Filename Safety (Phase 3 — Implemented)

Receiver never trusts sender-provided paths:

- Rejects empty/whitespace-only names, `.`, `..`, path separators (`/`, `\`), Windows forbidden characters (`: < > " | ? *`), control characters, trailing dots or spaces, names exceeding `255` bytes, and reserved Windows device names (`CON`, `PRN`, `AUX`, `NUL`, `COM0`–`COM9`, `LPT0`–`LPT9`, with or without extension).
- Rejects duplicate filenames within an offer (case-insensitive).
- Senders also strip parent directory components via `extract_safe_filename` before sending.

## Clipboard Sync (Phase 5 — Implemented)

- **Supported MIME types:** `text/plain;charset=utf-8` and `image/png`.
- **Inline limit:** Default `192 KiB` (fits inside the `256 KiB` control-frame limit). Larger clipboard contents are written to a temporary file (`clipboard-<seq>.txt` or `.png`) and offered via the standard `TransferOffer` flow.
- **Loop prevention:** Each update carries `(seq, origin_device_id)`. Receivers also track the BLAKE3 hash of the last applied content and record `(origin_device_id, seq, hash)` **before** writing to the OS clipboard so OS echo notifications never re-broadcast.
- **Controls:** Both sending and applying require `global_paused == false` (persisted in `clipboard.cbor`) and per-device `clipboard_sync == true` (persisted in `devices.cbor`).
- **Privacy:** Concealed/sensitive clipboard hints are skipped and clipboard payloads are redacted from logs and `Debug` output.

## Fallback Transport (Phase 7 — Draft)

- If UDP/QUIC is blocked on a network, fall back to a self-hosted `iroh-relay` (see [ADR 0002](adr/0002-transport-iroh.md)).
