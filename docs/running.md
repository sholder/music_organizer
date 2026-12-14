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

# Build and run the CLI with arguments (debug build)
just run -- --help

# Build an optimized release binary
just build-release

# Build and run the CLI with arguments (optimized release build, recommended for large libraries)
just run-release -- --help

# Clean Cargo build artifacts
just clean
```

## CLI Usage (Three-Stage Migration)

Keep generated artifacts (`analysis.json`, `plan.json`, `overrides.toml`,
`*_report.md`, `execution_log.jsonl`) in a working directory outside all source
roots and `--target-root`. Use `just run-release` (optimized release build) for
real multi-gigabyte libraries:

```bash
# Stage 1: Read-only discovery & BLAKE3 catalog
just run-release analyze \
  --takeout /path/to/Takeout \
  --existing-library /path/to/existing-music \
  --output ./work/analysis.json \
  --report ./work/analysis_report.md

# Stage 2 (pass 1): Build migration plan & starter overrides.toml
just run-release plan \
  --analysis ./work/analysis.json \
  --target-root /path/to/UnifiedLibrary \
  --use-takeout-csv \
  --init-overrides ./work/overrides.toml \
  --output ./work/plan.json \
  --report ./work/plan_report.md

# Stage 2 (pass 2, optional): Re-plan after editing overrides.toml
just run-release plan \
  --analysis ./work/analysis.json \
  --target-root /path/to/UnifiedLibrary \
  --use-takeout-csv \
  --overrides ./work/overrides.toml \
  --output ./work/plan.json \
  --report ./work/plan_report.md

# Stage 3 (dry run): Verify sources, target space, and conflicts (zero writes)
just run-release execute \
  --plan ./work/plan.json \
  --dry-run \
  --log ./work/execution_log.jsonl \
  --report ./work/execution_report.md

# Stage 3 (execute): Perform verified atomic copies and generate .m3u8 playlists
just run-release execute \
  --plan ./work/plan.json \
  --log ./work/execution_log.jsonl \
  --report ./work/execution_report.md
```

For incremental waves against an already-populated unified library, pass
`--target-library /path/to/UnifiedLibrary` to Stage 1 (`analyze`) so existing
verified tracks are skipped and existing directory casing is preserved.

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
