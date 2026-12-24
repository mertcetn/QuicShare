# Architecture

This document tracks the implemented architecture of QuicShare and is updated whenever components are added, changed, or removed.

## Current State (Phase 0)

Only the Rust Cargo workspace skeleton exists. There are no external crate dependencies yet.

```mermaid
flowchart TD
    cli["quicshare-cli (bin)"] --> core["quicshare-core (lib)"]
    server["quicshare-server (bin)"] --> core
    ffi["quicshare-ffi (lib)"] --> core
```

### Implemented Crates

- `crates/quicshare-core` — Library skeleton exposing `version()`. Intended to hold identity, pairing, discovery, transport, protocol, crypto, and clipboard abstractions in later phases.
- `crates/quicshare-cli` — Binary skeleton printing its banner and `quicshare-core` version. Intended to become the CLI front end and integration test harness (Phase 4).
- `crates/quicshare-server` — Binary skeleton printing its banner and `quicshare-core` version. Intended to become the optional self-hosted relay/storage server (Phase 7).
- `crates/quicshare-ffi` — Library skeleton exposing `core_version()`. Intended to expose UniFFI bindings for Android (Phase 8).

### Workspace Lint Policy

- `unsafe_code = "deny"` at workspace level.
- `clippy::all = "warn"` (enforced with `-D warnings` in CI).

## Planned Directories (Not Yet Implemented)

- `apps/desktop` — Desktop client (Phase 6; framework pending Decision D6, default Tauri 2).
- `apps/android` — Kotlin/Jetpack Compose Android client using `quicshare-ffi` (Phase 8).
- `apps/web` — Static web UI embedded in and served by `quicshare-server` (Phase 9).

## Open Architectural Decisions

See Section 9 of [PROJECT.md](PROJECT.md) for open decision points (D1–D4, D6). Completed decisions are recorded in [docs/adr/](adr/README.md).
