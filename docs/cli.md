# CLI Guide (`quicshare-cli`)

`quicshare-cli` provides command-line access to QuicShare pairing, device management, and encrypted LAN file transfers. It also serves as the integration test harness for `quicshare-core`.

## Building

```sh
cargo build --release -p quicshare-cli
```

## Global Options

| Option | Env Variable | Description |
|---|---|---|
| `--data-dir <PATH>` | `QUICSHARE_DATA_DIR` | Override state directory (`devices.cbor` and fallback `identity.key`). |
| `--key-store <auto\|file\|keyring>` | — | Key storage backend. `auto` uses the OS keyring unless `--data-dir` is set explicitly. |
| `--name <NAME>` | `QUICSHARE_DEVICE_NAME` | Local display name shown during pairing (defaults to hostname). |

## Commands

### `pair`

Pair two devices using a short, single-use, 6-digit SPAKE2 code (default TTL: 120 seconds, max 5 attempts).

- **Host an offer (Device A):**
  ```sh
  quicshare-cli pair
  ```
  Prints `PAIR_ADDR=<ip:port>` and `PAIR_CODE=<XXX-XXX>`.
- **Join an offer (Device B):**
  ```sh
  quicshare-cli pair --join <device-a-ip>:<port>
  ```
  Prompts for the pairing code interactively (or pass `--code <XXX-XXX>`).

> The temporary TCP pairing listener closes automatically as soon as pairing succeeds, expires, or reaches the 5-attempt lockout limit.

### `devices`

List all paired devices and their pinned public-key IDs:

```sh
quicshare-cli devices
```

### `daemon`

Run the receive loop, advertise over LAN mDNS (`_quicshare._udp.local.`), and accept encrypted transfers from paired devices:

```sh
quicshare-cli daemon --out-dir ./received
```

- By default, incoming transfers prompt for confirmation on stdin (`[y/N]`).
- Pass `--auto-accept` to accept offers from paired devices without prompting.
- Pass `--no-mdns` to disable mDNS advertisement (connect directly with `--addr`).
- Pass `--bind <ip:port>` to choose the QUIC UDP bind address.

### `send <DEVICE> <PATHS...>`

Send one or more files to a paired device (by name, ID prefix, or full 64-character hex device ID):

```sh
# Automatic LAN discovery via mDNS:
quicshare-cli send "Bob Laptop" ./photo.png ./archive.zip

# Direct address (skip mDNS):
quicshare-cli send "Bob Laptop" ./photo.png --addr 192.168.1.42:54321
```

### `remove <DEVICE>`

Remove a paired device and unpin its public key:

```sh
quicshare-cli remove "Bob Laptop"
```

### `clipboard`

Manage global pause and per-device clipboard sync toggles (persisted in `clipboard.cbor` and `devices.cbor`):

```sh
quicshare-cli clipboard enable "Bob Laptop"
quicshare-cli clipboard disable "Bob Laptop"
quicshare-cli clipboard pause
quicshare-cli clipboard resume
quicshare-cli clipboard status
```

To enable live desktop clipboard monitoring and applying incoming updates in `daemon`:

```sh
quicshare-cli daemon --out-dir ./received --clipboard-sync
```

## Two-Machine LAN Test Walkthrough

1. On Machine A: run `quicshare-cli pair` and note the port and `XXX-XXX` code (use Machine A's LAN IP with Machine B).
2. On Machine B: run `quicshare-cli pair --join <machine-a-lan-ip>:<port>` and enter the code.
3. On Machine B: run `quicshare-cli daemon --out-dir ./received`.
4. On Machine A: run `quicshare-cli send <machine-b-name> ./large-file.bin` and accept the prompt on Machine B.
5. Verify the printed BLAKE3 prefix matches and record real two-machine LAN throughput in [perf.md](perf.md).
