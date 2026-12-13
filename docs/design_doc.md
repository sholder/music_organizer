# Design Document

## Overview

`music_organizer` is a Rust CLI project for examining and organizing audio files
and playlist metadata exported from YouTube Music.

## Status

This document is an initial stub created during repository bootstrap. The
product requirements (PRD), domain models, CLI subcommands/binaries, and audio
or metadata inspection dependencies will be defined in the upcoming design
phase.

## Planned Structure

- `Cargo.toml` & `src/`: Root Rust package (currently a single binary crate;
  additional `[[bin]]` targets or a Cargo workspace can be introduced as CLI
  boundaries solidify).
- `.cargo/config.toml`: Configures a 7-day dependency publish-age cooldown
  (`global-min-publish-age = "7 days"`).
- `.sbx/spec.yaml`: Docker Sandbox (`sbx`) toolchain mixin layered onto the
  upstream `antigravity-kit` image.
