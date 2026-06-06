# allwatch

A cross-platform background daemon + TUI that records a **local file history** for your
folders and git repos — like JetBrains IntelliJ "Local History", but standalone. Every file
change is snapshotted into SQLite; a sleek terminal UI browses a per-file timeline and shows
the diff between any two states (via [difftastic](https://github.com/Wilfred/difftastic))
in the right pane. History rolls off after two weeks and is size-capped so the database never
grows without bound.

## Features

- **Watches anything** — explicit folders and/or auto-discovered git repos under a root, with
  an *except* list and *additional* folders.
- **Native cross-platform watching** via the `notify` crate (macOS / Linux / Windows) — no
  external watcher binary.
- **Respects `.gitignore`** by default; selectively re-include ignored files (`track`).
- **Content-addressed, deduplicated, zstd-compressed** storage (blake3 + SQLite WAL).
- **Rename/move aware** — a file's history follows it across renames instead of starting over.
- **Change sets** — edits made close together are grouped into one logical change; browse a
  project-wide cross-file timeline and roll the whole tree back to any point (undoable).
- **Labels** — pin the current state of every file ("before risky refactor"); labels survive
  retention/size-cap GC so they're a durable safety net.
- **Binary-aware** — binary content is detected and shown as a placeholder instead of a
  garbage text diff.
- **2-week retention + total-size cap** with oldest-first eviction (keeps the newest revision
  per file as a floor, plus every labeled revision) and automatic VACUUM.
- **Sleek TUI** (ratatui) — sources / files / timeline panes + a difftastic diff pane;
  compare any revision against any other or against the working file; restore any revision.
- **Autostart** via launchd / systemd-user / Task Scheduler.

## Quick start

```sh
cargo build --release

# First-run wizard: pick a root (default $HOME), discover git repos, write config.
allwatch init

# Start the watcher (foreground), or install it to run at login:
allwatch daemon            # Ctrl-C to stop
allwatch install --now     # launchd / systemd / schtasks

# Browse history in the TUI:
allwatch
```

## Commands

| Command | Description |
|---|---|
| `allwatch` | Launch the TUI |
| `allwatch init` | First-run wizard (prompts for a root, defaults to `$HOME`) |
| `allwatch daemon [--foreground]` | Run the background watcher |
| `allwatch add <path> [--label N] [--no-gitignore-respect]` | Watch an arbitrary folder |
| `allwatch discover <root> [--add] [--except <glob>] [--dry-run]` | Find git repos under a root |
| `allwatch track <file>…` / `untrack <file>…` | Re-include / drop gitignored files |
| `allwatch status` | Daemon liveness + store statistics |
| `allwatch gc [--now]` | Run retention + size-cap GC |
| `allwatch restore <file> --revision <id> [--yes]` | Restore a revision to disk |
| `allwatch label <name>` | Pin the current state of all tracked files (survives GC) |
| `allwatch labels [--all]` | List labels (or all change sets with `--all`) |
| `allwatch revert --changeset <id> [--yes]` | Roll the working tree back to a change set (undoable) |
| `allwatch install [--now]` / `uninstall` | OS autostart |
| `allwatch config path\|show\|edit\|init` | Config helpers |

## Configuration

TOML at the platform config dir (e.g. `~/.config/allwatch/config.toml`). Run
`allwatch config init` to write a documented template. Key sections:

```toml
[storage]
retention_days = 14
max_total_size = "2 GiB"   # oldest revisions evicted above this
max_file_size  = "5 MiB"   # skip larger files

[[watch]]                  # explicit folders (need not be git repos)
path = "~/Projects/notes"
respect_gitignore = false

[discover]                 # auto-discover git repos under roots
roots = ["~"]
except = ["**/node_modules/**", "~/Projects/scratch/*"]
additional = ["~/Documents/configs"]

[gitignore]
respect = true
track_overrides = ["**/.env.example"]   # re-include specific ignored files

[ui]
theme = "rose-pine"        # or "tokyo-night", or a custom theme_path
diff_tool = "difftastic"   # falls back to a built-in line diff if difft is missing
```

## TUI keys

`Tab` cycle panes · `j`/`k` move · `g`/`G` top/bottom · `a`/`b` mark revisions ·
`d` diff A↔B · `D` diff selected↔working · `Ctrl-d`/`Ctrl-u` scroll diff · `r` restore ·
`p` project (cross-file) timeline · `L` label the current state · `t` track file ·
`/` filter · `R` refresh · `?` help · `q` quit.

In the **project timeline** (`p`), the left pane lists change sets (grouped edits and
labels); `r` rolls the whole working tree back to the selected change set (undoable).

## Architecture

A Cargo workspace of focused crates:

```
crates/
  allwatch-core    — SQLite history store, config, paths, restore, discover,
                     the UI-agnostic diff engine (DiffDoc), the shared
                     history-store client (client::Client) used by every
                     front-end, and the interactive browse/diff state machine
                     (session::Session) layered on top of it
  allwatch-daemon  — the file-watching ingest pipeline (the sole DB writer)
  allwatch         — the `allwatch` binary: CLI + ratatui TUI + OS autostart
  allwatch-gui     — gpui graphical browser + diff viewer (optional; excluded
                     from the workspace, see crates/allwatch-gui/README.md)
```

The ingest pipeline:

```
notify (recursive watch per root)
  → notify-debouncer-full (coalesce save-bursts)
  → filter (.git / gitignore / size / track-overrides)
  → ingest workers (read · blake3 · zstd)
  → single DB writer (batched txns, dedupe-on-hash, change_seq) → SQLite (WAL)
  → periodic GC (retention + size cap + VACUUM)
```

All three front-ends share one client: `allwatch_core::client::Client` owns a
read-only connection plus the store verbs (restore, label, revert, stats, …). The
CLI calls those verbs directly for one-shot commands; the TUI and GUI drive a
`session::Session` — the interactive browser (selection, marks, diff cache) built
on the same `Client`. The daemon owns all writes; clients open the database
read-only and refresh when the writer bumps a change counter. Every front-end
renders the same `DiffDoc` — difftastic's ANSI output (parsed in core) or a
built-in `similar` line diff — so the diff viewer is shared, not duplicated.

The diff engine returns difftastic's structural diff (parsed from ANSI into a
framework-agnostic `DiffDoc`) or a built-in `similar` line diff as a fallback;
the TUI maps `DiffDoc` to ratatui `Text`, the GUI maps it to gpui text.

Requires the `difft` binary on `PATH` for structural diffs (optional — falls back to a
built-in line diff otherwise).
