# Product Requirements Document (PRD): `music_organizer`

## 1. Overview & Problem Statement

Exporting a personal music library from YouTube Music via Google Takeout
produces fragmented folders (`Takeout`, `Takeout 2`, etc.) where audio files
live in flat leaf directories alongside separate playlist CSVs, companion
metadata CSVs, and Takeout boilerplate files. Meanwhile, an existing local music
library on an external drive may already contain tracks organized only in flat
`<Album>/` folders.

`music_organizer` is a local Rust CLI tool that consolidates multiple extracted
YouTube Music Takeout exports and an existing `<Album>/` library into a single,
portable, unified music library on an external drive, structured as
`<Artist>/<Album>/<Filename>` with portable `.m3u8` playlists.

To eliminate the risk of accidental data loss or messy partial migrations, the
tool enforces a strict **three-stage pipeline**:

1. **Stage 1 — Analyze (Read-Only)**: Inspect all source exports, the existing
   library, and (when present) an existing unified destination to catalog files,
   metadata, duplicates, and playlists.
1. **Stage 2 — Plan (Read-Only)**: Compute a deterministic migration plan,
   incorporate optional user overrides, and surface actionable anomalies
   (missing tags with inferred suggestions, non-identical collisions, unmatched
   playlist entries, and required disk space).
1. **Stage 3 — Execute (Destination Writes Only)**: Perform pre-flight checks,
   copy files bit-for-bit with post-copy hash verification into the unified
   destination, and generate `.m3u8` playlists.

Only Stage 3 modifies the filesystem, and all source directories remain strictly
read-only throughout.

## 2. Scope: Goals & Non-Goals

### Goals (v1)

- **Multi-Source Consolidation**: Ingest multiple extracted Takeout directories
  plus an existing `<Album>/` library as read-only inputs and copy them into a
  new unified root directory.
- **Incremental & Repeat Runs**: Inspect an already-populated unified target
  root so future imports or resumed migrations skip identical files and detect
  conflicts safely.
- **Broad Audio & Sidecar Support**: Support common audio formats (MP3, FLAC,
  M4A/AAC, OGG, Opus, WAV) and preserve folder-level album art (`.jpg`, `.png`)
  from album folders while cataloging and ignoring Takeout boilerplate (`.html`,
  `.json`).
- **Bit-for-Bit Audio Fidelity**: Never modify audio file contents or embedded
  tags; record missing-tag files with context-inferred suggestions in the plan
  for review.
- **Cross-Platform Portable Layout**: Organize tracks into `<Artist>/<Album>/`
  with normalized filenames and cross-platform filesystem sanitization safe for
  macOS, Linux, Windows, and exFAT drives.
- **Smart Deduplication & Conflict Visibility**: Automatically deduplicate exact
  byte-identical files by content hash, and resolve non-identical collisions
  using a deterministic preference order while flagging them for review and
  override.
- **Offline-First Playlist Generation**: Resolve playlist CSV `Video ID`s via
  local Takeout metadata CSVs and generate portable `.m3u8` playlists using
  relative paths, clearly reporting unresolved or streaming-only entries.
- **Human-in-the-Loop Overrides**: Allow users to review a concise anomaly
  report and supply a small editable overrides file before re-generating and
  executing the plan.
- **Safe, Resumable Execution**: Enforce pre-flight checks, atomic copy with
  hash verification, idempotent restarts, continue-on-error semantics, and
  real-time `[SUCCESS]` / `[FAILURE]` stdout progress.

### Non-Goals (v1)

- Modifying, repairing, or rewriting embedded audio tags (ID3, Vorbis, MP4).
- Moving, renaming, or deleting any files in source Takeout directories or the
  existing `<Album>/` library.
- Audio transcoding, bitrate conversion, or acoustic fingerprinting.
- Network/online API lookups (e.g., YouTube Data API/oEmbed for unmapped
  `Video ID`s or MusicBrainz/Discogs tag enrichment); deferred to a future
  version.
- Reading compressed Takeout archives (`.zip`, `.tgz`) directly without prior
  extraction.
- Downloading streaming-only tracks that are not present as local audio files.

## 3. Target Environment & Scale

- **Platform**: Local Rust CLI run on macOS or Linux.
- **Destination Storage**: External drive (potentially formatted as exFAT, APFS,
  or NTFS) accessed across macOS, Linux, Windows, and standard music players.
- **Expected Scale**: Medium-to-large personal libraries of roughly 1,000 to
  50,000 tracks (tens to several hundred gigabytes total).
- **Input Packaging**: Extracted Takeout directories and an existing `<Album>/`
  directory tree.

## 4. Input Sources & Data Characteristics

### 4.1 YouTube Music Takeout Exports

Users provide one or more extracted Takeout directories (`Takeout`, `Takeout 2`,
etc.). Each export may contain:

- **Audio files** stored in flat leaf directories inside nested Takeout
  subfolders.
- **Playlist CSVs** containing YouTube video identifiers and timestamps rather
  than human-readable song names. For example:

```csv
Video ID,Playlist Video Creation Timestamp
zPUA2RB6EOg,2020-07-22T01:32:49+00:00
51x-MVIKrfc,2020-07-22T01:32:49+00:00
```

- **Companion metadata CSVs** present in one or more export folders (such as
  `music library songs.csv` and `music uploads metadata.csv`, or hyphenated
  variants) that map `Video ID`s and library records to Song Title, Album Title,
  and Artist Name(s).
- **Non-music boilerplate** (`.html`, `.json`, archive manifests, etc.) that
  should be cataloged in Stage 1 and excluded from copying.

### 4.2 Existing Library Root

Users may specify an existing library directory on the external drive where
tracks are currently organized as flat `<Album>/` folders (with no `<Artist>/`
nesting) and may include folder-level cover art images (`.jpg`, `.png`). This
root is treated strictly as a read-only source alongside Takeout exports.

### 4.3 Existing Unified Target Root (Incremental Runs)

If the target unified directory already exists and contains files (from a prior
completed or interrupted run), Stages 1 and 2 inspect it so identical files are
not re-copied and any unexpected collisions are flagged before Stage 3 writes
anything.

## 5. Functional Requirements

### 5.1 Stage 1: Analyze (Read-Only)

1. **Multi-Root Discovery**: Recursively scan all configured Takeout roots, the
   optional existing library root, and (if present) the existing unified target
   root, labeling each file with its source root and source role.
1. **File Classification**: Classify every discovered file into one of:
   - Supported audio (`mp3`, `flac`, `m4a`, `aac`, `ogg`, `opus`, `wav`, matched
     case-insensitively)
   - Album art sidecar (`jpg`, `jpeg`, `png`, when located within an album
     folder)
   - Playlist CSV
   - Companion Takeout metadata CSV
   - Unsupported / boilerplate / ignored file
1. **Content Hashing & Audio Inspection**:
   - Compute a content hash and record byte size for every audio and album art
     file using streaming I/O.
   - Extract embedded audio tags (`Album Artist`, `Artist`, `Album`, `Title`,
     `Track Number`, `Disc Number`, `Total Discs`, `Compilation` flag) and
     technical properties (format/codec, lossless vs. lossy, bitrate, sample
     rate, duration).
   - Record filesystem context (parent folder name, original filename) for
     downstream inference.
   - Capture unreadable or corrupt audio files as explicit analysis errors
     without aborting the scan.
1. **CSV Parsing & Offline Index**:
   - Parse all playlist CSVs, preserving playlist name (derived from filename or
     header metadata), entry order, `Video ID`, and creation timestamp.
   - Parse all companion metadata CSVs across all Takeout roots into a unified
     offline lookup index (`Video ID` -> track metadata, and normalized
     title/artist/album records).
1. **Outputs**:
   - A machine-readable **analysis catalog** consumed by Stage 2.
   - A human-readable **analysis summary** reporting file counts and total size
     per root and format, exact duplicate statistics, tag-completeness metrics,
     corrupt/unreadable files, playlist counts, and `Video ID` lookup coverage.
1. **Read-Only Invariant**: Stage 1 must never create, modify, move, or delete
   any file in any source or destination music directory (writing only its own
   configured analysis output/report paths).

### 5.2 Stage 2: Plan (Read-Only)

Stage 2 consumes the Stage 1 analysis catalog and an optional user-editable
**overrides file** to produce a deterministic execution plan and anomaly report.

#### 5.2.1 Metadata Resolution & Missing-Tag Suggestions

- Never plan modifications to embedded audio tags or audio file bytes.
- Determine effective placement metadata for each audio file from embedded tags,
  applying any matching user overrides first.
- When embedded tags are missing or incomplete (e.g., missing Artist, Album,
  Title, or Track Number), record the file explicitly in the plan's missing-tag
  list alongside **inferred/suggested values** derived from available context
  (such as the parent `<Album>/` folder name, filename patterns like
  `01 - Artist - Title.mp3`, or companion Takeout metadata CSVs).
- Tracks whose Artist or Album remains unresolved after overrides are routed to
  a dedicated review area (such as `_Unsorted/` or
  `Unknown Artist/Unknown Album`) rather than scattered unpredictably across the
  main library tree.

#### 5.2.2 Target Directory & Filename Structure

- **Directory Hierarchy**: `<Artist>/<Album>/`
  - `<Artist>` uses `Album Artist` when present, falls back to `Track Artist`,
    and uses `Various Artists` for compilation albums (e.g., compilation flag
    set or multi-artist album without a shared `Album Artist`).
  - `<Album>` uses the album tag (or override).
- **Filename Normalization**:
  - Single-disc albums: `<Track> - <Title>.<ext>` with zero-padded track numbers
    (e.g., `01 - Song Title.mp3`).
  - Multi-disc albums: `<Disc>-<Track> - <Title>.<ext>` (e.g.,
    `1-01 - Song Title.mp3`).
  - When track number or title tags are unavailable (and not overridden), fall
    back to the sanitized original filename (or `<Title>.<ext>` if title is
    known without track number).
- **Album Art Sidecars**:
  - Map folder-level album art (`.jpg`, `.png`) associated with an album folder
    to the corresponding destination `<Artist>/<Album>/` directory,
    deduplicating identical art files per album.
- **Cross-Platform Sanitization**:
  - Sanitize all path segments for macOS, Linux, Windows, and exFAT
    compatibility: replace or strip illegal characters (`<`, `>`, `:`, `"`, `/`,
    `\`, `|`, `?`, `*`, and ASCII control characters), trim trailing dots and
    spaces, guard against Windows reserved device names (`CON`, `PRN`, `AUX`,
    `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`), and normalize Unicode representation.
  - Detect case-insensitive path collisions (e.g., `Album/` vs. `album/`) across
    all planned targets so the library remains valid on exFAT and APFS/NTFS.

#### 5.2.3 Deduplication & Collision Resolution

- **Exact Duplicates**: Files with identical content hashes across any
  combination of Takeout exports, the existing library, and the existing unified
  destination are automatically deduplicated. Only one copy is planned (or
  skipped entirely if already present in the unified destination), and all
  duplicate source paths are recorded in the plan.
- **Non-Identical Collisions**: When multiple distinct files (different content
  hashes) map to the same destination path—or represent the same track identity
  with different encodings—Stage 2 selects a default winner via a deterministic
  preference order:
  1. Lossless format (FLAC, WAV) over lossy format (MP3, M4A, OGG, Opus)
  1. Higher audio bitrate (for lossy formats) or higher sample rate/bit depth
  1. Existing library source over Takeout export on a tie
  1. Deterministic source-path ordering as a final tie-breaker
- Every non-identical collision (winner, losing candidates, and technical
  properties) is flagged prominently in the anomaly report so the user can
  override the winner or keep both via the overrides file before Stage 3.

#### 5.2.4 Playlist Planning

- For each playlist CSV discovered in Stage 1:
  - Resolve each `Video ID` against the local Takeout metadata CSV index (and
    any manual user overrides).
  - Match resolved track metadata (`Artist`, `Album`, `Title`) against planned
    destination audio files.
  - Plan an output playlist at `Playlists/<Playlist Name>.m3u8` (sanitized
    filename) preserving the original playlist order and writing forward-slash
    relative paths from `Playlists/` (e.g.,
    `../<Artist>/<Album>/01 - Song.mp3`).
  - Record and report:
    - Matched tracks
    - Unmatched tracks (metadata resolved from CSV, but no matching local audio
      file—e.g., streaming-only tracks)
    - Unresolved `Video ID`s (not present in any local Takeout metadata CSV)

#### 5.2.5 Human-in-the-Loop Overrides & Outputs

- **Overrides File**: Stage 2 accepts an optional, compact, human-editable
  overrides file (TOML or YAML, finalized in technical design) enabling users
  to:
  - Accept or specify Artist/Album/Title/Track/Disc placement for missing-tag
    files (without modifying audio bytes).
  - Choose an alternate winner (or keep both) for non-identical collisions.
  - Manually map an unresolved playlist `Video ID` to a planned track.
  - Explicitly exclude/skip specific source files or playlists.
- **Re-planning**: Re-running Stage 2 with updated overrides deterministically
  regenerates the plan without mutating any music files.
- **Outputs**:
  - A machine-readable **execution plan** capturing every copy operation (source
    path, source size, source content hash, destination path), skipped
    duplicates, planned `.m3u8` playlists, missing-tag records with inferred
    suggestions, and flagged collisions.
  - A human-readable **plan summary & anomaly report** highlighting total files
    to copy, total bytes required on the destination drive, exact duplicates
    collapsed, missing-tag files with suggestions, non-identical collisions, and
    playlist match rates / unresolved entries.
- **Read-Only Invariant**: Stage 2 must never modify any source or destination
  music directory.

### 5.3 Stage 3: Execute (Destination Writes Only)

1. **Dry-Run Support**: Support a `--dry-run` option that runs all pre-flight
   checks and reports planned actions without creating or modifying files on the
   destination.
1. **Pre-Flight Checks**:
   - Confirm the target unified root is writable and has sufficient free disk
     space (including a safety margin) for all planned new files.
   - Verify every planned source file still exists and matches its planned size
     and content hash (aborting or flagging drift before copying stale files).
   - Refuse to overwrite any existing destination file whose content hash
     differs from the planned source hash.
1. **Verified Atomic Copies**:
   - Create destination parent directories as needed.
   - Copy each planned audio and album art file to a temporary sibling file on
     the destination filesystem, compute and verify the destination file's
     content hash against the planned source hash, and atomically rename it to
     its final path.
   - Remove any temporary file if copying or verification fails.
   - Audio file bytes must remain strictly identical to their source.
1. **Playlist Writing**:
   - Write each planned `.m3u8` playlist atomically (temp file + rename) inside
     `Playlists/` using UTF-8 encoding, `#EXTM3U` header, and forward-slash
     relative paths.
1. **Idempotency & Resumability**:
   - If a destination file already exists and its content hash matches the
     planned source hash, treat it as already complete and skip re-copying.
   - If execution is interrupted mid-run (e.g., external drive disconnected or
     process terminated), re-running Stage 3 with the same plan resumes cleanly
     without duplicating or corrupting files.
1. **Continue-on-Error & Real-Time Progress**:
   - On an individual file failure (I/O error, hash verification mismatch,
     missing source), record the error, emit `[FAILURE] <filename>` to stdout,
     and continue processing remaining items.
   - On each completed file, emit `[SUCCESS] <filename>` to stdout in real time.
   - Exit with a non-zero exit code if any planned operation failed, and emit a
     final execution summary (counts of copied, skipped-already-present,
     playlists written, and failed items) plus a persisted execution log.

## 6. Non-Functional Requirements

- **Safety & Data Integrity**: Sources are never modified; destination audio
  files are guaranteed bit-for-bit identical via post-copy hash verification and
  atomic rename.
- **Determinism**: Given identical inputs and overrides, Stages 1 and 2 must
  produce identical, deterministic outputs (stable sorting and tie-breaking).
- **Performance & Memory Bounds**: Hashing and copying must stream data with
  bounded memory so libraries of up to 50,000 tracks and several hundred GB run
  reliably without exhausting RAM.
- **Observability**: Human-readable reports clearly separate high-level totals
  from actionable anomalies so users do not have to sift through tens of
  thousands of clean files to find the handful requiring attention.
- **Hermetic Testability**: Core analysis, planning, sanitization,
  deduplication, playlist matching, and execution logic must be testable
  hermetically using isolated temporary directories and synthetic fixtures.

## 7. Acceptance Criteria (v1)

- Running Stage 1 against multiple Takeout folders plus an existing `<Album>/`
  library completes with zero writes to source or target music folders and
  accurately catalogs audio files, album art, playlist CSVs, companion metadata
  CSVs, corrupt files, and ignored boilerplate.
- Running Stage 2 produces a deterministic plan organizing tracks into
  `<Artist>/<Album>/<Track> - <Title>.<ext>` (and `<Disc>-<Track>` for
  multi-disc), routes unresolved tracks to the review bucket, records
  missing-tag files with inferred suggestions, deduplicates exact matches, flags
  non-identical collisions, and honors user overrides on re-run.
- Playlist CSVs containing `Video ID`s are joined offline against local Takeout
  metadata CSVs, generating valid relative-path `.m3u8` files in `Playlists/`
  while explicitly reporting unmatched and unresolved entries.
- Running Stage 3 verifies disk space and source hashes pre-flight, copies files
  atomically with hash verification, emits real-time `[SUCCESS]` / `[FAILURE]`
  lines, skips already-verified files cleanly on re-run, continues past
  individual errors with a non-zero exit code on failure, and leaves all source
  files untouched.

## 8. Future Enhancements (Post-v1)

- Opt-in online resolution for unmapped `Video ID`s (YouTube oEmbed/Data API)
  and missing track metadata (MusicBrainz/Discogs).
- Optional, explicitly opted-in tag repair workflow to write confirmed metadata
  into copied audio files.
- Direct ingestion of compressed `.zip` / `.tgz` Takeout archives.
- Optional acoustic fingerprinting to detect duplicates across files with
  divergent tags.

## 9. Handoff to Technical Design

The following architectural and implementation choices are intentionally
deferred to [the Design Document](design_doc.md):

- CLI binary/subcommand layout and flag ergonomics.
- Persistence format for Stage 1 analysis catalogs and Stage 2 plans (e.g.,
  SQLite vs. JSON) and schema/versioning strategy.
- Overrides file syntax (TOML vs. YAML) and schema.
- Rust crate selection for audio metadata extraction, CSV parsing, hashing
  (e.g., BLAKE3 vs. SHA-256), Unicode normalization, and disk-space checks.
- Exact heuristic algorithms for context-based tag inference and offline
  playlist track matching.
