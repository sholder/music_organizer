# Design Document: `music_organizer`

## 1. Overview

`music_organizer` is a single-binary Rust CLI tool (Edition 2024) that
consolidates extracted YouTube Music Google Takeout exports and an existing
`<Album>/` music library into a unified, cross-platform `<Artist>/<Album>/`
library with portable `.m3u8` playlists.

Product scope and user-facing requirements are defined in the
[Product Requirements Document (PRD)](PRD.md). This document specifies the
system architecture, CLI surface, domain models, persistence schemas, core
algorithms, safety invariants, dependency choices, and phased TDD roadmap.

## 2. High-Level Architecture

The system enforces a strict **three-stage unidirectional pipeline** separating
read-only inspection, deterministic planning, and verified destination writes:

```mermaid
flowchart LR
    T["Takeout Exports (RO)"] --> S1["Stage 1: analyze"]
    E["Existing Album Library (RO)"] --> S1
    U0["Existing Unified Target (RO, optional)"] --> S1

    S1 --> AJSON["analysis.json (v1)"]
    S1 --> AREP["analysis_report.md"]

    AJSON --> S2["Stage 2: plan"]
    OVR["overrides.toml (optional)"] --> S2

    S2 --> PJSON["plan.json (v1)"]
    S2 --> PREP["plan_report.md"]

    PJSON --> S3["Stage 3: execute"]
    S3 --> U1["Unified Library (<Artist>/<Album>/ & Playlists/*.m3u8)"]
    S3 --> ELOG["execution_log.jsonl & execution_report.md"]
```

### Architectural Principles

- **Pure Core, Thin I/O Shell**: Domain models, path sanitization, metadata
  inference, deduplication, collision ranking, and playlist matching live in
  pure library modules with zero direct filesystem dependencies. Read-only
  filesystem adapters (`src/io/`) and artifact output
  (`src/io/artifact_writer.rs`) are cleanly separated from music-library writes
  (`src/stages/execute/writer.rs`).
- **Strong Domain Types**: External primitives (timestamps, hex hashes, relative
  paths, YouTube video IDs, track/disc numbers) are validated and parsed into
  typed domain objects at ingestion boundaries. Internal interfaces never pass
  untyped `HashMap<String, String>` bags.
- **Auditable Write Boundary (Compiler + Test Enforced)**: All music-library
  writes (audio files, album art, `.m3u8` playlists) live in a single
  module-private `LibraryWriter` inside `src/stages/execute/writer.rs` that
  Stages 1 and 2 cannot import or invoke. An automated source-audit test
  verifies that no other production code performs filesystem mutations or calls
  `lofty` tag-writing APIs.
- **Deterministic Outputs**: All file walks, duplicate groups, collision tie
  breakers, and JSON collections are stably sorted so identical inputs produce
  byte-for-byte reproducible plans.

## 3. CLI Interface Specification

`music_organizer` exposes a single executable with three subcommands parsed via
`clap`:

### 3.1 `music_organizer analyze`

Scans all configured read-only roots and writes the versioned analysis catalog
and human-readable summary report.

```bash
music_organizer analyze \
  --takeout <DIR> [--takeout <DIR> ...] \
  [--existing-library <DIR> ...] \
  [--target-library <DIR>] \
  [--output analysis.json] \
  [--report analysis_report.md]
```

- At least one `--takeout` or `--existing-library` path is required.
- `--target-library` is optional; when provided and existing, Stage 1 catalogs
  its current audio and album art files so Stage 2 skips already-present files
  and guards against unexpected collisions.

### 3.2 `music_organizer plan`

Reads `analysis.json` plus optional `overrides.toml` and computes a
deterministic execution plan for `--target-root`.

```bash
music_organizer plan \
  --analysis analysis.json \
  --target-root <DIR> \
  [--overrides overrides.toml] \
  [--unsorted-dir _Unsorted] \
  [--use-takeout-csv] \
  [--init-overrides overrides.toml] \
  [--output plan.json] \
  [--report plan_report.md]
```

- `--use-takeout-csv` (optional) fills missing embedded tags (`artist`, `album`,
  `title`) on Takeout-originated audio files from exact companion CSV matches
  (`overrides.toml` > embedded tags > `CompanionCsv`).
- `--init-overrides <FILE>` (optional) writes a commented starter TOML file
  pre-populated with missing-tag files (separated into unsorted vs. placed
  sections), non-identical collisions, and actionable ambiguous playlist matches
  (omitting streaming-only unresolved `Video ID`s, which remain in `plan.json`).
  Refuses to overwrite an existing file to protect prior manual edits.

### 3.3 `music_organizer execute`

Executes a Stage 2 plan against the target drive with pre-flight verification,
hash-verified atomic copies, and real-time stdout progress.

```bash
music_organizer execute \
  --plan plan.json \
  [--dry-run] \
  [--space-margin-mb 100] \
  [--log execution_log.jsonl] \
  [--report execution_report.md]
```

- Real-time stdout status per processed item follows repository conventions:
  `[SUCCESS] <relative_target_path>` or `[FAILURE] <relative_target_path>`.
- **Exit codes**:
  - `0`: All planned operations succeeded (or were skipped as already verified).
  - `1`: Pre-flight check failed, or one or more file operations failed during
    continue-on-error execution.
  - `2`: Invalid CLI arguments, unreadable input artifact, unsupported schema
    version, or invalid `overrides.toml`.

## 4. Crate & Module Structure

The root package in [Cargo.toml](../Cargo.toml) provides a library
(`src/lib.rs`) for clean modular boundaries and integration testing, plus a thin
binary entrypoint ([src/main.rs](../src/main.rs)):

```text
src/
├── main.rs              # CLI bootstrap, error formatting, exit code handling
├── lib.rs               # Public module exports
├── cli.rs               # clap definitions & validated command structs
├── domain/
│   ├── mod.rs
│   ├── ids.rs           # ContentHash, VideoId, SourceRootId, RelativePath
│   ├── time.rs          # Typed UTC Timestamp & TrackDuration (std::time::Duration)
│   ├── audio.rs         # AudioFormat, QualityTier, AudioTags, AudioProperties
│   ├── source.rs        # SourceRole, FileKind, AudioFileRecord, AlbumArtRecord
│   ├── playlist.rs      # PlaylistRecord, PlaylistEntry, TakeoutMetadataEntry
│   ├── analysis.rs      # AnalysisCatalog (schema v1)
│   ├── overrides.rs     # OverridesConfig (overrides.toml schema)
│   ├── plan.rs          # MigrationPlan (schema v1), CopyOperation, Collision
│   └── execution.rs     # ExecutionOutcome, ExecutionEvent, ExecutionSummary
├── sanitize.rs          # Cross-platform path sanitizer & CaseFoldedPath index
├── inference.rs         # Context-based tag suggestion engine (read-only)
├── matching.rs          # Offline Video ID index & playlist track matcher
├── report.rs            # Markdown renderers for Stage 1/2/3 reports
├── io/
│   ├── mod.rs
│   ├── scanner.rs         # Read-only WalkDir discovery & file classifier
│   ├── hasher.rs          # Read-only streaming BLAKE3 hasher (64 KiB buffer)
│   ├── audio_probe.rs     # Read-only lofty tag & audio property extractor
│   ├── csv_parser.rs      # Read-only Takeout playlist & metadata CSV parser
│   ├── disk_space.rs      # Read-only volume free-space query (fs4)
│   └── artifact_writer.rs # Restricted JSON/TOML/Markdown/JSONL artifact writer
└── stages/
    ├── mod.rs
    ├── analyze.rs         # Stage 1 orchestration (read-only on music roots)
    ├── plan.rs            # Stage 2 pure planning orchestration
    └── execute/
        ├── mod.rs         # Stage 3 pre-flight & continue-on-error executor
        └── writer.rs      # Module-private LibraryWriter (sole music writer)
```

An automated integration test (`tests/write_boundary_audit.rs`) statically
audits `src/` on every `cargo test` run to verify the write boundary holds.

## 5. Domain Model & Data Schemas

### 5.1 Core Value Objects (`src/domain/ids.rs`, `time.rs`, `audio.rs`)

- `ContentHash([u8; 32])`: Fixed-size BLAKE3 digest; validates 64-character
  lowercase hex during deserialization.
- `VideoId(String)`: Validated non-empty trimmed YouTube video identifier.
- `Timestamp(chrono::DateTime<chrono::Utc>)`: Typed UTC instant parsed from RFC
  3339 / ISO 8601 strings at ingress (`Playlist Video Creation Timestamp`,
  artifact generation times).
- `TrackDuration(std::time::Duration)`: Non-negative millisecond-normalized
  track duration parsed at ingress (`lofty` `FileProperties::duration` and
  Takeout `Duration` strings), serializing as integer `duration_ms` at JSON
  boundaries.
- `RelativePath(String)`: Validated relative path normalized to forward slashes
  (`/`), rejecting leading slashes, NUL bytes, and `..` traversal components.
- `TrackNumber(NonZeroU16)` and `DiscNumber(NonZeroU16)`: Prevent zero/negative
  track or disc values from leaking into filename formatting.
- `AudioFormat`: Enum `{ Mp3, Flac, M4a, Aac, Ogg, Opus, Wav }` with
  `quality_tier(&self) -> QualityTier` (`Lossless` for `Flac`/`Wav`, `Lossy` for
  others) and canonical lowercase extension mapping.
- `AudioProperties`: `format`, `bitrate_kbps: Option<u32>`,
  `sample_rate_hz: Option<u32>`, `bit_depth: Option<u8>`,
  `duration: Option<TrackDuration>` (serialized as `duration_ms`).
- `AudioTags`: `album_artist: Option<String>`, `artist: Option<String>`,
  `album: Option<String>`, `title: Option<String>`,
  `track_number: Option<TrackNumber>`, `disc_number: Option<DiscNumber>`,
  `total_discs: Option<u16>`, `is_compilation: bool`.

### 5.2 Persistence Artifacts & Schema Versioning

All JSON artifacts include a top-level `schema_version: u32` (initially `1`).
Readers reject any mismatched version with a clear error message.

#### `analysis.json` (`AnalysisCatalog`)

- `schema_version: 1`
- `created_at: Timestamp`
- `roots: Vec<SourceRoot>` (`id`, `role`, `root_path`)
- `audio_files: Vec<AudioFileRecord>` (`root_id`, `rel_path`, `size_bytes`,
  `content_hash`, `properties`, `tags`, `parent_folder_name`,
  `original_filename`)
- `album_art: Vec<AlbumArtRecord>` (`root_id`, `rel_path`, `album_folder_rel`,
  `size_bytes`, `content_hash`, `extension`)
- `playlists: Vec<PlaylistRecord>` (`root_id`, `rel_path`, `playlist_name`,
  `entries: Vec<PlaylistEntry>`)
- `takeout_metadata: Vec<TakeoutMetadataEntry>` (`source_csv_rel`,
  `video_id: Option<VideoId>`, `title`, `album`, `artists: Vec<String>`,
  `duration: Option<TrackDuration>`)
- `ignored_summary: IgnoredSummary` (counts by extension/category and total
  bytes)
- `errors: Vec<AnalysisError>` (corrupt/unreadable audio files, malformed CSV
  rows, I/O errors)

#### `plan.json` (`MigrationPlan`)

- `schema_version: 1`
- `created_at: Timestamp`
- `analysis_created_at: Timestamp`
- `target_root: PathBuf`
- `copy_operations: Vec<CopyOperation>` (`kind: Audio | AlbumArt`,
  `source_path`, `source_size_bytes`, `source_hash`, `target_rel_path`)
- `skipped_exact_duplicates: Vec<SkippedDuplicate>` (`canonical_target_rel`,
  `content_hash`, `skipped_sources: Vec<PathBuf>`)
- `already_in_target: Vec<AlreadyPresentRecord>` (`target_rel_path`,
  `content_hash`, `matching_sources: Vec<PathBuf>`)
- `collisions: Vec<CollisionRecord>` (`collision_id`,
  `reason: SamePath | CrossFormatTrack`, `target_rel_path`, `winner`, `losers`,
  `overridden: bool`)
- `missing_tag_records: Vec<MissingTagRecord>` (`source_path`, `content_hash`,
  `missing_fields`, `existing_tags`, `inferred_suggestions`,
  `planned_target_rel`, `routed_to_unsorted: bool`)
- `playlists: Vec<PlannedPlaylist>` (`playlist_name`, `target_rel_path`,
  `matched_entries`, `unmatched_entries`, `unresolved_video_ids`,
  `ambiguous_entries`)
- `summary: PlanSummary` (total files to copy, total bytes to copy, duplicate
  counts, collision counts, missing-tag counts, playlist match totals)

#### `overrides.toml` (`OverridesConfig`)

All structs use `#[serde(deny_unknown_fields)]` so typos in manual edits fail
immediately with line/key context rather than silently doing nothing.

```toml
schema_version = 1

# Override placement metadata for files missing embedded tags (audio bytes
# remain strictly unmodified). Keyed by source content_hash.
[[metadata_overrides]]
content_hash = "0123456789abcdef..."
album_artist = "Pink Floyd"
artist = "Pink Floyd"
album = "Wish You Were Here"
title = "Shine On You Crazy Diamond"
track_number = 1
disc_number = 1

# Override automatic winner selection for a non-identical collision.
# resolution = "select_winner" | "keep_both"
[[collision_overrides]]
collision_id = "col-0001"
resolution = "select_winner"
winner_hash = "fedcba9876543210..."

# Manually map an unresolved or ambiguous playlist Video ID to a track.
[[playlist_overrides]]
video_id = "zPUA2RB6EOg"
target_rel_path = "Artist/Album/01 - Song.mp3"

# Explicitly exclude specific source files (by content hash) or playlists.
[exclusions]
content_hashes = []
playlist_names = []
```

#### `execution_log.jsonl`

Append-only newline-delimited JSON flushed after each processed file so an
interrupted Stage 3 run preserves an accurate audit trail up to the last
completed copy.

## 6. Core Algorithms & Design Details

### 6.1 Stage 1: Discovery, Classification & Probing

1. **Deterministic Traversal**: Walk each root using `walkdir::WalkDir` sorted
   lexicographically by filename (`sort_by_file_name`) without following
   symlinks by default (avoiding cycles; symlinks are logged in
   `ignored_summary` / `errors`).
1. **Classification Rules**:
   - Extension match (case-insensitive) for audio formats: `mp3`, `flac`, `m4a`,
     `aac`, `ogg`, `opus`, `wav`, plus read-only `lofty` magic-byte fallback for
     extensionless files (catching Takeout uploads exported without `.mp3`).
   - Album art (`jpg`, `jpeg`, `png`): classified as `AlbumArt` only when inside
     a directory that also contains at least one audio file (so stray Takeout
     HTML assets are ignored rather than copied).
   - CSV files: inspect filename and header row:
     - Companion metadata CSVs: normalized filename matches
       `music library songs.csv`, `music-library-songs.csv`,
       `music uploads metadata.csv`, or `music-uploads-metadata.csv`, or header
       contains `Song Title` + (`Album Title` or `Artist Name 1`).
     - Playlist CSVs: header contains `Video ID` and
       `Playlist Video Creation Timestamp` (either on row 1, or after an
       optional Takeout playlist-metadata prelude separated by a blank line).
   - All other files (`.html`, `.json`, `.txt`, `.DS_Store`, macOS AppleDouble
     `._*` sidecars, etc.): counted in `ignored_summary` and excluded from
     copying.
1. **Streaming Hashing (`blake3`)**: Read files in 64 KiB chunks to compute the
   256-bit `ContentHash` with constant memory regardless of file size.
1. **Audio Probing (`lofty`)**: Open read-only via `lofty::probe::Probe`,
   extract `primary_tag()` (falling back to `first_tag()`), read standard tag
   items (`ItemKey::AlbumArtist`, `TrackArtist`, `AlbumTitle`, `TrackTitle`,
   `TrackNumber`, `DiscNumber`, `DiscTotal`, `FlagCompilation`), and read
   `FileProperties` (`audio_bitrate` falling back to `overall_bitrate`,
   `sample_rate`, `bit_depth`, `duration`). Errors are captured as
   `AnalysisError` entries so one corrupt file never aborts analysis.

### 6.2 Stage 2: Metadata Resolution & Context-Based Inference

For each unique audio file:

1. **Effective Placement Metadata**: Start from embedded `AudioTags`, then apply
   any matching `metadata_overrides` entry (keyed by `ContentHash`).
1. **Missing-Tag Detection & Suggestion Inference**:
   - Identify missing core fields (`artist`/`album_artist`, `album`, `title`,
     `track_number`). Note that `missing_tag_records` always tracks files whose
     *embedded* tags are incomplete (even if overridden in `overrides.toml`,
     noting whether an override supplied placement), because the audio bytes
     themselves remain unmodified.
   - Infer suggested values strictly for reporting and starter-override
     generation, in priority order:
     1. **Companion Takeout CSV correlation**: match normalized filename stem
        against `music uploads metadata.csv` / `music library songs.csv`.
     1. **Parent `<Album>/` folder context** (for `ExistingLibrary` sources):
        infer `album` from parent directory name (and `artist` + `album` if the
        folder follows `Artist - Album`).
     1. **Filename pattern parser** (pure Rust, ordered specific-to-general):
        - `<Disc>-<Track> - <Title>` (e.g., `1-02 - Song.mp3`)
        - `<Track> - <Artist> - <Title>`
        - `<Track> - <Title>` or `<Track>. <Title>` or `<Track> <Title>`
        - `<Artist> - <Title>`
   - Each suggested field carries its `InferenceSource` provenance so the user
     can judge reliability in `plan_report.md`.

### 6.3 Target Path Formatting & Cross-Platform Sanitization

1. **Folder Selection**:
   - `<Artist>` priority: effective `album_artist` -> `"Various Artists"` (when
     `is_compilation` is true) -> effective `artist`.
   - `<Album>`: effective `album`.
   - If either `<Artist>` or `<Album>` is still missing after overrides, route
     the file to `<unsorted_dir>/` (preserving parent folder hint as
     `<unsorted_dir>/<SanitizedParent>/<Filename>` when originating from an
     existing `<Album>/` folder, or `<unsorted_dir>/<Filename>` otherwise).
   - **Split-Compilation Advisory**: If tracks originating from the same
     `ExistingLibrary` `<Album>/` folder resolve to multiple distinct `<Artist>`
     folders (without `Album Artist` or `is_compilation`), emit an advisory in
     `plan_report.md` suggesting a `Various Artists` or `album_artist` override
     rather than guessing blindly (preventing false merges on generic album
     titles like `Greatest Hits`).
1. **Filename Formatting**:
   - Multi-disc album (any track in the album has `disc_number > 1` or
     `total_discs > 1`): `{disc}-{track:02} - {title}.{ext}`.
   - Single-disc album with track number and title: `{track:02} - {title}.{ext}`
     (expanding to 3 digits if an album has `>= 100` tracks).
   - Title present without track number: `{title}.{ext}`.
   - Missing title: sanitized original filename stem + canonical lowercase
     `.{ext}`.
1. **Cross-Platform Sanitization (`src/sanitize.rs`)**:
   - Normalize strings to Unicode NFC (`unicode-normalization`).
   - Replace illegal characters (`< > : " / \ | ? *` and non-tab control chars
     `0x00..=0x1F`, `0x7F`) with `_`, collapse consecutive whitespace (including
     tabs) to a single space, and trim leading/trailing spaces and trailing dots
     `.`.
   - Prefix/suffix Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`,
     `COM1`–`COM9`, `LPT1`–`LPT9`, matched case-insensitively on stem) with `_`.
   - Truncate individual segments safely on UTF-8 char boundaries to at most 200
     bytes (preserving `.{ext}` for filenames) to avoid filesystem path limits.
   - Reject empty sanitized segments by substituting `_`.
1. **Case-Insensitive Directory & File Guard**:
   - Track canonical casing for every directory segment using a case-folded key
     (`CaseFoldedPath`), resolving minor casing variations across tracks of the
     same artist/album (e.g., `Back In Black` vs. `Back in Black`) by preferring
     existing unified target casing, then most-frequent casing, then
     lexicographical order.
   - Any two distinct files that still collide on case-folded final path enter
     the collision resolution pipeline.

### 6.4 Deduplication & Collision Resolution

1. **Exact Content-Hash Deduplication**:
   - Group all audio files by `ContentHash`.
   - If a copy already exists in `SourceRole::ExistingUnifiedTarget`, record the
     entry in `already_in_target` and emit no copy operation.
   - Otherwise, select one canonical source (`ExistingLibrary` >
     `TakeoutExport`, then lexicographical `(root_id, rel_path)`) and record
     remaining copies in `skipped_exact_duplicates`.
1. **Non-Identical Collisions**:
   - Detect two classes of non-identical collisions among distinct hashes:
     - `SamePath`: two files map to the same case-folded destination path.
     - `CrossFormatTrack`: two files in the same `<Artist>/<Album>/` folder have
       identical normalized stem (same track/disc/title) differing only by audio
       extension (e.g., `.flac` vs. `.mp3`).
   - Rank candidates deterministically via a total `Ord` tuple:
     1. `QualityTier::Lossless` > `QualityTier::Lossy`
     1. Higher `bitrate_kbps` (or `sample_rate_hz`, then `bit_depth`)
     1. `ExistingUnifiedTarget` > `ExistingLibrary` > `TakeoutExport`
     1. Higher count of populated embedded core tags
     1. Lexicographical `(root_id, rel_path)`
   - Assign a stable `collision_id` derived from the sorted candidate hashes so
     user overrides in `overrides.toml` remain stable across re-runs.
   - Apply any matching `collision_overrides` (`select_winner` or `keep_both`,
     where `keep_both` appends `(2)`, `(3)`, etc. before `.{ext}` for same-path
     losers).
1. **Album Art Mapping**:
   - Associate each `AlbumArtRecord` in an `ExistingLibrary` album folder with
     the destination `<Artist>/<Album>/` directory (or directories) receiving
     audio tracks from that folder.
   - Deduplicate identical art hashes per destination album directory and keep
     sanitized cover filenames (e.g., `cover.jpg`, `folder.jpg`).

### 6.5 Offline Playlist Resolution & `.m3u8` Planning

1. **Takeout Metadata Index**:
   - Merge all parsed `TakeoutMetadataEntry` records across all Takeout folders
     into an in-memory index keyed by `VideoId`.
   - Support flexible Takeout CSV column layouts (multiple `Artist Name 1`,
     `Artist Name 2`, ... columns joined or preserved as primary + featured
     artists).
1. **Entry Resolution (per Playlist CSV row)**:
   - Step 1: Check `playlist_overrides` by `VideoId`.
   - Step 2: Lookup `VideoId` in the offline Takeout metadata index. If absent,
     classify as `UnresolvedVideoId`.
   - Step 3: Match resolved `(title, album, artists)` against planned audio
     targets using normalized strings (NFC, lowercase, collapsed whitespace,
     trimmed punctuation):
     - **Pass A (Strict)**: exact normalized `(title, primary_artist, album)`.
     - **Pass B (Relaxed Album)**: exact normalized `(title, primary_artist)`
       accepted only if it identifies exactly one planned track.
     - If multiple tracks tie -> `AmbiguousMatch` (reported with candidates for
       manual override).
     - If zero tracks match -> `UnmatchedLocal` (typically streaming-only tracks
       not present in local uploads/library).
1. **Playlist Output Format**:
   - Planned destination: `Playlists/<SanitizedPlaylistName>.m3u8`.
   - Contents: UTF-8 (no BOM), `#EXTM3U` header, optional
     `#EXTINF:<duration_secs>,<Artist> - <Title>`, and forward-slash relative
     path `../<Artist>/<Album>/<Filename>`.

### 6.6 Stage 3: Pre-Flight, Atomic Copy & Verification

1. **Pre-Flight Phase (Zero Writes)**:
   - Validate `plan.json` (`schema_version == 1`) and verify `target_root` is
     writable (or its parent exists so `target_root` can be created).
   - Inspect each planned destination path:
     - If destination exists and its BLAKE3 hash equals `source_hash` -> mark as
       `SkippedAlreadyPresent` (counted out of required free space).
     - If destination exists and its BLAKE3 hash differs -> fail pre-flight with
       explicit conflict error (refuse to overwrite foreign files).
   - Check available disk space on the destination volume via `fs4` against
     `remaining_bytes + (space_margin_mb * 1024 * 1024)`.
   - Verify every remaining planned source file still exists, matches
     `source_size_bytes`, and matches `source_hash` (preventing stale/drifted
     sources from being copied), emitting periodic stdout progress updates so
     large libraries never appear silent.
   - If `--dry-run` is set, emit summary (including elapsed time) and exit `0`
     here without writing.
1. **Execution Phase (Continue-on-Error)**:
   - For each remaining `CopyOperation`:
     1. Ensure parent directory exists (`create_dir_all`).
     1. Create a temporary sibling file in the same destination directory
        (`.music_organizer.tmp.<short_hash>.part`) so the final rename is an
        atomic same-filesystem operation.
     1. Stream source -> temp file (64 KiB chunks) while hashing the source
        bytes inline; verify `streamed_source_hash == planned_source_hash`.
     1. Flush and call `sync_data()` on the temp file, then close it.
     1. Re-open the temp file from the external drive, stream-hash it, and
        assert `dest_hash == planned_source_hash` (catching silent
        external-drive write corruption).
     1. Atomically `fs::rename(temp_path, final_path)`.
     1. On failure at any step: best-effort remove `temp_path`, append failure
        event to `execution_log.jsonl`, print `[FAILURE] <target_rel_path>`, and
        continue to the next item.
     1. On success: append success event to `execution_log.jsonl` and print
        `[SUCCESS] <target_rel_path>`.
   - For each `PlannedPlaylist`: write UTF-8 `.m3u8` via temp sibling file ->
     `sync_data()` -> `fs::rename`, logging and printing `[SUCCESS]` or
     `[FAILURE]`.
1. **Finalization**:
   - Write `execution_report.md` summarizing copied, skipped-already-present,
     playlists written, failed items, and wall-clock stage timings
     (`Pre-Flight`, `File Copies & Verification`, `Playlist Generation`, and
     `Total`).
   - Return exit code `1` if any operation failed, otherwise `0`.

### 6.7 Auditable Write Boundary & Read-Only Enforcement

To make it trivial to inspect and verify that **only** `execute` ever writes
audio, album art, or playlist files—and that audio tags are never modified—the
codebase enforces three complementary layers:

1. **Module-Private `LibraryWriter` (`src/stages/execute/writer.rs`)**:
   - All music-library mutations (`create_dir_all`, atomic temp-file copy with
     disk re-read BLAKE3 verification, atomic `.m3u8` writes) are encapsulated
     in a `LibraryWriter` struct private to `src/stages/execute/`.
   - Because Rust's visibility rules prevent `stages::analyze`, `stages::plan`,
     or `src/io/` from naming or constructing `LibraryWriter`, inspecting every
     line of code that can write to the music library requires auditing only
     this single file.
   - As runtime defense-in-depth, `LibraryWriter::new` refuses any `target_root`
     that equals or is nested inside a configured read-only source root.
1. **Extension-Restricted `ArtifactWriter` (`src/io/artifact_writer.rs`)**:
   - Stage 1, 2, and 3 non-music outputs (`analysis.json`, `plan.json`,
     `overrides.toml`, `*_report.md`, `execution_log.jsonl`) go through a small,
     dedicated `ArtifactWriter` exposing only typed text/JSON/TOML write
     methods.
   - `ArtifactWriter` rejects audio/image/playlist extensions and refuses paths
     nested inside any scanned source root.
1. **Automated Source-Audit Test (`tests/write_boundary_audit.rs`)**:
   - Runs as part of `cargo test` (`just test`) and scans all non-test
     production Rust code under `src/` (excluding `#[cfg(test)]` sections).
   - Fails the test suite if any filesystem-mutating API (`File::create`,
     `File::create_new`, `fs::write`, `fs::copy`, `fs::rename`, `fs::remove_*`,
     `fs::create_dir*`, `OpenOptions` with `.write`/`.create`/`.append`) appears
     outside `src/stages/execute/writer.rs` and `src/io/artifact_writer.rs`.
   - Fails the test suite if any `lofty` tag-mutation API (`save_to`,
     `save_to_path`, `write_to`, `remove_from_path`) appears anywhere in
     production `src/`.

## 7. Performance & Memory Characteristics

- **Streaming I/O**: Both BLAKE3 hashing and file copying operate on fixed 64
  KiB buffers, keeping memory independent of individual audio file sizes.
- **Metadata Footprint**: For 50,000 tracks, `AnalysisCatalog` and
  `MigrationPlan` hold ~50–100 MB in memory and serialize to ~30–50 MB of JSON,
  parsing in well under one second in release builds.
- **Hashing Throughput**: BLAKE3 runs at multiple GB/s on modern CPUs, so Stage
  1 and Stage 3 remain I/O-bound by disk speed rather than CPU-bound.

## 8. Dependencies

Per repository rules, dependencies will be added using `cargo add` (respecting
the 7-day publish-age cooldown in [`.cargo/config.toml`](../.cargo/config.toml))
once approved before implementation begins:

| Crate                   | Purpose                                               |
| ----------------------- | ----------------------------------------------------- |
| `clap` (`derive`)       | CLI subcommand and argument parsing                   |
| `serde` (`derive`)      | Typed serialization/deserialization                   |
| `serde_json`            | `analysis.json`, `plan.json`, `execution_log.jsonl`   |
| `toml`                  | Human-editable `overrides.toml` parsing & generation  |
| `chrono` (`serde`)      | Typed UTC `Timestamp` domain objects                  |
| `blake3`                | Fast streaming 256-bit content hashing & verification |
| `lofty`                 | Read-only audio tag & audio property extraction       |
| `csv`                   | Takeout playlist & companion metadata CSV parsing     |
| `walkdir`               | Deterministic recursive directory scanning            |
| `unicode-normalization` | Unicode NFC normalization for paths & matching        |
| `fs4`                   | Cross-platform free disk space pre-flight checks      |
| `thiserror`             | Structured domain & I/O error enums                   |
| `tempfile` (dev)        | Isolated temporary directories for hermetic tests     |

Exact commands to run when starting Phase 2:

```bash
cargo add clap --features derive
cargo add serde --features derive
cargo add serde_json toml blake3 lofty csv walkdir unicode-normalization fs4 thiserror
cargo add chrono --features serde
cargo add --dev tempfile
```

## 9. Testing Strategy & Implementation Roadmap

All implementation follows **red/green TDD** with hermetic tests (no reliance on
real Takeout exports, production config, or external drives):

- **Unit Tests**: Pure tests for domain validation, `sanitize` (Windows/exFAT
  edge cases, Unicode NFC, case folding), `inference` (filename/folder parsing),
  `matching` (Video ID join, strict/relaxed/ambiguous playlist resolution),
  deduplication, collision ranking, and `overrides.toml` round-tripping.
- **Write-Boundary Source Audit (`tests/write_boundary_audit.rs`)**: Statically
  verifies on every `cargo test` run that filesystem-mutating calls exist only
  in `src/stages/execute/writer.rs` and `src/io/artifact_writer.rs`, and that
  `lofty` tag-writing APIs appear nowhere in production `src/`.
- **Hermetic Integration Tests**: Use `tempfile::TempDir` with programmatically
  generated valid MP3/FLAC/M4A/WAV fixtures (tagged via `lofty` inside test
  helpers), synthetic Takeout CSVs, and simulated existing `<Album>/` folders to
  verify:
  - Read-only invariant of Stages 1 and 2 (directory snapshots unchanged).
  - End-to-end `analyze` -> `plan` -> `overrides.toml` -> `plan` -> `execute`.
  - Exact dedup, cross-format collision winner & override, missing-tag
    suggestions & `_Unsorted/` routing, album art preservation, `.m3u8` relative
    paths.
  - Pre-flight failure on source drift or destination hash conflict.
  - Idempotent resume after partial execution and continue-on-error exit code
    behavior.

### Phased Build Plan

- **Phase 2 — Foundation, Domain Models & Sanitization**: Add approved crates,
  implement `src/domain/`, `src/sanitize.rs`, `src/cli.rs` skeleton, and
  `tests/write_boundary_audit.rs` with full unit test coverage.
- **Phase 3 — Stage 1 (`analyze`)**: Implement `src/io/` (`scanner`, `hasher`,
  `audio_probe`, `csv_parser`, `artifact_writer`), `src/stages/analyze.rs`,
  `analysis.json` persistence, and `analysis_report.md`.
- **Phase 4 — Stage 2 (`plan`) & Overrides**: Implement `src/inference.rs`,
  `src/matching.rs`, `src/stages/plan.rs`, `overrides.toml` (+ starter
  generation), `plan.json`, and `plan_report.md`.
- **Phase 5 — Stage 3 (`execute`)**: Implement `src/io/disk_space.rs`,
  module-private `src/stages/execute/writer.rs` (`LibraryWriter`: atomic copy +
  disk re-read hash verification, `.m3u8` writer), `src/stages/execute/mod.rs`
  (pre-flight + continue-on-error), real-time `[SUCCESS]` / `[FAILURE]` stdout
  output, and `execution_log.jsonl` / `execution_report.md`.
- **Phase 6 — End-to-End Verification & Documentation Sync**: Comprehensive
  multi-stage integration suite, edge-case hardening, and final updates to
  [docs/running.md](running.md) and [docs/current_work.md](current_work.md).
