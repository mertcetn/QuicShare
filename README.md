# QuicShare

QuicShare is an open-source, cross-platform tool for fast file sharing and clipboard synchronization between a user's own devices. All core logic is written in Rust.

## Status

**Phase 8 — Android (`quicshare-ffi` UniFFI + Kotlin Jetpack Compose + Optional UnifiedPush).**

- Implemented: Ed25519 identity & key storage, paired-device store, SPAKE2 pairing (in-process & TCP), mDNS discovery, authenticated `iroh` QUIC transport (default `RelayMode::Disabled`, optional self-hosted `RelayMode::Custom`), connection manager, streaming file transfer (including trait-based `send_stream_sources` for Android `content://` URIs), `quicshare-cli`, clipboard sync, Tauri 2 desktop app (`quicshare-desktop`), self-hosted server (`quicshare-server` + Docker/Compose + `iroh-relay` + Passkeys + optional E2E), `quicshare-ffi` (UniFFI `0.33.0`), and `apps/android` (Jetpack Compose, Share Sheet, Quick Settings Receive tile, on-demand foreground service, optional UnifiedPush 3.x).
- Planned (not yet implemented): web UI (Phase 9), BLE (Phase 10), and hardening/packaging (Phase 11).

See [docs/PROJECT.md](docs/PROJECT.md) for the full roadmap and open decision points.

## Repository Layout

```text
QuicShare/
├─ Cargo.toml                  # Rust workspace definition
├─ crates/
│  ├─ quicshare-core/          # Identity, pairing, transport, transfer, clipboard, crypto
│  ├─ quicshare-cli/           # CLI front end and two-process test harness
│  ├─ quicshare-server/        # Self-hosted relay, Passkey auth, and optional E2E storage
│  └─ quicshare-ffi/           # UniFFI 0.33.0 Rust↔Kotlin bridge
├─ apps/
│  ├─ desktop/                 # Tauri 2 desktop app (Rust backend + static frontend)
│  ├─ android/                 # Kotlin/Jetpack Compose Android app (optional UnifiedPush)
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
