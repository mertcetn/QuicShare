# 0006 — Optional UnifiedPush for Android wake-up

- **Status:** Accepted
- **Date:** 2026-12-26

## Context

Decision point D4 in [PROJECT.md](../PROJECT.md) asked how the Android app should handle incoming transfers when the app is not actively open:

- **No push:** No persistent background listener; receive when the app is open, triggered by a Quick Settings tile, or fetched from the optional self-hosted server drop-box.
- **Optional push (UnifiedPush or FCM):** Allow users who want closed-app wake-up notifications to opt into a push distributor.

Running a permanent background socket or foreground service on Android increases battery drain and contradicts Phase 8's battery-efficiency goal. Requiring Firebase Cloud Messaging (FCM) would introduce a Google Play Services dependency and a centralized project Firebase key, contradicting the self-hosted/non-cloud design.

## Decision

Adopt **optional UnifiedPush** (`org.unifiedpush.android:connector:3.3.6`, modern `PushService` 3.x API) with **zero persistent background listener by default**:

- Users who do not install a UnifiedPush distributor (such as `ntfy` or `Sunup`) or leave push disabled experience zero-push mode cleanly:
  - `Phone → PC`: works immediately via the Android Share Sheet (`ACTION_SEND` / `ACTION_SEND_MULTIPLE`).
  - `PC → Phone` (LAN): works when the app is open or when the user taps the **Receive** Quick Settings tile.
  - `PC → Phone` (server): files wait encrypted in the self-hosted drop-box until the phone opens the app.
- Users who install a UnifiedPush distributor can enable **UnifiedPush** in Android Settings. The distributor endpoint receives only a lightweight wake-up notification (*never* file contents or secrets), prompting the user to open QuicShare and accept the transfer.
- A foreground service (`dataSync`) runs **only** during active transfers or explicit user-enabled Receive Mode.

## Consequences

- **Benefits:** Zero Google/Firebase dependency; works on standard Android, F-Droid, and de-Googled builds (e.g., GrapheneOS); negligible overnight idle battery drain by default; optional closed-app wake-up for users who want it.
- **Trade-offs:** Users who want closed-app wake-up must install a separate UnifiedPush distributor app (Android forbids silently bundling/installing a second APK).
- **Android clipboard caveat:** Android restricts background clipboard reads on Android 10+; sending clipboard content requires user action (Share Sheet, in-app button, or foreground), while receiving/writing to clipboard works while Receive Mode is active.
