# Security Baseline

> **Status:** Baseline requirements — security controls are not yet implemented. This document will expand into a full threat model and audit record as phases are completed.

## Core Requirements

- **Pairing:** Pairing codes have low entropy and must use PAKE (e.g., SPAKE2), never be sent in the clear, expire quickly (e.g., 2 minutes), be single-use, and enforce attempt rate limits (e.g., 5 attempts before lockout and code regeneration).
- **Peer authentication:** After pairing, each device stores the peer's public key and authenticates all subsequent connections against pinned keys. No trust-on-first-use without the pairing code.
- **Secrets handling:** Use constant-time comparisons for secrets and `zeroize` key material and pairing codes when dropped. Never log secrets, keys, or clipboard contents.
- **Key storage:** Store device private keys in the OS keychain where available; otherwise store them in a file with owner-only permissions.
- **Transfer consent:** Receivers prompt for confirmation on incoming transfers unless the user explicitly enabled auto-accept for that paired device.
- **Clipboard privacy:** Respect OS "concealed/sensitive" clipboard hints (such as password managers) and skip syncing those items. Support global pause and per-device toggles.
- **End-to-end encryption for server paths:** The optional self-hosted server must never be able to read file or clipboard contents; it only handles ciphertext, sizes, and timestamps.
- **Input hardening:** Enforce receiver limits on network messages and offers, sanitize filenames, and fuzz all parsers that handle network input (planned in Phase 11).
- **Unsafe code policy:** Workspace sets `unsafe_code = "deny"`. Any future unavoidable `unsafe` block must be isolated and justified.

## Dependency Evaluation

Before adding any external dependency, assess its necessity, maintenance status, license compatibility with `GPL-3.0-only`, target-platform support, known vulnerabilities, and publisher trustworthiness.
