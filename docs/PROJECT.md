# QuicShare — Implementation Roadmap (for AI coding agents)

> This document is written to be followed by an AI coding agent, phase by phase.
> Read sections 0–6 fully before writing any code. Then execute section 7 in order.

---

## 0. Rules for the agent

1. **Work in phase order.** Do not start phase N+1 until every acceptance criterion of phase N passes (automated test or documented manual check).
2. **Small, reviewable commits.** One logical change per commit. Run `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test` before every commit.
3. **Verify APIs against current docs.** Crate APIs (especially `quinn`, `iroh`, `rustls`, `tauri`, `uniffi`, `btleplug`) change often. Check docs.rs for the exact version you pin. Never guess an API from memory.
4. **Stay in scope.** Implement only what the current phase lists. Put ideas for later in `docs/ideas.md`.
5. **Record decisions.** For every non-trivial choice, add a short ADR in `docs/adr/NNNN-title.md` (context, decision, consequences).
6. **Stop and ask the human** at every item listed under "Decision points" (section 9). Do not pick silently.
7. **No `unsafe`** unless unavoidable; if used, isolate it and comment why it is sound.
8. **Never log secrets or clipboard contents.** Logs may contain sizes, counts, device names, and error kinds only.
9. **Prefer streaming.** Never load a whole file into memory.
10. **Cross-platform from day one.** CI must build and test on Windows, Linux, and macOS from phase 0.

---

## 1. Product summary

**QuicShare** is an open-source, cross-platform app for fast file sharing and clipboard sync between a user's own devices.

- Platforms: Windows, Linux, macOS, Android.
- Transfer paths:
  - Same Wi-Fi/LAN: direct, peer to peer.
  - Different networks: through an optional self-hosted server (relay and/or storage).
  - Bluetooth (BLE): discovery/pairing handoff and small payloads only (late phase).
- Pairing: user enters a short code shown on the other device.
- Clipboard sync: per-device toggle; text, images, later files.
- All transfers end-to-end encrypted.
- Desktop: tray icon, drag a file onto a small drop box to send.
- Android: appears in the system share sheet.
- Performance: near-zero cost when idle; low battery use on phones.
- Self-hosted server: optional, behaves like cloud storage, has a web UI in addition to the app UI.
- Language: Rust for all core logic.

## 2. Non-goals for v1

- iOS support.
- Bluetooth Classic file transfer (BLE for discovery/small payloads only).
- Multi-user accounts, sharing with other people (only a user's own devices).
- Folder sync (this is not Syncthing).
- Cloud-hosted service operated by the project.

## 3. Repository layout

```
quicshare/
├─ Cargo.toml                  # workspace
├─ crates/
│  ├─ quicshare-core/          # identity, pairing, discovery, transport, protocol, crypto, clipboard abstraction
│  ├─ quicshare-cli/           # CLI front end (also the test harness for core)
│  ├─ quicshare-server/        # axum server: relay + storage + web UI assets
│  └─ quicshare-ffi/           # uniffi bindings for Android
├─ apps/
│  ├─ desktop/                 # Tauri 2 app (Rust backend + web frontend)
│  ├─ android/                 # Kotlin app using quicshare-ffi
│  └─ web/                     # web UI served by the server
├─ docs/
│  ├─ protocol.md
│  ├─ security.md
│  ├─ adr/
│  └─ ideas.md
└─ .github/workflows/
```

## 4. Tech stack (verify versions and APIs before use)

| Concern | Choice | Notes |
|---|---|---|
| Async runtime | `tokio` | |
| Transport | `quinn` (QUIC) + `rustls` | Evaluate `iroh` first, see Decision point D1 |
| Identity | Ed25519 keypair per device (`ed25519-dalek`) | Device ID = public key |
| Pairing | PAKE via `spake2` | Short code, never sent in the clear |
| Content encryption | `chacha20poly1305` | Needed for server-stored blobs (E2E) |
| Hashing | `blake3` | Integrity and resume |
| Serialization | `serde` + `postcard` (or CBOR) | Decision D2 |
| LAN discovery | `mdns-sd` | Service `_quicshare._udp.local.` |
| Clipboard | `arboard` + `clipboard-master` (or equivalent event source) | Event-driven, no polling when avoidable |
| Desktop app | Tauri 2 | Tray, notifications, autostart |
| Android bridge | `uniffi` | Kotlin UI, Rust core |
| Server | `axum`, `sqlx` + SQLite, filesystem blobs | |
| BLE | `btleplug` | Late phase |
| Tests | `cargo test`, `proptest`, `cargo-fuzz` for parsers | |

## 5. Protocol (draft, keep in `docs/protocol.md` and update as it evolves)

- ALPN identifier: `quicshare/1`.
- Both sides authenticate with pinned device public keys (mutual authentication). Unpaired peers are rejected at the handshake, except during the pairing flow.
- **Control stream:** first bidirectional stream. Messages are length-prefixed (u32 big-endian) and serialized with the chosen format.
- **Messages (v1):**
  - `Hello { version, device_id, device_name, capabilities }`
  - `TransferOffer { transfer_id, files: [{ name, size, blake3_root? }] }`
  - `OfferResponse { transfer_id, accept: bool, reason? }`
  - `TransferProgress { transfer_id, bytes }` (optional, rate limited)
  - `TransferDone { transfer_id }` / `TransferAbort { transfer_id, reason }`
  - `ClipboardUpdate { seq, origin_device_id, mime, payload | blob_ref }`
  - `Ping` / `Pong`
- **Data streams:** one unidirectional stream per file. Header (transfer_id, file_index, offset) then raw chunks (e.g. 256 KiB). Receiver verifies BLAKE3 of the whole file at the end.
- **Resume:** receiver reports bytes already verified; sender restarts at that offset.
- **Limits (enforce on the receiver):** max message size, max files per offer, max filename length, max concurrent transfers.
- **Filename safety:** strip path components, reject `..`, absolute paths, reserved Windows names, and control characters. Never trust sender-provided paths.
- **Fallback transport:** if UDP/QUIC is blocked, fall back to a TCP+TLS or WebSocket relay through the server (see phase 7).

## 6. Security requirements (apply to every phase)

- Pairing code is low entropy, so use PAKE and rate-limit attempts (e.g. 5 tries then lockout and new code). Codes expire (e.g. 2 minutes) and are single use.
- After pairing, each side stores the other's public key; all later connections are authenticated against it. No trust-on-first-use without the code.
- Use constant-time comparisons for secrets; `zeroize` key material and codes.
- Store the device private key in the OS keychain where available, otherwise in a file with owner-only permissions.
- Receiver always asks for confirmation for transfers from a device unless the user enabled auto-accept for that device.
- Clipboard: respect "concealed/sensitive" clipboard hints where the OS provides them (e.g. password managers) and do not sync those. Provide a global pause and per-device toggles.
- Server must not be able to read file or clipboard contents (E2E). The server only sees ciphertext, sizes, and timestamps.
- Fuzz all parsers that handle network input.

---

## 7. Phases

### Phase 0 — Workspace and CI
**Tasks**
- Create the Cargo workspace and the crates listed in section 3 (empty skeletons).
- Add GitHub Actions: fmt, clippy, test on Windows, Linux, macOS.
- Add `LICENSE` (ask human: D5), `README.md`, `docs/` skeleton.

**Acceptance**
- CI is green on all three OSes with placeholder tests.

### Phase 1 — Identity and pairing (core)
**Tasks**
- Generate and persist a device keypair; derive a device ID.
- Implement the pairing flow: device A shows a short code; device B enters it; run SPAKE2 over a temporary channel; exchange and store public keys and device names.
- Paired-device store (SQLite or a simple file) with add, list, remove.
- Attempt limits and code expiry.

**Acceptance**
- Test: two in-process peers pair with the correct code.
- Test: wrong code fails and does not leak the right code; attempts are limited.
- Test: after pairing, both stores contain each other's keys.

### Phase 2 — LAN discovery and authenticated transport
**Tasks**
- Advertise and browse via mDNS; include device ID hash (not the name in clear if avoidable) in TXT records.
- Start a QUIC endpoint; implement a custom certificate verifier that accepts only pinned device keys.
- Connection manager: connect to a paired device when discovered; reconnect with backoff.

**Acceptance**
- Two machines on the same LAN discover each other and connect.
- A device that is not paired is rejected at the handshake (test).
- Idle behavior: no busy loops; mDNS uses event-driven sockets.

### Phase 3 — File transfer protocol
**Tasks**
- Implement section 5 messages, offer/accept/reject, per-file streams, chunking, BLAKE3 verification, progress events, cancel.
- Streaming reads and writes, bounded buffers.
- Resume after interruption.
- Receive into a temp file, atomically rename after verification.

**Acceptance**
- A multi-GB file transfers with constant, small memory usage and a matching hash.
- Killing either side mid-transfer and restarting resumes from the verified offset.
- Malicious filenames and oversized offers are rejected (tests).
- LAN throughput reaches at least 80% of link speed in a local benchmark (record results in `docs/perf.md`).

### Phase 4 — CLI (also the integration test harness)
**Tasks**
- Commands: `pair`, `devices`, `send <device> <paths...>`, `daemon` (receive loop), `remove <device>`.
- End-to-end integration tests using two processes.

**Acceptance**
- Two machines can pair and exchange files using only the CLI.

### Phase 5 — Clipboard sync
**Tasks**
- Clipboard abstraction trait in core; desktop implementation with `arboard` and an event source.
- Sync text and PNG images. Enforce a size limit; larger content is offered as a transfer instead.
- Per-device toggle and global pause, persisted.
- Loop prevention: content hash + origin device ID + sequence number; ignore updates caused by our own write.
- Skip concealed/sensitive clipboard content where the OS marks it.

**Acceptance**
- Copy on A appears on B within about 1 second on LAN; no echo loops (test with 3 devices).
- Toggling off stops both sending and applying updates for that device.

### Phase 6 — Desktop app (Tauri 2)
**Tasks**
- Tray icon with menu: devices, pause clipboard sync, open window, quit.
- Main window: device list, pairing UI (show code / enter code), transfer list with progress, settings.
- Drop box: a small always-on-top window that appears on tray click (and on drag start where the OS allows); dropping files sends to the chosen device. Note: dropping directly on the tray icon works on macOS but is unreliable on Windows/Linux, so use the drop window.
- Notifications for incoming offers; accept/reject actions.
- Autostart option.
- Idle efficiency: the core runs as a lightweight background service; the web view is created only when the window is open.

**Acceptance**
- Installer/bundle builds on all three OSes.
- Idle CPU is about 0% and background memory stays small with the window closed (measure and record in `docs/perf.md`).

### Phase 7 — Self-hosted server (relay and storage)
**Tasks**
- `quicshare-server` with config via env/file and a Docker image.
- **Relay:** lets two paired devices on different networks connect. First try direct QUIC with hole punching; otherwise relay encrypted bytes. If using `iroh`, run `iroh-relay`; otherwise implement a WebSocket/TCP relay. Relay never sees plaintext.
- **Storage ("drop box in the cloud"):** devices upload client-side-encrypted blobs, resumable and chunked (tus-style or custom), with quotas and expiry; the other device fetches when online.
- Device authentication to the server with signed requests using device keys (no passwords for devices).
- Rate limiting, request size limits, structured logs without sensitive data.
- Design for small free-tier hosts: low memory, no heavy dependencies, SQLite.

**Acceptance**
- Two devices on different networks transfer a file via the server; the server's stored data is unreadable without device keys (test: inspect stored bytes).
- Works behind a UDP-blocking network by falling back to the TCP/WebSocket path.
- Server runs within a small memory budget (record in `docs/perf.md`).

### Phase 8 — Android
**Tasks**
- Expose core through `uniffi` (`quicshare-ffi`); build `.so` for arm64-v8a (and x86_64 for emulator).
- Kotlin app (Jetpack Compose): device list, pairing, transfers, settings.
- Share target: handle `ACTION_SEND` and `ACTION_SEND_MULTIPLE`; QuicShare appears in the share sheet; pick the target device.
- Do not keep a persistent listener by default. Use a foreground service only during active transfers. Receive when the app is open, when triggered by a notification, or via an optional push channel (D4).
- Clipboard: Android restricts background clipboard reads, so offer send via share sheet, a notification/quick-settings action, or while the app is in the foreground. Receiving (writing to clipboard) can work in the background. Document the limits honestly.
- Use `content://` URIs with streaming; never copy whole files into memory.

**Acceptance**
- Share a file from another app via the share sheet to a desktop device.
- Receive a file from desktop on the phone.
- Battery check: overnight idle drain is negligible (document the test method and results).

### Phase 9 — Web UI for the server
**Tasks**
- Web app: list uploaded items, upload, download, delete.
- End-to-end encryption in the browser with WebCrypto; get the key to the browser via QR/code from a paired device (Decision D3).
- Responsive layout; shipped as static assets embedded in the server.

**Acceptance**
- Upload from the web UI and download on a desktop app, and the reverse, with the server unable to read contents.

### Phase 10 — Bluetooth (optional, late)
**Tasks**
- Use BLE (`btleplug`) for nearby discovery and for handing off pairing/connection info; optionally send small clipboard text over BLE.
- Large files still go over Wi-Fi/QUIC.

**Acceptance**
- Two devices with no shared network can find each other and pair using BLE, then transfer over a direct Wi-Fi link or the server.

### Phase 11 — Hardening and release
**Tasks**
- Fuzz the protocol parsers; run `cargo audit` and `cargo deny`.
- Security review against section 6; write `docs/security.md` with the threat model.
- Packaging: Windows (MSI/NSIS), macOS (dmg, signing/notarization if possible), Linux (AppImage, deb), Android (APK/AAB), server (Docker image).
- User docs: install, pairing, self-hosting guide, troubleshooting.

**Acceptance**
- Release candidates install and pass an end-to-end manual test matrix across all platforms (record in `docs/release-checklist.md`).

---

## 8. Cross-cutting requirements

- **Performance budgets:** idle desktop core CPU near 0%; idle phone drain negligible; LAN throughput at least 80% of link speed; server runs on a very small instance.
- **Observability:** `tracing` with levels; no secrets or clipboard contents in logs.
- **Errors:** typed errors in core (`thiserror`), user-friendly messages in UIs.
- **Testing:** unit tests for every module; integration tests with two peers; property tests for framing; fuzz tests for parsers.
- **Docs:** keep `docs/protocol.md` and `docs/security.md` current whenever behavior changes.

## 9. Decision points (stop and ask the human)

- **D1 — Transport foundation:** build directly on `quinn`, or adopt `iroh` (identity, hole punching, relay included)? Prepare a short comparison (control, maturity, relay hosting, mobile support) before asking.
- **D2 — Wire format:** `postcard` vs CBOR vs another.
- **D3 — Server storage model:** strictly end-to-end encrypted blobs (more private, web UI needs the key) vs server-trusted storage (simpler web UI).
- **D4 — Android wake-up:** no push (app must be open) vs optional push (FCM or UnifiedPush) for incoming transfers.
- **D5 — License:** MIT/Apache-2.0 vs GPL/AGPL.
- **D6 — Desktop UI framework:** Tauri 2 (default) vs a native Rust UI (egui/Slint).

## 10. Definition of done for v1

- Pair devices with a code; send files and sync text/images over LAN between Windows, Linux, macOS, and Android.
- Self-hosted server enables transfer across different networks, with E2E encryption.
- Tray drop box on desktop and share-sheet target on Android work.
- Security review passed, packages built, docs written.