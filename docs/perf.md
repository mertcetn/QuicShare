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

## Phase 6 — Desktop Background Idle Footprint (Windows)

- **Date:** 2026-12-25
- **Environment:** Windows (`x86_64-pc-windows-msvc`), 8 logical cores, Rust `1.99.1`, `--release` profile
- **Command:** `target\release\quicshare-desktop.exe --background` with `QUICSHARE_DATA_DIR` set to a fresh temporary directory (tray icon + QUIC endpoint + mDNS advertise/browse + clipboard watcher active; zero webview windows created)
- **Sampling method:** Settled for 5 seconds, then sampled process CPU time, `WorkingSet64`, `PrivateMemorySize64`, and `msedgewebview2` process count over a 10-second idle interval (`t=5s` → `t=15s`).

### Results

| Metric | Value |
|---|---|
| Release binary size (`quicshare-desktop.exe`) | `24.74 MiB` |
| CPU time (`t=5s` → `t=15s`, 10s delta) | `0.0938s` → `0.1094s` (`+0.0156s`) |
| Idle CPU (1 core) | `0.156%` |
| Idle CPU (total system, 8 logical cores) | `0.02%` |
| Working Set (`t=5s` → `t=15s`) | `21.88 MiB` → `21.92 MiB` |
| Private Bytes (`t=5s` → `t=15s`) | `4.57 MiB` → `4.59 MiB` |
| `msedgewebview2` processes (before / `t=5s` / `t=15s`) | `0` / `0` / `0` (delta `0`) |

### Observations & Limitations

- With `"windows": []` and lazy `WebviewWindowBuilder` creation, background mode runs the full Rust core + system tray + mDNS + clipboard watcher at `0.02%` total CPU and `~4.6 MiB` private memory (`~21.9 MiB` working set) with **zero** WebView2 processes spawned.
- Measured in a local Windows sandboxed environment with no active paired peers (`netwatch` logged a non-fatal WMI access-denied warning for default-route lookup inside the sandbox). Linux and macOS idle measurements and post-window-close memory reclamation checks on all three OSes remain to be recorded manually.

## Phase 7 — Self-Hosted Server Memory Footprint (Windows)

- **Date:** 2026-12-26
- **Environment:** Windows (`x86_64-pc-windows-msvc`), Rust `1.99.1`, `--release` profile
- **Workload:** Start `quicshare-server.exe` on `127.0.0.1:18089` against a fresh SQLite database + temp directory, probe `GET /healthz`, run `POST /api/v1/setup` (Argon2id password hash + E2E wrapped key), upload a **4 MiB** blob via two 2 MiB `PATCH` chunks + `POST /complete` (streaming BLAKE3 verify + atomic rename), and download the full 4 MiB blob back.

### Results

| Metric | Value |
|---|---|
| Release binary size (`quicshare-server.exe`) | `14.75 MiB` |
| Idle memory (Working Set / Private Bytes) | `21.37 MiB` / `1.91 MiB` |
| Post-4 MiB workload (Working Set / Private Bytes) | `21.57 MiB` / `2.51 MiB` |
| Peak Working Set (includes transient Argon2id memory) | `40.49 MiB` |

### Observations & Limitations

- Steady-state memory remains **~2.5 MiB private** (`~21.6 MiB` working set) after handling Argon2id setup and a 4 MiB chunked upload/download, fitting comfortably on small free-tier VPS hosts (e.g., 512 MiB RAM).
- The transient `40.49 MiB` peak is driven by Argon2id's default memory-hard hashing parameters (~19 MiB) during `POST /api/v1/setup`, which is released immediately after hashing.
- Measured on Windows without an active embedded `iroh-relay` workload. Linux container memory measurement under concurrent `iroh-relay` sessions remains to be recorded.

## Phase 8 — Android Artifact Sizes (Windows Cross-Compile)

- **Date:** 2026-12-26
- **Environment:** Windows host, Android NDK `28.2.13676358`, JDK `21.0.11`, Gradle `8.9`, Kotlin `2.2.10`, Rust `aarch64-linux-android` & `x86_64-linux-android` (`--release` for native `.so`, `debug` APK packaging both ABIs)

| Artifact | Size |
|---|---:|
| `arm64-v8a/libquicshare_ffi.so` (`--release`) | `21.74 MiB` (`22,798,384` bytes) |
| `x86_64/libquicshare_ffi.so` (`--release`) | `21.51 MiB` (`22,552,936` bytes) |
| `app-debug.apk` (dual-ABI debug APK, unminified) | `60.71 MiB` (`63,655,159` bytes) |

- Overnight idle battery drain on physical Android hardware has **not** yet been measured and remains pending user device testing (protocol documented in [apps/android/README.md](../apps/android/README.md#overnight-idle-battery-test-method)).

## Planned Measurements

- **Phase 4:** Two-machine physical LAN throughput (1 Gbps / Wi-Fi).
- **Phase 8:** Android overnight idle battery drain on physical hardware (pending user device test).
