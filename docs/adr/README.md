# Architecture Decision Records (ADR)

Non-trivial architectural and project decisions are recorded here in numbered files (`NNNN-title.md`).

## Index

| ADR | Title | Status |
|---|---|---|
| [0001](0001-license-gpl-3.0.md) | Choose GPL-3.0-only license | Accepted |
| [0002](0002-transport-iroh.md) | Choose `iroh` as the transport foundation | Accepted |
| [0003](0003-wire-format-cbor.md) | Choose CBOR (`ciborium`) as the wire format | Accepted |
| [0004](0004-desktop-ui-tauri-2.md) | Choose Tauri 2 for the desktop application | Accepted |
| [0005](0005-server-storage-and-auth-model.md) | Optional client-side E2E storage with single-owner Web login and Passkeys | Accepted |
| [0006](0006-android-wakeup-optional-unifiedpush.md) | Optional UnifiedPush for Android wake-up | Accepted |

## Template

```markdown
# NNNN — Title

- **Status:** Proposed | Accepted | Superseded
- **Date:** YYYY-MM-DD

## Context

What problem or decision point prompted this record?

## Decision

What was decided?

## Consequences

What trade-offs, constraints, or follow-up actions result from this decision?
```
