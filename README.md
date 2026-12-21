# Music Organizer

`music_organizer` is a Rust CLI tool for consolidating Google Takeout YouTube
Music exports and existing `<Album>/` libraries into a unified, cross-platform
`<Artist>/<Album>/` music library with offline `.m3u8` playlists—strictly
without modifying source files or embedded audio tags.

Inspired by my buddy Keith and [music.openwith.app](https://music.openwith.app).

## Three-Stage Workflow

1. **Stage 1 (`analyze`)**: Read-only scan across Takeout folders and existing
   libraries; computes BLAKE3 hashes, probes embedded audio tags, parses Takeout
   CSVs, and writes `analysis.json` + `analysis_report.md`.
1. **Stage 2 (`plan`)**: Pure planning pass performing exact deduplication,
   quality-ranked collision resolution, optional `--use-takeout-csv` tag
   fallback, manual `overrides.toml` review (`--init-overrides`), and offline
   playlist matching; writes `plan.json` + `plan_report.md`.
1. **Stage 3 (`execute`)**: Zero-write pre-flight verification (with `--dry-run`
   and live progress), atomic bit-for-bit verified copies with post-sync disk
   re-read hashing, atomic `.m3u8` playlist generation, JSONL audit logging, and
   `execution_report.md` with phase timings.

## Tooling & Documentation

`cargo` is the primary tool for Rust build and dependency management, with
`just` orchestrating common development, formatting, linting, testing, and
Docker Sandbox workflows.

- [Product Requirements (PRD)](docs/PRD.md): Scope, three-stage workflow, and
  functional requirements.
- [Design Document](docs/design_doc.md): Architecture, domain models, and module
  responsibilities.
- [Current Work](docs/current_work.md): Project status, completed milestones,
  and unit/integration test counts.
- [Running & Development](docs/running.md): Prerequisites, Homebrew install, CLI
  usage examples, `just` recipes, and Docker Sandbox (`sbx`) usage.

## Installation (macOS)

Once a release tag is published and your Homebrew tap is configured:

```bash
brew install sholder/holdertown/music_organizer
```

See [Running & Development](docs/running.md#installation-macos-homebrew) for
zero-build installation, release publishing, and optional macOS Finder Quick
Action setup.

## Safety & License

Always keep a backup of your music library before running `execute` or
`import --apply`. Licensed under the [MIT License](LICENSE).
