# Current Work

## Project Status

- **Active Phase**: All planned phases complete (Phases 0–6 & Stage 2 Usability
  FRs `FR-01`–`FR-03`)
- **Unit Tests**: `127 passed; 0 failed` (`src/lib.rs`), plus
  `22 passed; 0 failed` integration tests (`tests/cli_smoke.rs`,
  `tests/stage1_analyze.rs`, `tests/stage2_plan.rs`, `tests/stage3_execute.rs`,
  `tests/e2e_hardening.rs`, `tests/write_boundary_audit.rs`) via `just test`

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

## Backlog / Future Feature Requests

- [ ] **FR-04: Duration-based Takeout CSV disambiguation in `plan`** — Extend
  `--use-takeout-csv` in `music_organizer plan` so that when multiple rows in
  `music uploads metadata.csv` share a normalized title (or when Google Takeout
  appends a `(N)` suffix to duplicate filenames), candidate rows are
  disambiguated using the audio file's probed duration (`duration_ms`) within a
  tight tolerance (e.g., `<= 1 s` auto-match, guarded by embedded `artist`
  compatibility when present). This handles untagged live recordings, covers,
  and generic `Track NN` rips whose CSV entries carry millisecond-accurate
  durations without conflating distinct releases or different artists.
