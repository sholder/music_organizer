# Justfile

# Display available commands
default:
    @just --list

# Run automated test suite
test:
    cargo test

# Run all static checkers and linters (including markdownlint)
lint:
    cargo clippy --all-targets -- -D warnings
    prek run markdownlint --all-files

# Auto-format code and documentation
fmt:
    cargo fmt
    mdformat --wrap=80 README.md docs/ AGENTS.md .agents/skills/

# Run complete verification suite (lint + test)
check: lint test

# Build and run the CLI (debug build) forwarding positional arguments
[positional-arguments]
run *args:
    cargo run -- "$@"

# Build an optimized release binary
build-release:
    cargo build --release

# Build and run the CLI (optimized release build) forwarding positional arguments
[positional-arguments]
run-release *args:
    cargo run --release -- "$@"

# Clean build artifacts
clean:
    cargo clean

# Create (on first run) or re-attach to the Antigravity Docker Sandbox
[positional-arguments]
sandbox-run *args:
    @if sbx ls -q | grep -qx "antigravity-music-organizer"; then \
        sbx run --name "antigravity-music-organizer" "$@"; \
    else \
        sbx run --name "antigravity-music-organizer" --kit ./.sbx docker.io/sbx/antigravity-kit:latest "$@"; \
    fi

# Remove persistent sandbox so next sandbox-run pulls latest upstream kit
sandbox-reset:
    sbx rm "antigravity-music-organizer"
