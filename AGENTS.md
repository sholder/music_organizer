# Agent Rules

## Overview & Getting Started

`music_organizer` provides one or more Rust CLI tools used to examine and
organize audio files and playlist data exported from YouTube Music.

**Always** start by examining the `docs/` folder. `design_doc.md` provides the
main technical overview, `current_work.md` tracks the current project state and
active initiative (often detailed in `docs/roadmap_plan.md`), `running.md`
covers build, test, and execution workflows, and other documents in `docs/`
drill into specialized areas.

Do **not** read or scan files in `docs/archive/` unless you are specifically
investigating historical design decisions—or ask the user first before spending
time and context window there.

Don't read random source files until you understand the overall design.

If something isn't clear, ask. If you learn something that would have made your
task easier had it been included in the relevant design doc, suggest edits to
include that information.

## Development Rules

Do not issue any git commands that modify the repository (e.g., commit, add,
merge, checkout, rebase), I will handle them. The only exception is `git rm`
when explicitly removing files as part of a task or cleanup.

Always verify `git status` when the user confirms completing a Git Commit
Checkpoint to ensure all untracked files were staged (`git add -A`) and the
working tree is clean before initiating the next phase.

Never modify or export `PATH` in shell commands; run commands directly using
project tooling (`just`, `cargo`).

All code **must** follow test driven development, with a red/green pattern.

All non-trivial code changes **must** be reviewed by the `code-reviewer`
subagent before reporting ready for a Git Commit Checkpoint—including any
follow-up enhancements or refactors added after an earlier review pass.

Keep inline code spans (`` `...` ``) concise (under 60 characters) so that
`mdformat --wrap=80` can wrap prose around them without exceeding 80 columns.
Never put long commands, full SQL table constraints, or verbose signatures
inside inline backticks; summarize them or use fenced code blocks. Always run
`just fmt` and verify `just lint` passes before completing tasks touching docs.

**Never** delete unit tests right after creating them, they are an important
artifact of the development lifecycle and help us keep the codebase functional.
It is only acceptable to delete unit tests as part of a cleanup refactoring when
they are no longer needed. This includes individual test cases.

**Never** directly modify `Cargo.toml` or `Cargo.lock` dependencies. If you need
to add or remove a dependency, tell me the `cargo` command you want me to run.

Always keep `docs/current_work.md` updated to reflect the current project
status, active phases, and test counts at each development milestone or phase
boundary.

Always use relative paths, never absolute paths, in all documentation, markdown
links, and repository files (e.g., use `../src/main.rs` or `docs/design_doc.md`,
never machine-specific paths like `/Users/...` or `file:///Users/...`).

## Coding & Testing Conventions

Whenever possible, design internal APIs and unit tests to be hermetic and not
rely on production configuration, the local filesystem, or remote resources.
When feasible, operate on in-memory abstractions or isolated temporary test
directories.

Always use semantically meaningful domain objects where possible—dates, times,
and **durations** are key places for this (e.g., use typed timestamp and
duration structs wrapping `chrono::DateTime` or `std::time::Duration` rather
than raw strings or `*_ms` / `*_secs` integers in models and internal
representations):

- Only convert to primitives (`i64`, `u64`, `String`, etc.) at external
  serialization or API boundaries, and only if needed (if a library already
  returns a native type like `std::time::Duration`, wrap or keep it rather than
  downgrading to a raw integer).
- When reading from an external source, parse and convert to a domain object at
  the point where the value is read.
- Avoid loosely-typed maps across internal interfaces. Use proper domain objects
  with explicit types and validation that return clear errors when invariants
  are violated, rather than silently falling back to default primitives.

CLI batch processing tools **must** keep stdout responsive and informative:

- Output real-time per-item status to stdout during execution loops
  (`[SUCCESS] <filename>` or `[FAILURE] <filename>`).
- Emit periodic flushed progress updates (by item count and/or wall-clock
  interval, plus final completion) during long-running read-only phases such as
  scanning, hashing, and pre-flight verification—even in `--dry-run` mode—and
  ensure per-item errors do not skip progress updates.
- Record and report wall-clock stage/phase elapsed durations (using typed
  `std::time::Duration`) in CLI summaries and execution reports.

Design human-facing Markdown reports and generated starter configuration files
around actionable triage: separate high-priority blockers from optional
refinements, and summarize high-volume non-actionable lists as counts while
preserving complete raw records in machine-readable JSON artifacts.
