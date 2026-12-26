# Self-Hosting Guide (`quicshare-server`)

`quicshare-server` is an optional self-hosted backend providing:

- **Resumable cloud drop-box storage** backed by SQLite (`rusqlite` with bundled SQLite `3.55.0`) and filesystem blobs.
- **Optional client-side E2E encryption (default ON):** WebCrypto-compatible chunked `AES-256-GCM` (`QSE1`) using a client-generated 256-bit `vault_key`. The server never stores the plaintext `vault_key`; it stores only an opaque client-wrapped key (plus optional per-Passkey WebAuthn PRF wrapped copies).
- **Single-owner Web authentication:** Argon2id password login and unlimited WebAuthn Passkeys (`webauthn-rs`).
- **Device authentication:** One-time enrollment tokens followed by per-request Ed25519 signatures (no passwords stored on devices).
- **Self-hosted relay (`iroh-relay`):** Lets paired devices transfer end-to-end encrypted QUIC streams across NATs or UDP-blocking networks.

> **Important HTTPS requirement:** Browsers restrict **Passkeys (WebAuthn)** and **WebCrypto** to secure contexts (`https://` or `http://localhost`). For internet or LAN access by IP/hostname, put `quicshare-server` behind a TLS reverse proxy such as Caddy or Nginx.

## Option 1: Docker Compose (`quicshare-server` + `iroh-relay` sidecar)

### Local testing (no domain required)

`deploy/relay.toml` and `docker-compose.yml` default to local loopback ports (`127.0.0.1:8080` for the API and `127.0.0.1:3340` for plain-HTTP `iroh-relay`) so you can start immediately:

```sh
docker compose up -d --build
```

### Production (public HTTPS + QUIC address discovery)

1. Edit [deploy/relay.toml](../deploy/relay.toml): switch `http_bind_addr` to `"0.0.0.0:80"`, set `enable_quic_addr_discovery = true`, and uncomment the `[tls]` block with your relay domain and Let's Encrypt email (`quic_bind_addr` lives inside `[tls]` in `iroh-relay 1.7.x`, and `access = "everyone"` must stay a top-level key).
2. In [docker-compose.yml](../docker-compose.yml), uncomment ports `"80:80"`, `"443:443"`, and `"7842:7842/udp"` on `iroh-relay`.
3. Start both services with environment variables pointing to your public HTTPS domains:

```sh
QUICSHARE_RP_ID=files.example.com \
QUICSHARE_RP_ORIGIN=https://files.example.com \
QUICSHARE_RELAY_URL=https://relay.example.com \
docker compose up -d --build
```

4. Configure your reverse proxy (e.g., Caddy) to forward `https://files.example.com` to `127.0.0.1:8080`.
5. Open ports `80/tcp`, `443/tcp`, and `7842/udp` on your firewall for `iroh-relay`.

## Option 2: Single-Container / Embedded Relay (Free-Tier Hosts)

For constrained single-container environments where you do not want a separate `iroh-relay` container, set:

```sh
QUICSHARE_SERVER_EMBEDDED_RELAY_BIND=0.0.0.0:3340
QUICSHARE_SERVER_RELAY_URL=https://relay.example.com
```

`quicshare-server` will spawn an embedded HTTP/WebSocket `iroh-relay` inside the same process.

## Option 3: Standalone Binary

Build in release mode:

```sh
cargo build --release -p quicshare-server
```

Run with environment variables or `--config /path/to/server.toml`:

```sh
QUICSHARE_SERVER_BIND=127.0.0.1:8080 \
QUICSHARE_SERVER_DATA_DIR=/var/lib/quicshare \
QUICSHARE_SERVER_RP_ID=files.example.com \
QUICSHARE_SERVER_RP_ORIGIN=https://files.example.com \
./target/release/quicshare-server
```

## Configuration Reference

All values can be placed in a TOML file (`--config`) or overridden with environment variables:

| Environment Variable | TOML Key | Default | Description |
|---|---|---|---|
| `QUICSHARE_SERVER_BIND` | `bind_addr` | `0.0.0.0:8080` | HTTP API bind address |
| `QUICSHARE_SERVER_DATA_DIR` | `data_dir` | `./data` | Directory for `server.db`, `uploads/`, `blobs/` |
| `QUICSHARE_SERVER_RP_ID` | `rp_id` | `localhost` | WebAuthn Relying Party domain |
| `QUICSHARE_SERVER_RP_ORIGIN` | `rp_origin` | `http://localhost:8080` | Expected browser origin URL (HTTPS in production) |
| `QUICSHARE_SERVER_RELAY_URL` | `relay_url` | *(none)* | Advertised self-hosted `iroh-relay` URL |
| `QUICSHARE_SERVER_EMBEDDED_RELAY_BIND` | `embedded_relay_bind` | *(none)* | Optional in-process `iroh-relay` bind address |
| `QUICSHARE_SERVER_MAX_STORAGE_BYTES` | `max_storage_bytes` | `10737418240` (10 GiB) | Total quota across committed blobs + pending uploads |
| `QUICSHARE_SERVER_MAX_BLOB_BYTES` | `max_blob_bytes` | `2147483648` (2 GiB) | Maximum single blob size |
| `QUICSHARE_SERVER_MAX_CHUNK_BYTES` | `max_chunk_bytes` | `8388608` (8 MiB) | Maximum `PATCH` chunk body size |
| `QUICSHARE_SERVER_DEFAULT_TTL_SECS` | `default_ttl_secs` | `604800` (7 days) | Default blob expiration lifetime |
| `QUICSHARE_SERVER_MAX_TTL_SECS` | `max_ttl_secs` | `2592000` (30 days) | Maximum allowed blob TTL |
| `QUICSHARE_SERVER_SESSION_TTL_SECS` | `session_ttl_secs` | `604800` (7 days) | Web owner session lifetime |
| `QUICSHARE_SERVER_RATE_LIMIT_PER_MINUTE` | `rate_limit_per_minute` | `300` | General per-IP request limit |
| `QUICSHARE_SERVER_AUTH_RATE_LIMIT_PER_MINUTE` | `auth_rate_limit_per_minute` | `20` | Auth endpoint per-IP limit |

## API Overview (`/api/v1`)

- **Health & status:** `GET /healthz`, `GET /api/v1/auth/status`
- **Owner auth & setup:** `POST /api/v1/setup`, `POST /api/v1/auth/login`, `POST /api/v1/auth/logout`
- **Passkeys (WebAuthn):** `POST /api/v1/auth/passkey/register/{start,finish}`, `POST /api/v1/auth/passkey/login/{start,finish}`, `GET /api/v1/auth/passkeys`, `DELETE /api/v1/auth/passkeys/{cred_id}`
- **Vault metadata:** `GET /api/v1/vault`, `PUT /api/v1/vault/enable-e2e`
- **Devices:** `POST /api/v1/devices/enroll-token`, `POST /api/v1/devices/register`, `GET /api/v1/devices`, `DELETE /api/v1/devices/{device_id}`
- **Resumable blobs:** `POST /api/v1/blobs/uploads`, `HEAD /api/v1/blobs/uploads/{upload_id}`, `PATCH /api/v1/blobs/uploads/{upload_id}`, `POST /api/v1/blobs/uploads/{upload_id}/complete`, `GET /api/v1/blobs`, `GET /api/v1/blobs/{blob_id}` (HTTP `Range`), `DELETE /api/v1/blobs/{blob_id}`

## Security Notes for E2E Off Mode

If you disable end-to-end encryption during initial setup (`e2e_enabled = false`), uploaded files and metadata are stored unencrypted on the server disk. Anyone with access to the server filesystem or backups can read them. Leave E2E **enabled** on any VPS or shared hosting provider.
