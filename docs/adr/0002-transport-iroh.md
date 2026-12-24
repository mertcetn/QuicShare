# 0002 — Choose `iroh` as the Transport Foundation

- **Status:** Accepted
- **Date:** 2026-12-24
- **Roadmap Reference:** Decision point D1 in [PROJECT.md](../PROJECT.md)

## Context

QuicShare needs encrypted, peer-to-peer QUIC connections across LAN and different networks, including NAT hole punching, a self-hosted encrypted relay fallback when UDP is blocked, and smooth network roaming on Android (Wi-Fi to cellular). Building directly on `quinn` gives full low-level control but requires implementing NAT traversal, a custom relay protocol, and connection-migration handling from scratch.

`iroh` (`1.x`) is built on QUIC with Ed25519 peer identities, NAT traversal, hole punching, roaming support, and an open-source self-hostable relay server (`iroh-relay`), dual-licensed under `MIT OR Apache-2.0` (compatible with `GPL-3.0-only`).

## Decision

Adopt **`iroh`** (`1.x`) as QuicShare's QUIC/P2P transport layer (to be integrated starting in Phase 2), subject to three strict guardrails:

1. **No third-party public defaults:** Disable public n0 relay servers and public DNS/Pkarr discovery by default. Use `RelayMode::Disabled` for LAN-only operation (with mDNS), and `RelayMode::Custom(...)` only when the user explicitly configures a self-hosted `iroh-relay`.
2. **Strict application-level allowlist:** `iroh` authenticates a peer's public key cryptographically, not its authorization. Outside an explicit, time-bounded pairing session, reject connections from any `PublicKey` not present in the local paired-device store immediately upon accept.
3. **Layer decoupling:** Keep pairing cryptography (SPAKE2), CBOR protocol framing, file/clipboard logic, and end-to-end blob encryption decoupled from `iroh` so transport remains isolated.

## Consequences

- Substantially reduces custom networking complexity for Phase 7 (relay/hole punching) and Phase 8 (Android roaming).
- Device identity (`DeviceId` = Ed25519 public key) aligns directly with `iroh`'s peer identity model.
- Larger dependency tree and binary/native library footprint compared to bare `quinn`.
- Must explicitly verify in Phase 2 tests that public relay/discovery services are disabled by default.
