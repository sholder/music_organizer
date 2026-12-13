# Current Work

## Project Status

- **Active Phase**: Technical Design (`docs/design_doc.md`)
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
- [x] Phase 1a: Define project scope and draft [PRD](PRD.md)
- [ ] Phase 1b: Draft technical design in [Design Document](design_doc.md)
