# Architecture

This document tracks the implemented architecture of QuicShare and is updated whenever components are added, changed, or removed.

## Current State (Phase 8 — Android App with UniFFI & Optional UnifiedPush)

```mermaid
flowchart TD
    desktop["quicshare-desktop (Tauri 2, Phase 6)"] --> core["quicshare-core (lib)"]
    cli["quicshare-cli (bin, Phase 4)"] --> core
    server["quicshare-server (axum + SQLite + iroh-relay, Phase 7)"] --> core
    android["apps/android (Kotlin Compose + Share Sheet + UnifiedPush, Phase 8)"] --> ffi["quicshare-ffi (UniFFI 0.33.0)"]
    ffi --> core

    subgraph core_mods["quicshare-core modules"]
        error["error"]
        identity["identity (Ed25519 + KeyStore)"]
        store["store (PairedDeviceStore)"]
        pairing["pairing (SPAKE2 + BLAKE3 + ChaCha20Poly1305 + CBOR)"]
        discovery["discovery (mdns-sd, _quicshare._udp.local.)"]
        transport["transport (iroh QUIC, optional custom relay, allowlist hook)"]
        conn_mgr["conn_manager (event-driven accept/dial + backoff)"]
        protocol["protocol (CBOR framing, filename safety, limits)"]
        transfer["transfer (streaming 256 KiB chunks, BLAKE3, resume)"]
        clipboard["clipboard (abstraction, arboard/clipboard-master, png)"]
        clip_sync["clipboard_sync (loop prevention, toggles, transfer fallback)"]
        cloud_crypto["cloud_crypto (VaultKey + QSE1 chunked AES-256-GCM)"]
        server_auth["server_auth (Ed25519 HTTP request & enrollment signing)"]
        clip_sync --> clipboard
        clip_sync --> transfer
        clip_sync --> protocol
        clip_sync --> store
        transfer --> protocol
        transfer --> identity
        transfer --> error
        protocol --> identity
        protocol --> error
        conn_mgr --> discovery
        conn_mgr --> transport
        conn_mgr --> store
        transport --> identity
        transport --> store
        discovery --> identity
        discovery --> store
        pairing --> identity
        pairing --> store
        store --> identity
        identity --> error
        store --> error
        pairing --> error
        discovery --> error
        transport --> error
    end
```

### Implemented Crates & Modules

- `crates/quicshare-core`:
  - `error` — Typed `thiserror` errors (`IdentityError`, `StoreError`, `PairingError`, `DiscoveryError`, `TransportError`, `TransferError`, `CoreError`) designed not to leak secrets.
  - `identity` — Ed25519 `DeviceId` and `DeviceIdentity` (`ed25519-dalek` with `zeroize`), `KeyStore` trait, `MemoryKeyStore`, atomic `FileKeyStore` (`0o600` on Unix), desktop `OsKeyringStore` (`keyring`), and `FallbackKeyStore`.
  - `store` — `PairedDevice` metadata, device-name validation, `PairedDeviceStore` trait (including `set_clipboard_sync` and `set_auto_accept`), `MemoryPairedDeviceStore`, and atomic versioned-CBOR `FilePairedDeviceStore`.
  - `pairing` — Six-digit single-use `PairingCode` (rejection-sampled, `Zeroizing`, constant-time equality), `PairingConfig` (120s TTL, 5 max attempts, 4096-byte wire limit), CBOR wire messages (`ciborium`), `PairingOffer` (Side A), `PairingJoiner` (Side B), `pair_in_process` helper, and temporary TCP pairing channel helpers (`PairingOfferServer`, `join_over_tcp`).
  - `discovery` — Event-driven mDNS advertiser/browser (`mdns-sd`) for `_quicshare._udp.local.` advertising only an opaque BLAKE3 device ID hash (`v=1`, `id=<32-char hex>`), plus pure TXT/address validation and paired-peer hash resolution.
  - `transport` — Authenticated `iroh` QUIC endpoint (`QuicShareEndpoint`, ALPN `quicshare/1`) built from `Endpoint::builder(presets::Minimal)` (`RelayMode::Disabled` by default, or explicit self-hosted `RelayMode::Custom` when `TransportConfig::relay_url` is set; never public n0 relays), enforcing the paired-peer allowlist in `EndpointHooks` (`before_connect` and `after_handshake`). Supports `connect_with_relay` for UDP-blocked relay fallback.
  - `conn_manager` — Event-driven `ConnectionManager` connecting to discovered paired peers, tracking live connections, emitting `ConnectionEvent`s, and reconnecting on disconnect/failure with exponential backoff (`BackoffPolicy`).
  - `protocol` — Length-prefixed (`u32` big-endian) CBOR control messages and data-stream headers, `TransferId`, receiver-side offer limits, and strict cross-platform filename validation.
  - `transfer` — Constant-memory streaming file sender (`send_files`, plus trait-based `send_stream_sources` for Android `content://` URIs) and receiver (`TransferReceiver` with `receive_one`, `receive_from_offer`, and `receive_from_offer_async`) using 256 KiB buffers, per-file unidirectional QUIC streams, BLAKE3 integrity verification, partial-file resume (`.quicshare-<hash>.part`), rate-limited progress events, cooperative cancellation, concurrency limiting, and atomic rename with collision policy (`Rename`, `Overwrite`, `Reject`).
  - `clipboard` — Platform-agnostic `ClipboardBackend` and `ClipboardEventSource` traits, redacted `ClipboardContent` (`text/plain;charset=utf-8` and `image/png`), pure-Rust PNG codec with dimension guards (`png 0.18.1`), concealed-format classifier, versioned-CBOR `FileClipboardSettingsStore`, `MockClipboard`, and desktop `arboard` / `clipboard-master` implementations (with isolated Windows concealed-format check).
  - `clipboard_sync` — `ClipboardSyncEngine` enforcing global pause and per-device toggles, loop prevention (origin `DeviceId` + sequence number + BLAKE3 content hash recorded before OS write), concealed-content skipping, and automatic file-transfer fallback for payloads exceeding `max_inline_bytes` (`192 KiB` default).
  - `cloud_crypto` — Optional client-side cloud drop-box encryption (`VaultKey`, streaming chunked `QSE1` `AES-256-GCM` WebCrypto-compatible format with per-chunk nonce derivation and finality AAD, plus `encrypt_metadata`/`decrypt_metadata`).
  - `server_auth` — Canonical HTTP request and enrollment-token signing/verification using device Ed25519 keys (`HEADER_DEVICE_ID`, `HEADER_TIMESTAMP`, `HEADER_NONCE`, `HEADER_SIGNATURE`).
- `crates/quicshare-cli` — Full CLI front end and two-process integration test harness (`pair`, `devices`, `send`, `daemon` with optional `--clipboard-sync`, `clipboard`, `remove`). See [cli.md](cli.md).
- `apps/desktop` (`quicshare-desktop`) — Tauri 2 desktop application with a zero-npm static HTML/CSS/JS frontend (`frontendDist: "../frontend"`):
  - `service` — Persistent Rust background service hosting `QuicShareEndpoint`, `MdnsDiscovery`, `ConnectionManager`, `TransferReceiver`, `ClipboardSyncEngine`, `DesktopClipboardWatcher`, pending incoming-offer approval via `tokio::sync::oneshot` + OS notifications, and SPAKE2 pairing server/joiner.
  - `tray` — System tray icon (`tray-icon` + embedded PNG) with dynamic menu (open main window, toggle Drop Box, accept/reject pending offers, pause clipboard sync, paired devices, quit) and left-click Drop Box toggle.
  - `windows` — Lazy webview lifecycle (`"windows": []` in `tauri.conf.json`). Both `"main"` and always-on-top `"dropbox"` webviews are created on demand with `WebviewWindowBuilder` and destroyed on close; `RunEvent::ExitRequested` prevents exit when `code.is_none()` so the background core remains active with zero webview processes.
  - `settings` — Atomic JSON preferences store (`<data_dir>/desktop.json`) for device name, download directory, and last Drop Box target.
  - `commands` — Tauri IPC commands wired to `DesktopService`, `tauri-plugin-dialog`, and `tauri-plugin-autostart`.
- `crates/quicshare-server` — Self-hosted relay and cloud drop-box server (`axum 0.8.9`, `rusqlite 0.44.0` / bundled SQLite `3.55.0`, `argon2 0.6.0`, `webauthn-rs 0.6.3`, optional embedded `iroh-relay 1.7.0`):
  - One-time owner setup with Argon2id password login, unlimited WebAuthn Passkeys (with optional PRF `wrapped_vault_key` storage), and optional client-side E2E toggle (default ON; upgradeable later).
  - One-time enrollment tokens + Ed25519 signed-request device authentication with bounded nonce replay cache.
  - Chunked resumable uploads (`POST` / `HEAD` / `PATCH` / `complete`), streaming HTTP `Range` downloads, storage quotas, expiry sweeper, and per-IP rate limiting.
  - Deployment files: `Dockerfile`, `docker-compose.yml` (with `iroh-relay` sidecar), and `deploy/relay.toml`. See [self-hosting.md](self-hosting.md).
- `crates/quicshare-ffi` — UniFFI `0.33.0` cdylib/rlib bridge exposing `QuicShareNode`, foreign `AndroidContentSource` (bounded chunked `content://` streaming), and `QuicShareEventListener` to Kotlin. Runs zero background network listeners until `start_listening()` is explicitly called.
- `apps/android` — Kotlin / Jetpack Compose Android app (`minSdk 26`, `targetSdk 35`) with Share Sheet target (`ShareActivity`), on-demand `TransferForegroundService`, Quick Settings tile (`ReceiveTileService`), optional UnifiedPush 3.x `PushService` (`QuicSharePushService`), and `build-rust.{ps1,sh}` cross-compilation scripts for `arm64-v8a` and `x86_64`. See [apps/android/README.md](../apps/android/README.md).

### Workspace Lint Policy

- `unsafe_code = "deny"` at workspace level.
- `clippy::all = "warn"` (enforced with `-D warnings` in CI).

## Planned Directories (Not Yet Implemented)

- `apps/web` — Static web UI embedded in and served by `quicshare-server` (Phase 9).

## Planned Server Deployment (Phase 7 — Not Yet Implemented)

- **Docker and `docker compose`:** `quicshare-server` will ship with a multi-stage `Dockerfile` producing a minimal runtime container image configured via environment variables or a config file, storing its SQLite metadata database and client-side-encrypted blobs under a persistent `/data` volume.
- **Relay topology:** A companion `docker-compose.yml` will run `quicshare-server` alongside the official `iroh-relay` container (or optionally embed `iroh-relay` in a single container for constrained free-tier hosts), exposing both TCP (`80`/`443`) and UDP relay/STUN ports (e.g., `3478/udp`).
- **Native binary option:** The standalone compiled binary remains supported without Docker (e.g., under `systemd`), while local Cargo builds and tests remain the primary workflow for development and CI.

## Architectural Decisions

Completed decisions are recorded in [docs/adr/](adr/README.md):
- [ADR 0001](adr/0001-license-gpl-3.0.md) — `GPL-3.0-only` license (D5)
- [ADR 0002](adr/0002-transport-iroh.md) — `iroh` transport foundation (D1)
- [ADR 0003](adr/0003-wire-format-cbor.md) — CBOR / `ciborium` wire format (D2)
- [ADR 0004](adr/0004-desktop-ui-tauri-2.md) — Tauri 2 desktop UI framework (D6)
- [ADR 0005](adr/0005-server-storage-and-auth-model.md) — Optional client-side E2E storage with single-owner Web login and Passkeys (D3)
- [ADR 0006](adr/0006-android-wakeup-optional-unifiedpush.md) — Optional UnifiedPush for Android wake-up (D4)

All v1 architectural decision points (D1–D6) are now resolved.
