# Security Baseline

> **Status:** Phase 1 identity, key-storage, paired-device store, and SPAKE2 pairing controls are implemented in `quicshare-core`. Later-phase controls (transport allowlist, file transfer hardening, clipboard privacy, server E2E, fuzzing) are planned and will expand this document into a full threat model.

## Core Requirements

- **Pairing:** Pairing codes have low entropy and use SPAKE2 (`Ed25519Group`). Codes are never sent in the clear, expire after 120 seconds by default, are single-use, and enforce a 5-attempt lockout limit before requiring a new code. (Implemented in Phase 1.)
- **Peer authentication:** After pairing, each device stores the peer's Ed25519 public key (`DeviceId`). All subsequent connections will be authenticated against pinned keys (Phase 2). No trust-on-first-use without the pairing code.
- **Secrets handling:** Constant-time comparisons (`subtle`) are used for secret equality; `zeroize` / `Zeroizing` clears key material, pairing codes, and plaintext proof buffers on drop. Custom `Debug` implementations redact `DeviceIdentity`, `PairingCode`, and `PairingOffer`. Never log secrets, keys, or clipboard contents.
- **Key storage:** `OsKeyringStore` uses the OS credential store on desktop targets (`windows-native`, `apple-native`, `linux-native`); `FileKeyStore` provides atomic writes with `0o600` permissions on Unix (and `0o700` on newly created parent directories).
- **Transfer consent:** Receivers prompt for confirmation on incoming transfers unless the user explicitly enabled auto-accept for that paired device. (Implemented in `quicshare-cli` prompt and `quicshare-desktop` UI/tray/notification approval flow via `receive_from_offer_async`.)
- **Clipboard privacy:** Respect OS "concealed/sensitive" clipboard hints (such as password managers) and skip syncing those items. Support global pause and per-device toggles. `ClipboardContent`'s `Debug` implementation redacts payloads, and logs contain only sizes, MIME types, sequence numbers, and short device IDs. (Implemented in Phase 5; see platform caveat below.)
- **End-to-end encryption for server paths:** Relay traffic (`iroh-relay`) is always end-to-end QUIC/TLS encrypted. For cloud drop-box storage (Decision D3 / [ADR 0005](adr/0005-server-storage-and-auth-model.md)), client-side E2E encryption (`QSE1` chunked `AES-256-GCM`) is **enabled by default**; the server stores only opaque client-wrapped `vault_key` blobs (password-derived and optional Passkey PRF-derived). When an owner explicitly disables E2E at setup, blobs and metadata are stored unencrypted on disk (`encrypted = false`), and anyone with server/filesystem access can read them.
- **Server auth & anti-abuse:** Owner password hashed with Argon2id; unlimited WebAuthn Passkeys (`webauthn-rs`, strict server-side challenge TTL); session/enrollment tokens are 256-bit CSPRNG values stored only as BLAKE3 hashes; `HttpOnly; SameSite=Lax` cookies (+ `Secure` on HTTPS origins); device requests authenticated with Ed25519 signatures over method, path+query, timestamp (`±60s`), single-use nonce (bounded replay cache), and BLAKE3 body hash; per-IP rate limiting (stricter on auth endpoints); strict request body limits; UUID-validated disk paths; streaming size/BLAKE3 verification before atomic commit.
- **Input hardening:** Enforce strict byte-length limits before CBOR deserialization (256 KiB control frames, 256-byte data headers, 4096-byte pairing frames), validate device names (non-empty, max 128 chars, no control characters), strictly validate filenames (reject traversal, separators, Windows reserved names, control chars, trailing dots/spaces, >255 bytes), enforce offer and concurrency limits, verify full-file BLAKE3 hashes before atomic rename, and fuzz all network-facing parsers (Phase 11).
- **Unsafe code policy:** Workspace sets `unsafe_code = "deny"`.

## Dependency Security Assessment (Phase 1)

Assessed on **2026-12-24** using crates.io, docs.rs, and RustSec advisory lookups. Every crate below is license-compatible with `GPL-3.0-only`, and no active RustSec advisories were found for these pinned versions at assessment time.

| Crate | Version | License | Notes / Material Risks & Uncertainties |
|---|---|---|---|
| `ed25519-dalek` | `3.0.0` | `BSD-3-Clause` | Default features include `fast, zeroize`. Resolves historical `RUSTSEC-2022-0093` (fixed in v2.0+). `verify_strict` used for pairing proofs. |
| `spake2` | `0.4.0` | `MIT OR Apache-2.0` | **Risk / uncertainty:** RustCrypto notes `spake2` has not undergone an independent third-party cryptographic audit. Uses older transitive `rand_core 0.6` / `curve25519-dalek` line; monitor for `spake2 0.5` stabilization and audit updates. |
| `chacha20poly1305` | `0.11.0` | `Apache-2.0 OR MIT` | Pure Rust AEAD (`zeroize` feature enabled). No active RustSec advisories for the RustCrypto crate. |
| `blake3` | `1.8.9` | `CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception` | Used for transcript hashing and directional key derivation (`derive_key`). |
| `ciborium` | `0.2.2` | `Apache-2.0` | Actively maintained replacement for unmaintained `serde_cbor` (`RUSTSEC-2021-0127`). Receiver size limits are enforced before decoding. |
| `serde` | `1.0.230` | `MIT OR Apache-2.0` | Standard serialization framework (`derive` feature). |
| `serde_bytes` | `0.11.19` | `MIT OR Apache-2.0` | Encodes keys, signatures, and ciphertext as raw CBOR byte strings. |
| `zeroize` | `1.9.2` | `Apache-2.0 OR MIT` | Memory clearing for secret keys, pairing codes, and intermediate buffers. |
| `subtle` | `2.6.1` | `BSD-3-Clause` | Constant-time equality checks for secrets. |
| `getrandom` | `0.4.4` | `MIT OR Apache-2.0` | OS CSPRNG access for key, nonce, and pairing code generation. |
| `thiserror` | `2.0.24` | `MIT OR Apache-2.0` | Typed error definitions without leaking secret values. |
| `tracing` | `0.1.45` | `MIT` | Structured logging (sizes, counts, error kinds, short device IDs only). |
| `tempfile` | `3.27.0` | `MIT OR Apache-2.0` | Atomic temp-file persistence and isolated unit/integration tests. |
| `keyring` | `3.6.3` | `MIT OR Apache-2.0` | Desktop-only target-conditional features (`windows-native`, `apple-native`, `linux-native`). **Platform notes:** see below. |
| `iroh` | `1.7.0` | `MIT OR Apache-2.0` | QUIC/P2P transport (`default-features = false`, `tls-ring-ml-kem`). Public n0 relays and DNS/Pkarr discovery disabled via `Endpoint::builder(presets::Minimal)`; paired-peer allowlist enforced in `EndpointHooks`. **Note:** pulls in `ring` (audited C/assembly crypto) transitively. |
| `mdns-sd` | `0.23.1` | `Apache-2.0 OR MIT` | Event-driven LAN mDNS discovery (`async` feature via `flume`). Only an opaque domain-separated BLAKE3 device ID hash is advertised in TXT records (no device name or raw key). |
| `tokio` | `1.55.0` | `MIT` | Async runtime (`fs`, `io-util`, `macros`, `net`, `rt-multi-thread`, `sync`, `time`). Includes fixes for `RUSTSEC-2026-0384` (fixed in `1.54.1`) and `RUSTSEC-2025-0023` (fixed in `1.44.2`). |
| `proptest` | `1.12.0` | `MIT OR Apache-2.0` | Dev-dependency only for property-based framing and parser safety tests. Not linked into production binaries. |
| `clap` | `4.6.10` | `MIT OR Apache-2.0` | CLI argument parsing (`derive`, `env`) in `quicshare-cli`. No active RustSec advisories found on 2026-12-25. |
| `tracing-subscriber` | `0.3.24` | `MIT` | CLI structured log formatting to stderr (`env-filter`). Includes fix for `RUSTSEC-2025-0055` (ANSI escape injection fixed in `0.3.20`). |
| `png` | `0.18.1` | `MIT OR Apache-2.0` | Pure Rust PNG encoder/decoder for clipboard images. Enforces `16384x16384` max dimension and `64 MiB` max decoded RGBA buffer size before allocation. |
| `arboard` | `3.7.0` | `MIT OR Apache-2.0` | Desktop-only clipboard read/write (`wayland-data-control` enabled on Linux; pure-Rust `x11rb` + `wl-clipboard-rs`). No active RustSec advisories found on 2026-12-25. |
| `clipboard-master` | `4.1.0` | `MIT` | Desktop-only event-driven clipboard change notifications. No active RustSec advisories found on 2026-12-25. |
| `windows-sys` | `0.61.2` | `MIT OR Apache-2.0` | Windows-only `Win32_System_DataExchange` feature for concealed clipboard format checks (`RegisterClipboardFormatW`, `IsClipboardFormatAvailable`). Already present transitively. |
| `tauri` | `2.13.1` | `Apache-2.0 OR MIT` | Desktop app framework (`tray-icon`, `image-png`). Assessed **2026-12-25**. Includes fix for custom-URI-scheme origin bypass (`CVE-2026-42184` / `GHSA-7gmj-67g7-phm9`, fixed in `2.10.3+`). Strict CSP (`script-src 'self'; style-src 'self'`) omits `data:`/`blob:` from `script-src` to avoid `CVE-2026-95626`. Static zero-npm frontend eliminates Node/npm supply-chain risk. |
| `tauri-build` | `2.8.1` | `Apache-2.0 OR MIT` | Build-time codegen for `quicshare-desktop`. Assessed **2026-12-25**. |
| `tauri-plugin-notification` | `2.8.1` | `Apache-2.0 OR MIT` | Native OS notifications for incoming offers, completed transfers, and pairing events. Assessed **2026-12-25**. |
| `tauri-plugin-autostart` | `2.7.0` | `Apache-2.0 OR MIT` | Optional launch-at-login registration (`--background` tray mode). Assessed **2026-12-25**. |
| `tauri-plugin-dialog` | `2.9.0` | `Apache-2.0 OR MIT` | Native OS file and download-directory pickers (`rfd`). Assessed **2026-12-25**. |
| `serde_json` | `1.x` | `MIT OR Apache-2.0` | Desktop preferences persistence (`desktop.json`, strict 64 KiB cap), server JSON API, and Tauri IPC payloads. Assessed **2026-12-25**. |
| `aes-gcm` | `0.11.1` | `Apache-2.0 OR MIT` | Pure Rust `AES-256-GCM` (`zeroize` feature) for WebCrypto-compatible `QSE1` chunked cloud blob/metadata encryption. Assessed **2026-12-26**. |
| `argon2` | `0.6.0` | `MIT OR Apache-2.0` | Pure Rust Argon2id owner password hashing (`zeroize` feature) in `quicshare-server`. Assessed **2026-12-26**. |
| `axum` | `0.8.9` | `MIT` | Async HTTP router/server in `quicshare-server` with explicit `DefaultBodyLimit` on JSON and chunk routes. Assessed **2026-12-26**. |
| `base64` | `0.23.1` | `MIT OR Apache-2.0` | URL-safe Base64 encoding/decoding for `VaultKey`, tokens, and WebAuthn credential IDs. Assessed **2026-12-26**. |
| `iroh-relay` | `1.7.0` | `MIT OR Apache-2.0` | Optional embedded relay server (`server` feature) for UDP-blocked fallback. **Note:** pulls in `aws-lc-sys` / `tokio-rustls-acme` transitively. Assessed **2026-12-26**. |
| `rusqlite` | `0.44.0` | `MIT` | SQLite metadata store (`bundled` feature via `libsqlite3-sys 0.41.0`, which bundles **SQLite `3.55.0`**, clearing `RUSTSEC-2026-0459` / `CVE-2026-119375` fixed in `3.54.0`). Assessed **2026-12-26**. |
| `webauthn-rs` | `0.6.3` | `MPL-2.0` | Passkey (WebAuthn) registration and authentication using RustCrypto backend (no OpenSSL). **License note:** `MPL-2.0` is file-level weak copyleft and compatible with `GPL-3.0-only` when used unmodified as a dependency. Assessed **2026-12-26**. |
| `tower-http` | `0.6.11` | `MIT` | HTTP middleware utilities (`limit`, `trace`) in `quicshare-server`. Assessed **2026-12-26**. |
| `tokio-util` | `0.7.20` | `MIT` | `ReaderStream` for constant-memory streaming HTTP blob downloads. Assessed **2026-12-26**. |
| `toml` | `1.2.3` | `MIT OR Apache-2.0` | Server TOML configuration file parser. Assessed **2026-12-26**. |
| `uuid` | `1.30.0` | `Apache-2.0 OR MIT` | Safe opaque upload/blob IDs validated before disk path construction. Assessed **2026-12-26**. |
| `url` | `2.5.9` | `MIT OR Apache-2.0` | Validation of `rp_origin` and `relay_url`. Assessed **2026-12-26**. |
| `uniffi` | `0.33.0` | `MPL-2.0` | Rust↔Kotlin FFI bindings in `quicshare-ffi`. **License note:** `MPL-2.0` file-level weak copyleft is compatible with `GPL-3.0-only` when used unmodified. **Unsafe note:** `crates/quicshare-ffi` sets `unsafe_code = "allow"` solely for UniFFI proc-macro scaffolding; zero hand-written `unsafe` blocks exist in `quicshare-ffi`. Assessed **2026-12-26**. |
| `net.java.dev.jna:jna` (Android AAR) | `5.15.0` | `Apache-2.0 OR LGPL-2.1` | Android JNA runtime required by UniFFI Kotlin bindings (`libjnidispatch.so`). Assessed **2026-12-26**. |
| `org.unifiedpush.android:connector` (Android) | `3.3.6` | `Apache-2.0` | Optional UnifiedPush 3.x `PushService` wake-up client (no Google Play Services / FCM). Receives only lightweight wake-up pings, never file payloads or secrets. Assessed **2026-12-26**. |

### Isolated `unsafe` Usage

- `crates/quicshare-core/src/clipboard.rs` (`os_clipboard_is_concealed`, Windows only): calls `RegisterClipboardFormatW` and `IsClipboardFormatAvailable` on static, NUL-terminated UTF-16 format names (`ExcludeClipboardContentFromMonitorProcessing`, `Clipboard Viewer Ignore`). Both pointers remain valid for the duration of the call and are not retained by the OS.
- `crates/quicshare-ffi` (`unsafe_code = "allow"` crate-level lint): permitted solely because `uniffi 0.33.0` proc-macro scaffolding expands `unsafe` FFI glue internally. No hand-written `unsafe` blocks exist in `quicshare-ffi`.

### Android Key Storage & Privacy Notes

- Device identity keys are stored in the app-private internal directory (`context.filesDir/quicshare/identity.key`) with `0o600` POSIX permissions inside Android's file-based encryption sandbox; `android:allowBackup="false"` prevents cloud backup of keys and paired-device state.
- **UnifiedPush privacy:** Optional UnifiedPush endpoints receive only a generic wake-up ping prompting the user to open Receive Mode; file names, metadata, keys, and contents are never sent through a push distributor.
- **Android clipboard restrictions:** Background clipboard reads are blocked on Android 10+; sending clipboard text requires explicit foreground user action.

### Known Clipboard Privacy Caveats

- **macOS / Linux concealed hints:** `is_concealed_format_name` classifies Windows, macOS (`org.nspasteboard.ConcealedType`, etc.), and Linux (`x-kde-passwordManagerHint`, etc.) hints, and Windows actively queries those formats via Win32. Native macOS `NSPasteboard` and Linux X11/Wayland MIME-type inspection are not yet wired into `DesktopClipboard::read()` and will be added during platform hardening/desktop app work.

### Known Key-Storage Caveats

- **Windows `FileKeyStore`:** Relies on parent user-profile directory ACLs rather than setting explicit per-file Windows DACLs. On Windows, prefer `OsKeyringStore` (Windows Credential Manager) with `FileKeyStore` only as a fallback.
- **Linux `linux-native` (`linux-keyutils`):** Avoids C/D-Bus build dependencies (`dbus-secret-service`), but Linux kernel keyrings are typically session-scoped unless a persistent keyring is configured. Wrap `OsKeyringStore` in `FallbackKeyStore` with `FileKeyStore` (`0o600`) for durable storage where needed.
- **Absence of known CVEs is not proof of safety:** Automated `cargo audit` and `cargo deny` checks are planned for Phase 11 (and may be added to CI earlier).
