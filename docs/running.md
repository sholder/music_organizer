# Running & Development

## Prerequisites

- **Rust Toolchain**: `rustc` and `cargo` (`1.100+`, with `clippy` and
  `rustfmt`)
- **Task Runner**: `just`
- **Hooks & Docs**: `prek` and `mdformat` (with `mdformat-gfm` and
  `mdformat-frontmatter`)
- **Docker Sandbox (optional)**: Docker Sandboxes CLI (`sbx`)

## Common Commands

`cargo` is the primary build and dependency management tool, wrapped by `just`
recipes at the repository root:

```bash
# List available recipes
just

# Run unit and integration tests
just test

# Run clippy and markdownlint
just lint

# Format Rust source and Markdown docs
just fmt

# Run full verification suite (lint + test)
just check

# Build and run the CLI with arguments
just run -- --help

# Clean Cargo build artifacts
just clean
```

## Docker Sandbox (`sbx`)

An isolated Linux microVM environment for running Antigravity is configured via
[`.sbx/spec.yaml`](../.sbx/spec.yaml) layered onto
`docker.io/sbx/antigravity-kit:latest`. Guest build artifacts are isolated
inside `/home/agent/.cache/cargo-target` so Linux builds do not collide with
host macOS `target/` artifacts.

```bash
# Create (on first run) or re-attach to the persistent sandbox
just sandbox-run

# Mount an external YouTube Music export directory read-only when creating
just sandbox-run . /path/to/ytm-export:ro

# Remove the persistent sandbox so the next run rebuilds from latest upstream
just sandbox-reset
```
