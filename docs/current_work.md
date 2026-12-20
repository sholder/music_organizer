# Current Work

## Project Status

- **Active Phase**: All planned phases complete (Phases 0–6 & FRs
  `FR-01`–`FR-07`, `FR-09`, `FR-11`)
- **Unit Tests**: `142 passed; 0 failed` (`src/lib.rs`), plus
  `31 passed; 0 failed` integration tests (`tests/cli_smoke.rs`,
  `tests/stage1_analyze.rs`, `tests/stage2_plan.rs`, `tests/stage3_execute.rs`,
  `tests/stage4_import.rs`, `tests/stage5_upgrades.rs`,
  `tests/workspace_config.rs`, `tests/e2e_hardening.rs`,
  `tests/write_boundary_audit.rs`) via `just test`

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
- [x] Phase 1b: Draft technical design in [Design Document](design_doc.md)
- [x] Phase 2: Foundation, domain models, CLI skeleton, and cross-platform path
  sanitization
- [x] Phase 3: Stage 1 (`analyze`) — discovery, BLAKE3 hashing, `lofty` probing,
  and Takeout CSV parsing
- [x] Phase 4: Stage 2 (`plan`) — inference, deduplication, collisions,
  overrides, and offline playlist matching
- [x] Phase 5: Stage 3 (`execute`) — pre-flight checks, atomic verified copies,
  and `.m3u8` generation
- [x] Phase 6: End-to-end integration hardening and documentation sync (live
  Stage 1/3 progress, phase timing instrumentation, multi-wave E2E hardening
  suite, and full doc sync)

## Active Feature Requests (Stage 2 Usability)

- [x] **FR-01: Opt-in `--use-takeout-csv` metadata fallback in `plan`** — Add a
  `--use-takeout-csv` flag to `music_organizer plan` that fills *missing*
  embedded tags (`artist`, `album`, `title`) from exact `TakeoutCsv` companion
  matches (`music uploads metadata.csv` / `music library songs.csv`). Precedence
  remains `overrides.toml` > embedded audio tags > `TakeoutCsv` fallback,
  without overwriting existing embedded tags or modifying source audio bytes.
  Report the count of CSV-assisted placements in `plan_report.md` and feed the
  resolved metadata into offline playlist matching.
- [x] **FR-02: Separate `_Unsorted/` files from placed missing-track-number
  files** — Split the missing-tag section in `plan_report.md` and starter
  `overrides.toml` (`--init-overrides`) so high-priority tracks routed to
  `_Unsorted/` (missing Artist or Album) are surfaced separately from tracks
  already placed in `<Artist>/<Album>/` that are only missing `track_number` or
  `title`.
- [x] **FR-03: Trim streaming-only unresolved playlist Video IDs from reports
  and starter overrides** — Keep full per-playlist coverage counts and the
  actionable `Ambiguous Playlist Matches` table in `plan_report.md`, but
  summarize streaming-only `Unresolved` Video IDs as counts rather than listing
  thousands of unmappable YouTube IDs (preserving full ID lists in `plan.json`).
  In starter `overrides.toml` (`--init-overrides`), emit commented
  `[[playlist_overrides]]` blocks only for actionable `Ambiguous` playlist
  matches.
- [x] **FR-04: Duration-based Takeout CSV disambiguation in `plan`** — Extend
  `--use-takeout-csv` in `music_organizer plan` so that when multiple rows in
  `music uploads metadata.csv` share a normalized title (or when Google Takeout
  appends a `(N)` suffix to duplicate filenames), candidate rows are
  disambiguated using the audio file's probed duration (`duration_ms`) within a
  tight tolerance (`<= 1 s` auto-match via `CSV_DISAMBIGUATION_TOLERANCE`,
  guarded by embedded `artist` compatibility when present). Refuse to auto-match
  when no candidate falls within tolerance or multiple distinct releases tie.
- [x] **FR-05: Cached target library index for fast incremental `analyze`** —
  Added `--target-cache <FILE>` (stored outside all libraries via
  `ArtifactWriter`) and `--verify-target-hashes` to `music_organizer analyze`.
  Persists a versioned `TargetLibraryCache` keyed by
  `(rel_path, size_bytes, mtime)` so unchanged files in `--target-library` skip
  re-hashing and probing on incremental waves; rebuilds automatically on target
  root mismatch and fails fast on invalid schema/JSON or in-library cache paths.
- [x] **FR-06: One-command `import` workflow for routine purchases** — Added
  `music_organizer import` (`--source`, `--target-root`, `--work-dir`,
  `--apply`, `--unsorted-dir`, `--space-margin-mb`) chaining Stages 1–3 into a
  collision-free timestamped subfolder under `--work-dir` while sharing
  `<work-dir>/target_cache.json`. Defaults to a dry-run preview and stops
  cleanly (writing a starter `overrides.toml`) when collisions or `_Unsorted/`
  tracks are detected.
- [x] **FR-07: Safe, reversible quality upgrades (`--archive-replaced`)** —
  Added `--allow-quality-upgrades` on `plan` and `--archive-replaced <DIR>` on
  `execute` (also honoring explicit `select_winner` overrides in
  `overrides.toml`). Plans explicit `ReplaceOperation` entries for
  higher-quality same-format or cross-format upgrades; Stage 3 stages and
  BLAKE3-verifies the new track first, archives and verifies each superseded
  file into a separate non-overlapping archive folder before removing the
  original, and atomically renames the new track into place.
- [x] **FR-09: Optional workspace config file (`--config` for default paths)** —
  Added versioned `WorkspaceConfig` (`src/domain/config.rs`,
  `deny_unknown_fields`, `schema_version = 1`) and global `--config <FILE>` flag
  supplying default `target_root`, `work_dir`, and `space_margin_mb` values for
  `plan`, `execute`, and `import`. Explicit CLI flags always override config
  values (including default-valued `--space-margin-mb 100`), with zero implicit
  global config reads.
- [x] **FR-11: Prebuilt release packaging & custom Homebrew tap distribution** —
  Added MIT `LICENSE`, `Cargo.toml` package metadata, GitHub Actions release
  workflow (`.github/workflows/release.yml`) building `aarch64-apple-darwin` and
  `x86_64-apple-darwin` tarballs with `.sha256` checksums and a rendered
  `music_organizer.rb` formula (with optional automated tap push via
  `HOMEBREW_TAP_REPO` / `HOMEBREW_TAP_TOKEN`), plus Homebrew install and Finder
  Quick Action docs.

## Backlog / Future Feature Requests

- [ ] **FR-08: `_Unsorted/` re-organization command** — Add a command or mode
  that scans `_Unsorted/` inside `--target-root`, identifies tracks with newly
  populated `Artist`/`Album` tags (or matching `overrides.toml` entries), copies
  and verifies them into `<Artist>/<Album>/`, and removes or archives the
  `_Unsorted/` originals only after post-copy BLAKE3 verification succeeds.
- [ ] **FR-10: Actionable-only starter `overrides.toml`** — Omit already-placed
  tracks (missing only track number or title) from `--init-overrides` by default
  so starter files contain only `_Unsorted/`, collisions, and ambiguous playlist
  matches, with an opt-in `--include-placed-overrides` flag for the full output.
