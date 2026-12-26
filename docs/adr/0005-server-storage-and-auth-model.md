# 0005 — Optional client-side E2E storage with single-owner Web login and Passkeys

- **Status:** Accepted
- **Date:** 2026-12-26

## Context

Decision point D3 in [PROJECT.md](../PROJECT.md) asked whether the self-hosted server's cloud drop-box storage should enforce strictly end-to-end encrypted blobs or allow server-trusted storage. During review, the project owner asked for an optional encryption setup flow:

- On first visit to the Web UI, the owner is prompted whether to enable end-to-end encryption (E2E).
- When enabled, a key is generated and displayed as a QR code (with text fallback) so Android/Desktop apps can save it, and authorized interfaces can re-display it later to onboard additional devices.
- The Web UI is authenticated with a single-owner account supporting both a password and **Passkeys (WebAuthn)** (common in modern password managers and OS authenticators).

## Decision

1. **Single-owner Web authentication:**
   - First-run one-time setup configures an owner username and password hashed with **Argon2id** (`argon2 0.6.0`).
   - The owner may register unlimited **WebAuthn Passkeys** (`webauthn-rs 0.6.3`, pure RustCrypto) for passwordless login.
2. **Optional client-side E2E storage (default ON):**
   - Blobs are encrypted client-side with streaming chunked **`AES-256-GCM`** (`QSE1` format, WebCrypto-compatible) under a client-generated 256-bit `vault_key`.
   - The server **never** receives or stores the plaintext `vault_key`. Instead, the client derives a key-encryption key (KEK) from the owner password (and optionally from each Passkey's WebAuthn **PRF** extension) and stores the opaque `wrapped_vault_key` on the server. Authorized Web/Desktop/Android clients can unwrap `vault_key` locally and re-display the QR/text key when onboarding another device.
   - If the owner disables E2E at setup (after an explicit warning), blobs are stored with `encrypted = false`. Because `encrypted` is stored per blob, E2E can be enabled later without breaking previously uploaded blobs.
3. **Device authentication:**
   - CLI, Desktop, and Android clients enroll using a short-lived single-use enrollment token issued by the owner session, then authenticate every API request with an **Ed25519 signature** (`DeviceId`) over the HTTP method, path+query, timestamp, nonce, and BLAKE3 body hash (no passwords on devices).
4. **Relay encryption:**
   - Self-hosted `iroh-relay` always carries opaque QUIC/TLS encrypted traffic regardless of the cloud storage encryption toggle.

## Consequences

- **Benefits:** Preserves zero-knowledge E2E privacy by default for untrusted VPS hosts while letting trusted home-server operators opt out; supports modern Passkeys (including password-manager passkeys) and effortless multi-device key onboarding; WebCrypto handles `AES-256-GCM` natively in browsers with zero external JS crypto libraries.
- **Trade-offs:** Passkeys (WebAuthn) and WebCrypto require a secure browser context (`https://` behind a reverse proxy such as Caddy/Nginx, or `http://localhost`). Disabling E2E exposes stored files and metadata to anyone with server/disk access; this risk is documented in [security.md](../security.md) and [self-hosting.md](../self-hosting.md).
- **Follow-up:** Phase 9 (`apps/web`) will build the browser setup wizard, Argon2id + Passkey/PRF login UI, QR/text key dialog, and streaming WebCrypto upload/download UI against the Phase 7 APIs.
