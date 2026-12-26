# QuicShare Desktop App

Cross-platform desktop application built with **Tauri 2** (`2.13.1`) and a zero-npm static HTML/CSS/JS frontend.

## Features

- **System tray icon & menu:** Quick access to the main window, Drop Box, pending incoming offer accept/reject actions, global clipboard pause toggle, paired device status, and Quit.
- **Drop Box:** Compact always-on-top window toggled by left-clicking the tray icon (or from the tray menu / main window). Drag and drop files onto it (or click **Choose Files…**) to send them to the selected paired device.
- **Main window:**
  - **Devices:** Live Connected / On LAN / Offline status, **Send Files…**, per-device **Clipboard sync** and **Auto-accept files** toggles, and unpairing.
  - **Pair:** Show a single-use SPAKE2 pairing code (`XXX-XXX`) with reachable LAN address and expiry countdown, or enter a code from another device.
  - **Transfers:** Incoming offer accept/reject cards and transfer progress list with cancellation.
  - **Settings:** Device name, download folder picker, global clipboard pause toggle, launch-at-login (**autostart**) toggle, device ID copy, and version info.
- **Desktop notifications:** Alerts for incoming transfer offers, completed transfers, and pairing events.
- **Idle efficiency:** `tauri.conf.json` configures `"windows": []`. The Rust core service and tray run continuously, while webview windows are created lazily on open and destroyed on close so idle webview renderer memory is zero.

## Running Locally

From the repository root:

```sh
# Normal launch (opens main window + tray icon)
cargo run -p quicshare-desktop

# Background/tray-only launch (zero webviews created at startup)
cargo run -p quicshare-desktop -- --background
```

On Linux, install the WebKit2GTK 4.1 and Ayatana AppIndicator development packages first:

```sh
sudo apt-get install -y libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev patchelf libssl-dev libgtk-3-dev
```

## Building Installers

Install `tauri-cli` (`2.13.1`) and run from `apps/desktop/src-tauri`:

```sh
cargo tauri build --bundles nsis,msi   # Windows
cargo tauri build --bundles deb        # Linux
cargo tauri build --bundles dmg        # macOS
```

CI (`.github/workflows/desktop-bundle.yml`) builds and verifies desktop bundles on Windows, Linux, and macOS whenever `apps/desktop/**` changes or on manual dispatch (and `.github/workflows/release.yml` packages them on every `release` push).
