# Running & Development

## Installation (macOS Homebrew)

For non-developer users or routine installs without a Rust toolchain, install
the prebuilt binary from your custom Homebrew tap once a release is published:

```bash
# First-time install
brew install sholder/holdertown/music_organizer

# Upgrade to the latest release
brew update && brew upgrade music_organizer
```

### Cutting a Release (Maintainers)

Releases are built automatically by
[`.github/workflows/release.yml`](../.github/workflows/release.yml) whenever a
`v*.*.*` tag is pushed:

1. Update `version` in [`Cargo.toml`](../Cargo.toml) (and run `cargo check` so
   `Cargo.lock` matches).

1. Commit the version bump, then tag and push:

   ```bash
   git tag v0.1.0
   git push origin main --tags
   ```

1. The workflow builds `aarch64-apple-darwin` and `x86_64-apple-darwin` release
   binaries on `macos-latest`, packages `.tar.gz` archives + `.sha256`
   checksums, renders `music_organizer.rb`, and attaches everything to the
   GitHub Release.

1. To auto-update your Homebrew tap repository on each tag, configure these
   GitHub Actions settings on `sholder/music_organizer`:

   - **Variable** `HOMEBREW_TAP_REPO`: `user/repo-name`
   - **Secret** `HOMEBREW_TAP_TOKEN`: fine-grained PAT with `contents: write` on
     the target repository
   - **Optional variables**: `HOMEBREW_TAP_BRANCH` (default `main`) and
     `HOMEBREW_TAP_FORMULA_PATH` (default `Formula/music_organizer.rb`)

### Optional macOS Finder Quick Action (No-Terminal Import)

You can wrap `music_organizer import` in a macOS Quick Action (Automator) or
Shortcut so right-clicking a downloaded album folder runs a preview import:

1. Open **Automator** → **New Document** → **Quick Action**.

1. Set **Workflow receives current** to `folders` in `Finder`.

1. Add a **Run Shell Script** action (`Pass input: as arguments`):

   ```bash
   TARGET="/Volumes/Music/UnifiedLibrary"
   WORK="$HOME/music_organizer_work"
   BIN="/opt/homebrew/bin/music_organizer"

   args=()
   for f in "$@"; do
     args+=(--source "$f")
   done

   "$BIN" import "${args[@]}" --target-root "$TARGET" --work-dir "$WORK"
   ```

1. Save as **Import to Music Library (Preview)**. Once comfortable, add
   `--apply` (it still stops cleanly for review on collisions or `_Unsorted/`
   tracks).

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

## Workspace Configuration (`--config`)

To avoid repeating common flags across `plan`, `execute`, and `import`, create
an optional TOML config file (for example, `./work/config.toml`):

```toml
schema_version = 1
target_root = "/path/to/UnifiedLibrary"
work_dir = "./work"
space_margin_mb = 100
```

All fields except `schema_version` are optional, and unknown keys are rejected.
Pass `--config <FILE>` before or after the subcommand; any explicit CLI flag
overrides the config value:

```bash
# Uses target_root, work_dir, and space_margin_mb from config.toml
music_organizer --config ./work/config.toml import --source ~/Downloads/album

# Override target_root for a one-off run
music_organizer --config ./work/config.toml import \
  --source ~/Downloads/album \
  --target-root /path/to/OtherLibrary
```

## Ongoing Library Workflows (Post-Migration)

Once your unified library is built, use a dedicated staging folder (for example,
`~/Downloads/music-inbox`) rather than pointing `--existing-library` at all of
`~/Downloads`, and write each import's artifacts into a fresh working directory
(such as `./work/wave2/`) so prior migration logs remain intact.

### 1. New Album Purchases or Batch Imports (Full Incremental Wave)

Use this when adding one or more newly purchased albums and you want full
cross-library deduplication and consistent `<Artist>/` folder casing:

```bash
# Stage 1: Catalog new downloads alongside the existing unified library
just run-release analyze \
  --existing-library ~/Downloads/music-inbox \
  --target-library /path/to/UnifiedLibrary \
  --output ./work/wave2/analysis.json \
  --report ./work/wave2/analysis_report.md

# Stage 2: Plan (skips exact duplicates and preserves existing folder casing)
just run-release plan \
  --analysis ./work/wave2/analysis.json \
  --target-root /path/to/UnifiedLibrary \
  --output ./work/wave2/plan.json \
  --report ./work/wave2/plan_report.md

# Stage 3: Dry-run first, then re-run without --dry-run
just run-release execute \
  --plan ./work/wave2/plan.json \
  --dry-run \
  --log ./work/wave2/execution_log.jsonl \
  --report ./work/wave2/execution_report.md
```

This copies tagged audio and album art (`cover.jpg`, etc.) into
`<Artist>/<Album>/`, skips exact duplicate hashes already in the target library,
and leaves `~/Downloads/music-inbox` read-only so you can delete it after
verifying the run.

### 2. Quick Single-Album Import (`import` Command or Fast Path)

For routine purchases, `music_organizer import` chains Stages 1–3 into a
timestamped subfolder under `--work-dir`, shares `target_cache.json` across
runs, defaults to a dry-run preview, and stops cleanly (writing starter
`overrides.toml`) if collisions or `_Unsorted/` tracks are detected:

```bash
# Dry-run preview (default)
just run-release import \
  --source ~/Downloads/music-inbox \
  --target-root /path/to/UnifiedLibrary \
  --work-dir ./work

# Apply once preview is clean
just run-release import \
  --source ~/Downloads/music-inbox \
  --target-root /path/to/UnifiedLibrary \
  --work-dir ./work \
  --apply
```

Alternatively, passing `--target-library` re-hashes only new or changed files
when paired with `--target-cache`. If you omit `--target-library` in Stage 1
while still pointing Stage 2 `--target-root` at `/path/to/UnifiedLibrary`:

- Stage 1 only hashes the new staging folder and finishes in milliseconds.
- Stage 3 pre-flight still refuses to overwrite any existing file whose hash
  differs (`DestinationHashConflict`) and skips exact matches at the same path.
- **Tradeoff**: You do not get cross-library duplicate detection or automatic
  folder-casing reuse, so check `plan_report.md` before executing to confirm the
  `<Artist>` folder spelling matches your existing library.

### 3. Upgrading Existing Tracks to Higher Quality (e.g., FLAC or 320 kbps)

Stage 3 (`execute`) is strictly additive and never overwrites or deletes files
already in the unified library:

- **Same format and path** (e.g., new 320 kbps `.mp3` replacing a 128 kbps
  `.mp3`): `plan_report.md` will rank the higher-bitrate file as winner, but
  `execute` will fail pre-flight with `DestinationHashConflict` rather than
  overwriting. Back up or remove the old lower-bitrate file from the unified
  library first, then run `execute`.
- **New format** (e.g., `.flac` replacing `.mp3`): `plan_report.md` will report
  a cross-format collision. Because `execute` never deletes existing target
  files, remove the old `.mp3` files manually if you only want to keep the
  `.flac` copies.

### 4. Cleaning Up `_Unsorted/` Tracks Later

Because `music_organizer` never modifies audio file bytes or embedded tags:

1. Move tracks you want to organize out of `_Unsorted/` into a staging folder
   (or tag them with a dedicated tagger such as MusicBrainz Picard or Kid3).
1. Run the incremental wave above to copy them into `<Artist>/<Album>/`.
1. Remove the old copies from `_Unsorted/` once verified.

### 5. Future YouTube Music Takeout Exports or Playlist Refreshes

Run the full incremental wave above with `--takeout /path/to/NewTakeout` and
`--target-library /path/to/UnifiedLibrary` (adding `--use-takeout-csv` and
`--overrides` if needed). Already-migrated tracks are skipped, new tracks are
copied, and `.m3u8` playlists are regenerated.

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
