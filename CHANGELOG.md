# Changelog

All notable changes to allwatch are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0] - 2026-06-06

Initial release.

- Cross-platform background daemon + ratatui TUI recording local file history for
  folders and auto-discovered git repos, à la IntelliJ "Local History".
- Content-addressed, deduplicated, zstd-compressed SQLite store with rename/move
  tracking, change sets, durable labels, 2-week retention, and a total-size cap.
- Non-interactive CLI surface with `--json` output for scripting and agents, plus
  an installable agent skill (`allwatch agent-setup`).
- Packaging for crates.io, the AUR (source + prebuilt), Debian/Ubuntu `.deb`,
  Fedora/RHEL `.rpm`, Flatpak, and prebuilt GitHub Release tarballs.

[Unreleased]: https://github.com/laeri/allwatch/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/laeri/allwatch/releases/tag/v0.1.0
