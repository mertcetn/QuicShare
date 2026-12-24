# 0001 — Choose GPL-3.0-only License

- **Status:** Accepted
- **Date:** 2026-12-24
- **Roadmap Reference:** Decision point D5 in [PROJECT.md](../PROJECT.md)

## Context

Phase 0 requires selecting the project license for `LICENSE` and Cargo workspace metadata. The roadmap listed MIT/Apache-2.0 vs GPL/AGPL as Decision point D5 to be confirmed by the project owner.

## Decision

License QuicShare under the **GNU General Public License v3.0 (`GPL-3.0-only`)**. The verbatim license text is stored in the repository root `LICENSE` file, and the Cargo workspace declares `license = "GPL-3.0-only"`.

## Consequences

- Derivative works distributed to others must also be released under GPL-3.0-compatible terms with source code available.
- QuicShare cannot be incorporated into proprietary software under this license.
- Every future dependency added to the workspace must be checked for license compatibility with `GPL-3.0-only`.
