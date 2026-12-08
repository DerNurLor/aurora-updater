# Contributing to Aurora

Aurora prioritizes system integrity, correctness,
resource efficiency, and predictable updates.

## Development rules

- Preserve existing functionality.
- Avoid package-specific exceptions where possible.
- Add regression tests for behavior changes.
- Keep package builds unprivileged.
- Do not weaken system-wide authentication policies.
- Never bypass package integrity checks.
- Document architectural and security implications.

## Validation

```bash
cargo fmt --all -- --check
cargo check --release --locked
cargo test --release --locked
```

Test privileged operations only in a suitable isolated
environment.

Keep runtime data and personal system information out
of commits and issue reports.
