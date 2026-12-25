# 0004 — Choose Tauri 2 for the desktop application

- **Status:** Accepted
- **Date:** 2026-12-25

## Context

Decision point D6 in [PROJECT.md](../PROJECT.md) requires selecting the desktop UI framework for QuicShare across Windows, Linux, and macOS. The main candidates were:

- **Tauri 2** (Rust backend + native OS webview frontend)
- **Native Rust UI** (`egui` or `Slint`)

Phase 6 also requires a system tray icon with menu, an always-on-top drop box window, native desktop notifications, optional autostart, installers on all three desktop OSes, and near-zero idle CPU with small background memory when windows are closed.

## Decision

Adopt **Tauri 2** (`2.13.1`) with:

- A **zero-npm static frontend** (`apps/desktop/frontend/`) using vanilla HTML, CSS, and ES6 JavaScript (`withGlobalTauri: true`) served via `frontendDist` with no build step and no `node_modules` dependency tree.
- A **strict Content Security Policy** (`default-src 'self'; connect-src 'self' ipc: http://ipc.localhost; script-src 'self'; style-src 'self'; img-src 'self' data:`) with zero inline scripts or styles.
- **Lazy webview lifecycle**: `tauri.conf.json` configures `"windows": []`. The `"main"` and `"dropbox"` webview windows are created on demand with `WebviewWindowBuilder` and destroyed normally when closed (not merely hidden). `RunEvent::ExitRequested` calls `api.prevent_exit()` when `code.is_none()` so the lightweight Rust background service and tray icon keep running with zero active webview renderer processes until the user explicitly quits.
- Official Tauri 2 plugins: `tauri-plugin-notification`, `tauri-plugin-autostart`, and `tauri-plugin-dialog`, plus built-in `tray-icon` and `image-png` features.

## Consequences

- **Benefits:** Small binaries, native platform look-and-feel via OS webviews (WebView2, WebKitGTK 4.1, WKWebView), fast UI iteration with zero Node/npm supply-chain surface, and minimal idle memory/CPU when windows are closed.
- **Trade-offs:** Linux builds require system development headers (`libwebkit2gtk-4.1-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`, `patchelf`, `libgtk-3-dev`). Native installers (`.msi`/`.nsis`, `.deb`, `.dmg`) must be built on their respective OS runners in CI.
- **Security note:** Keeping Tauri on `2.13.1+` avoids prior custom-URI-scheme origin bypasses (`CVE-2026-42184`), and omitting `data:`/`blob:` from `script-src` avoids CSP nonce bypasses (`CVE-2026-95626`).
