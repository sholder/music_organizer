# Current Work

## Project Status

- **Active Phase**: PRD & Initial Technical Design
- **Unit Tests**: `0 passed; 0 failed` (`cargo test`)

## Environment Summary

- **Language & Edition**: Rust (`rustc 1.100+`, Edition 2024)
- **Build & Dependency Tool**: `cargo` (with 7-day publish-age cooldown)
- **Task Runner**: `just`
- **Git Hooks & Linters**: `prek` (`gitleaks`, `markdownlint`, `cargo fmt`,
  `cargo test`, `cargo clippy`) and `mdformat`
- **Agent Sandbox**: Docker Sandboxes (`sbx`) via `.sbx/spec.yaml` mixin

## Milestones

- [x] Phase 0: Barebones project bootstrap (Git, Cargo crate, `Justfile`, `prek`
  hooks, markdown formatting/linting, baseline docs, and `.sbx` Docker Sandbox)
- [ ] Phase 1: Draft PRD and technical design in `docs/design_doc.md`
