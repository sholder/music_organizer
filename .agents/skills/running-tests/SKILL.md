---
name: running-tests
description: Use when you need to run or verify project unit tests
---

# Running Tests

Test everything via `just test`. This should be your preferred method.

- For testing only Rust directly, use `cargo test`.

## Tooling Invariants & Sandbox Permissions

- **Always use standard project tooling**: Run tests via `just test` or
  `cargo test` rather than invoking compiled test binaries under `target/`
  directly.
- **Sandbox `Operation not permitted (os error 1)`**: If `just test` or
  `cargo test` fails on macOS because the sandbox blocks process spawning or
  access, re-run the command with `BypassSandbox: true` to request user
  permission.
- **Hermetic Test Isolation**: Unit tests must never read or mutate production
  databases or user audio exports. Always use in-memory fixtures or temporary
  test directories.
