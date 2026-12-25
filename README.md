# QuicShare

QuicShare is an open-source, cross-platform tool for fast file sharing and clipboard synchronization between a user's own devices. All core logic is written in Rust.

## Status

**Phase 6 — Desktop app (`apps/desktop`, Tauri 2).**

- Implemented: Ed25519 device identity and key storage (`KeyStore`, `FileKeyStore`, desktop `OsKeyringStore`, `FallbackKeyStore`), paired-device store (in-memory and versioned CBOR file), SPAKE2 + BLAKE3 + ChaCha20-Poly1305 + Ed25519 pairing (in-process and temporary TCP channel), privacy-preserving mDNS LAN discovery (`_quicshare._udp.local.`), authenticated `iroh` QUIC transport (`RelayMode::Disabled`, handshake allowlist hook), event-driven connection manager with exponential backoff, streaming file transfer protocol (CBOR control messages, 256 KiB pipelined chunks, BLAKE3 verification, resume, cancellation, filename safety, atomic rename, async offer approval), `quicshare-cli` (`pair`, `devices`, `send`, `daemon`, `clipboard`, `remove`), clipboard sync (text + PNG, `192 KiB` inline limit with file-transfer fallback, echo-loop prevention, persisted per-device toggles & global pause, Windows concealed-format exclusion), and the **Tauri 2 desktop app** (`quicshare-desktop`: system tray, always-on-top Drop Box, main window with Devices/Pair/Transfers/Settings, notifications, autostart, and lazy webview lifecycle with zero-npm static frontend).
- Planned (not yet implemented): self-hosted server / Docker deployment (Phase 7), Android app (Phase 8), web UI (Phase 9), BLE (Phase 10), and hardening/packaging (Phase 11).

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
- [Architecture](docs/architecture.md)
- [Protocol](docs/protocol.md)
- [Security baseline](docs/security.md)
- [Performance measurements](docs/perf.md)
- [Architecture Decision Records](docs/adr/README.md)
- [Implementation Roadmap](docs/PROJECT.md)
- [Deferred Ideas](docs/ideas.md)

## License

QuicShare is licensed under the GNU General Public License v3.0 (`GPL-3.0-only`). See [LICENSE](LICENSE) for the full text.
