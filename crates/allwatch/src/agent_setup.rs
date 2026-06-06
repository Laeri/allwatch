//! `allwatch agent-setup`: install the allwatch "skill" for AI agents.
//!
//! Writes two things (either, both, or neither — `--print` only):
//!   * a Claude Code skill at `~/.claude/skills/allwatch/SKILL.md`, and
//!   * a portable, tool-agnostic `ALLWATCH_AGENTS.md` doc (default: cwd).
//!
//! Both share one command reference so an agent learns the non-interactive,
//! JSON-friendly surface and the common "recover a lost/old file" recipes.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use allwatch_core::paths;

/// The shared command reference, embedded in both the skill and the portable doc.
fn command_reference() -> &'static str {
    r#"## What allwatch is

allwatch is a background daemon that records a **local file history** of watched
folders and git repos into SQLite (like JetBrains "Local History"). Every save is
snapshotted, deduplicated, and compressed. Use it to recover a file the user
deleted or broke, to see an older version, or to inspect what changed.

It does **not** need the interactive TUI: every browse/inspect function has a
non-interactive subcommand, and a global `--json` flag makes output jq-friendly.

## Inspecting history (read-only, safe)

- `allwatch status --json` — daemon liveness + store stats.
- `allwatch sources --json` — watched sources; each has an `id`, `label`, `path`.
- `allwatch files <source> --json` — files in a source. `<source>` may be a source
  `id`, a watched path, or a label. Each file has an `id`, `rel_path`, `abs_path`,
  and `deleted` flag.
- `allwatch revisions <file> --json` — a file's revisions, newest first. `<file>`
  may be a numeric file `id` or a working-file path. Each revision has an `id`,
  `event_kind` (create/modify/delete/rename), `size_orig`, and `captured_at`.
- `allwatch show <changeset> --json` — a change set and the files it touched.

## Diffing

- `allwatch diff <file>` — latest revision vs the current working file (ANSI to a
  terminal, plain text when piped).
- `allwatch diff <file> --rev <A>` — revision A vs the working file.
- `allwatch diff <file> --rev <A> --rev <B>` — revision A vs revision B.
- Add `--json` for machine output. `--diff-format text` (default) gives
  `{ "tool", "caption", "text" }`; `--diff-format structured` gives the full
  styled diff document.

## Recovering content

- `allwatch cat <file> --revision <id>` — write a past revision's exact bytes to
  stdout. Redirect to recover content without overwriting the working file:
  `allwatch cat <file> --revision <id> > recovered.txt`
- `allwatch restore <file> --revision <id> --yes` — restore a revision onto the
  working file (the pre-restore state is itself snapshotted, so it's undoable).
- `allwatch revert --changeset <id> --yes` — roll the whole tree back to a change
  set/label (also undoable). `--json` requires `--yes` (no prompt available).

## Typical recovery recipe

1. Find the source/file:
   `allwatch files <repo> --json | jq -r '.[] | select(.rel_path|test("foo")) | "\(.id) \(.rel_path)"'`
2. List its revisions and pick one (e.g. the newest non-deletion before the loss):
   `allwatch revisions <file-id> --json | jq -r '.[] | "\(.id) \(.event_kind) \(.captured_at)"'`
3. Preview it:        `allwatch diff <file-id> --rev <rev-id>`
4. Recover it:        `allwatch cat <file-id> --revision <rev-id> > /tmp/recovered`
   or restore in place: `allwatch restore <file-path> --revision <rev-id> --yes`

Inspect/`cat` freely; treat `restore`/`revert` as writes — confirm with the user
first (and they require `--yes` in `--json` mode)."#
}

fn skill_markdown() -> String {
    format!(
        "---\n\
name: allwatch\n\
description: Browse and recover local file history recorded by the allwatch daemon — list watched sources and files, inspect a file's revisions, diff revisions, and dump or restore a past version. Use when the user lost code, wants an older version of a file, deleted something by mistake, or asks what changed on disk.\n\
---\n\n\
# allwatch: local file history for agents\n\n\
{}\n",
        command_reference()
    )
}

fn portable_markdown() -> String {
    format!(
        "# allwatch — agent guide\n\n\
This file documents how an AI coding agent can use the `allwatch` CLI to browse\n\
and recover local file history non-interactively. It is tool-agnostic; include\n\
it (or link it from `AGENTS.md`) so any agent can use it.\n\n\
{}\n",
        command_reference()
    )
}

/// Write `content` to `path`, creating parent dirs. Reports the path.
fn write_file(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::write(path, content).with_context(|| format!("writing {}", path.display()))?;
    println!("wrote {}", path.display());
    Ok(())
}

pub fn run(claude_only: bool, generic_only: bool, dir: Option<&Path>, print: bool) -> Result<()> {
    let want_claude = !generic_only;
    let want_generic = !claude_only;

    if print {
        if want_claude {
            print!("{}", skill_markdown());
        }
        if want_generic {
            if want_claude {
                println!("\n---\n");
            }
            print!("{}", portable_markdown());
        }
        return Ok(());
    }

    if want_claude {
        let home = paths::home_dir().context("could not determine home directory")?;
        let skill = home
            .join(".claude")
            .join("skills")
            .join("allwatch")
            .join("SKILL.md");
        write_file(&skill, &skill_markdown())?;
        println!("Claude Code will discover the `allwatch` skill on its next run.");
    }

    if want_generic {
        let base = dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let doc = base.join("ALLWATCH_AGENTS.md");
        write_file(&doc, &portable_markdown())?;
    }

    Ok(())
}
