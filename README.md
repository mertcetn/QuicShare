# QuicShare

QuicShare is an open-source, cross-platform tool for fast file sharing and clipboard synchronization between a user's own devices. All core logic is written in Rust.

## Status

**Phase 0 — Workspace and CI skeleton.**

Only the Cargo workspace layout, placeholder crates, documentation skeleton, and GitHub Actions workflows exist right now. Pairing, LAN discovery, encrypted transfers, clipboard sync, server relay/storage, desktop UI, Android UI, and web UI are **planned** and not yet implemented.

See [docs/PROJECT.md](docs/PROJECT.md) for the full roadmap and open decision points.

## Repository Layout

```text
QuicShare/
├─ Cargo.toml                  # Rust workspace definition
├─ crates/
│  ├─ quicshare-core/          # Core library (skeleton)
│  ├─ quicshare-cli/           # CLI binary (skeleton)
│  ├─ quicshare-server/        # Self-hosted server binary (skeleton)
│  └─ quicshare-ffi/           # Android FFI library crate (skeleton)
├─ apps/
│  ├─ desktop/                 # Planned desktop app (Phase 6)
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

At present, builds and tests have only been run locally on Windows (`x86_64-pc-windows-msvc`). Cross-platform verification on Linux and macOS is configured in `.github/workflows/ci.yml` and runs once pushed to GitHub.

## Documentation

- [Architecture](docs/architecture.md)
- [Protocol (draft)](docs/protocol.md)
- [Security baseline](docs/security.md)
- [Architecture Decision Records](docs/adr/README.md)
- [Implementation Roadmap](docs/PROJECT.md)
- [Deferred Ideas](docs/ideas.md)

## License

QuicShare is licensed under the GNU General Public License v3.0 (`GPL-3.0-only`). See [LICENSE](LICENSE) for the full text.
