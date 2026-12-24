# Performance Measurements

This document records reproducible performance and memory measurements across QuicShare phases.

## Phase 3 — Local Loopback File Transfer Benchmark

- **Date:** 2026-12-24
- **Environment:** Windows (`x86_64-pc-windows-msvc`), Rust `1.99.1`, `--release` profile
- **Command:** `cargo run --release --offline -p quicshare-core --example transfer_bench -- 2048`
- **Payload:** 2048 MiB (2 GiB) deterministic file transferred end-to-end between two paired `QuicShareEndpoint` instances in the same process over `127.0.0.1` loopback QUIC (`iroh 1.7.0`, TLS 1.3 + X25519MLKEM768)
- **Measured scope:** Timed around `send_files` + `receive_one`, which includes sender-side 2 GiB streaming BLAKE3 pre-hash, sender file read, loopback QUIC transfer, receiver disk write, `sync_all()`, full-file BLAKE3 verification, and atomic rename.

### Results (2048 MiB / 2 GiB)

| Revision | QUIC Flow-Control Windows | File I/O Pipeline | Elapsed | Throughput | Peak Working Set | BLAKE3 |
|---|---|---|---:|---:|---:|---|
| Initial | `iroh` defaults (`1.25 MiB` stream) | Unbuffered `tokio::fs` per QUIC read, serial hash | `127.32s` | `16.09 MiB/s` (`134.94 Mbps`) | not measured | Verified |
| Tuned | `16 MiB` stream / `32 MiB` conn recv & send | `spawn_blocking` sequential reader + `BufWriter` writer/hasher, bounded 4-chunk channel (`256 KiB` chunks) | `24.56s` | `83.39 MiB/s` (`699.55 Mbps`) | `44.82 MiB` | Verified |

### Observations & Limitations

- **Memory efficiency:** Transferring a **2048 MiB** file with **both** sender and receiver endpoints active inside a single process peaked at **44.82 MiB** working set (~2.1% of file size), confirming constant bounded streaming memory usage regardless of file size.
- **Optimization impact:** Tuning QUIC flow-control windows and pipelining disk I/O + BLAKE3 hashing yielded a **5.18× speedup** (`16.09 MiB/s` → `83.39 MiB/s`).
- **Loopback vs. physical LAN:** This measurement runs both peers and both 2 GiB disk streams (plus sender pre-hashing inside `send_files`) simultaneously on one Windows machine sharing CPU and storage, without Linux UDP GSO/GRO. It is **not** a substitute for a two-machine LAN benchmark against the Phase 3 target of `>= 80%` of physical link speed (e.g., `>= 800 Mbps` on 1 Gbps Ethernet). Real two-machine LAN measurements will be added in Phase 4 once `quicshare-cli` is available.

## Planned Measurements

- **Phase 4:** Two-machine physical LAN throughput (1 Gbps / Wi-Fi).
- **Phase 6:** Desktop background idle CPU and memory footprint with window closed.
- **Phase 7:** Self-hosted server memory usage under relay and storage workloads.
- **Phase 8:** Android overnight idle battery drain.
