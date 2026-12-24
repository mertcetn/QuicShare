# 0003 — Choose CBOR (`ciborium`) as the Wire Format

- **Status:** Accepted
- **Date:** 2026-12-24
- **Roadmap Reference:** Decision point D2 in [PROJECT.md](../PROJECT.md)

## Context

QuicShare needs a compact binary serialization format for control messages (`Hello`, `TransferOffer`, `ClipboardUpdate`, etc.), pairing handshake messages, and local structured state. File payloads stream as raw bytes on unidirectional data streams, so control-message encoding overhead has negligible impact on transfer throughput.

Because desktop (Windows/Linux/macOS), Android, and web clients will not always be updated simultaneously, schema evolution across minor versions is important. Positional formats such as `postcard` break when fields are added or reordered unless wrapped manually in versioned enums.

## Decision

Use **CBOR (RFC 8949)** via **`ciborium`** (`Apache-2.0`, compatible with `GPL-3.0-only`) for control messages, pairing wire messages, and local structured persistence.

## Consequences

- Self-describing map-based encoding supports additive optional fields (`#[serde(default)]`) for forward/backward compatibility.
- Native binary byte-string support (`serde_bytes`) avoids base64 bloat for Ed25519 keys, signatures, hashes, and image payloads.
- Standard RFC 8949 format simplifies interoperability with the planned web UI (Phase 9).
- Because CBOR is self-describing, receivers **must** enforce strict byte-length limits before deserializing any untrusted input, and all network-facing parsers will be fuzzed in Phase 11.
