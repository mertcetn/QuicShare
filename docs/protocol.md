# Protocol Specification (Draft)

> **Status:** Draft — not yet implemented. Wire format and transport foundation depend on open Decisions **D1** (`quinn` vs `iroh`) and **D2** (`postcard` vs CBOR vs other) in [PROJECT.md](PROJECT.md).

## Overview

- **ALPN identifier:** `quicshare/1`
- **Authentication:** Mutual authentication using pinned device public keys. Unpaired peers are rejected at the handshake, except during the pairing flow.

## Control Stream

- First bidirectional stream opened on a connection.
- Messages are length-prefixed (`u32` big-endian) and serialized using the format chosen in Decision D2.

### Planned v1 Messages

- `Hello { version, device_id, device_name, capabilities }`
- `TransferOffer { transfer_id, files: [{ name, size, blake3_root? }] }`
- `OfferResponse { transfer_id, accept: bool, reason? }`
- `TransferProgress { transfer_id, bytes }` (optional, rate limited)
- `TransferDone { transfer_id }` / `TransferAbort { transfer_id, reason }`
- `ClipboardUpdate { seq, origin_device_id, mime, payload | blob_ref }`
- `Ping` / `Pong`

## Data Streams

- One unidirectional stream per file.
- Stream starts with a header containing `(transfer_id, file_index, offset)`, followed by raw chunks (e.g., 256 KiB).
- Receiver streams directly to a temporary file, verifies the BLAKE3 hash of the entire file upon completion, and atomically renames it.

## Resume

- Receiver reports the number of bytes already verified.
- Sender restarts streaming from that offset.

## Limits (Enforced by Receiver)

- Maximum control message size
- Maximum files per offer
- Maximum filename length
- Maximum concurrent transfers

Exact numeric defaults will be specified during Phase 3.

## Filename Safety

Receiver must never trust sender-provided paths:

- Strip directory/path components.
- Reject `..`, absolute paths, reserved Windows device names, and control characters.

## Fallback Transport

- If UDP/QUIC is blocked on a network, fall back to a TCP+TLS or WebSocket relay through the optional self-hosted server (planned for Phase 7).
