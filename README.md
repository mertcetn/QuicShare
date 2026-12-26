# QuicShare

QuicShare is an open-source, cross-platform tool for fast file sharing and clipboard synchronization between a user's own devices. All core logic is written in Rust.

## Status

**Phase 7 — Self-hosted server (`quicshare-server`, Docker / `iroh-relay`).**

- Implemented: Ed25519 device identity and key storage (`KeyStore`, `FileKeyStore`, desktop `OsKeyringStore`, `FallbackKeyStore`), paired-device store (in-memory and versioned CBOR file), SPAKE2 + BLAKE3 + ChaCha20-Poly1305 + Ed25519 pairing (in-process and temporary TCP channel), privacy-preserving mDNS LAN discovery (`_quicshare._udp.local.`), authenticated `iroh` QUIC transport (default `RelayMode::Disabled`, optional self-hosted `RelayMode::Custom` relay fallback), event-driven connection manager with exponential backoff, streaming file transfer protocol (CBOR control messages, 256 KiB pipelined chunks, BLAKE3 verification, resume, cancellation, filename safety, atomic rename, async offer approval), `quicshare-cli` (`pair`, `devices`, `send`, `daemon`, `clipboard`, `remove`), clipboard sync (text + PNG, `192 KiB` inline limit with file-transfer fallback, echo-loop prevention, persisted per-device toggles & global pause, Windows concealed-format exclusion), Tauri 2 desktop app (`quicshare-desktop`: system tray, Drop Box, main window, notifications, autostart, lazy webview lifecycle), and `quicshare-server` (Argon2id + WebAuthn Passkey owner login, optional client-side `QSE1` chunked `AES-256-GCM` E2E storage with wrapped keys, Ed25519 device auth, resumable chunked uploads, HTTP `Range` downloads, quotas, expiry sweeper, rate limiting, embedded or sidecar `iroh-relay`, `Dockerfile` + `docker-compose.yml`).
- Planned (not yet implemented): Android app (Phase 8), web UI (Phase 9), BLE (Phase 10), and hardening/packaging (Phase 11).

See [docs/PROJECT.md](docs/PROJECT.md) for the full roadmap and open decision points.

## Repository Layout

```text
QuicShare/
├─ Cargo.toml                  # Rust workspace definition
├─ crates/
│  ├─ quicshare-core/          # Identity, pairing, and paired-device store
│  ├─ quicshare-cli/           # CLI binary (skeleton)
│  ├─ quicshare-server/        # Self-hosted server binary (skeleton)
│  └─ quicshare-ffi/           # Android FFI library crate (skeleton)
├─ apps/
│  ├─ desktop/                 # Tauri 2 desktop app (Rust backend + static frontend)
│  ├─ android/                 # Planned Android app (Phase 8)
│  └─ web/                     # Planned server web UI (Phase 9)
├─ docs/                       # Project documentation and ADRs
└─ .github/workflows/          # CI and release workflows
```

## Development

Prerequisites: Rust toolchain with `rustfmt` and `clippy` (workspace uses Rust edition `2024` and resolver `3`).

Run the standard checks locally:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

CI (`.github/workflows/ci.yml`) runs formatting, Clippy, and tests on Windows, Linux, and macOS on every push to `master` and `release`. Phase 0 CI passed on all three platforms.

## Documentation

- [CLI guide](docs/cli.md)
- [Self-hosting guide](docs/self-hosting.md)
- [Architecture](docs/architecture.md)
- [Protocol](docs/protocol.md)
- [Security baseline](docs/security.md)
- [Performance measurements](docs/perf.md)
- [Architecture Decision Records](docs/adr/README.md)
- [Implementation Roadmap](docs/PROJECT.md)
- [Deferred Ideas](docs/ideas.md)

## License

QuicShare is licensed under the GNU General Public License v3.0 (`GPL-3.0-only`). See [LICENSE](LICENSE) for the full text.
