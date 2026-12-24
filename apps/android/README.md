# QuicShare Android App

Planned for **Phase 8** (not yet implemented).

The Android app will be built in Kotlin with Jetpack Compose and will call into `quicshare-core` through `quicshare-ffi` (UniFFI). Planned features include a system share-sheet target (`ACTION_SEND` / `ACTION_SEND_MULTIPLE`), pairing, file transfers using streaming `content://` URIs, and background-safe clipboard handling.
