# QuicShare Android App

Kotlin + **Jetpack Compose** Android client calling into `quicshare-core` through `quicshare-ffi` (**UniFFI 0.33.0**).

## Features

- **System Share Sheet target:** Handles `ACTION_SEND` and `ACTION_SEND_MULTIPLE` (`ShareActivity`) to share files/photos directly from any app to a paired device.
- **Constant-memory streaming:** `ContentUriStreamSource` streams Android `content://` URIs into Rust in bounded chunks over UniFFI (`send_stream_sources`); whole files are never copied into memory.
- **Battery-friendly by default:** No persistent background listener or socket runs when idle. Use **Receive Mode** inside the app or the **QuicShare Receive** Quick Settings tile (`ReceiveTileService`) to listen on demand. `TransferForegroundService` (`dataSync`) runs **only** during active transfers or user-enabled Receive Mode.
- **Optional UnifiedPush wake-up (Decision D4 / [ADR 0006](../../docs/adr/0006-android-wakeup-optional-unifiedpush.md)):** Uses `org.unifiedpush.android:connector:3.3.6` (`PushService` 3.x API). Without a UnifiedPush distributor (e.g., `ntfy`, `Sunup`), the app runs cleanly in zero-push mode. UnifiedPush endpoints receive only a lightweight wake-up ping — never file data or secrets.
- **UI tabs:** `Devices`, `Pair` (show code / enter code), `Transfers` (pending offer accept/reject + progress), and `Settings` (device name, optional self-hosted relay URL, global clipboard pause, optional UnifiedPush toggle, Device ID copy).

## Clipboard Limitations on Android

Android 10+ restricts background clipboard reads. Accordingly:

- **Sending clipboard from Android** requires explicit foreground user action (the **Send Clipboard** button or the Share Sheet).
- **Receiving clipboard on Android** writes incoming updates automatically while Receive Mode is active (respecting per-device toggles and global pause).

## Building Locally

Prerequisites:
- Rust stable toolchain with Android targets (`rustup target add aarch64-linux-android x86_64-linux-android`)
- Android SDK (API 35) and NDK (r28+)
- JDK 21 and Gradle 8.9+ (or Android Studio)

1. Build native `.so` libraries (`arm64-v8a`, `x86_64`) and generate Kotlin UniFFI bindings:
   - **Windows (PowerShell):**
     ```powershell
     .\apps\android\build-rust.ps1
     ```
   - **Linux / macOS:**
     ```sh
     ANDROID_NDK_HOME=/path/to/ndk ./apps/android/build-rust.sh
     ```
2. Build the debug APK and run unit tests:
   ```sh
   cd apps/android
   gradle assembleDebug testDebugUnitTest
   ```
   Output APK: `apps/android/app/build/outputs/apk/debug/app-debug.apk`.
3. Install onto a USB-debugging device:
   ```sh
   adb install -r apps/android/app/build/outputs/apk/debug/app-debug.apk
   ```

## Overnight Idle Battery Test Method

1. Charge the device to ~100% (or note exact battery percentage before sleep) with Receive Mode **off** and UnifiedPush **off** (and optionally repeat with UnifiedPush **on** via `ntfy`).
2. Leave the device idle overnight (~8 hours) unplugged.
3. Capture usage via Android Settings → Battery or `adb shell dumpsys batterystats --charged io.github.mertcetn.quicshare`.
4. Record the results in [docs/perf.md](../../docs/perf.md).
