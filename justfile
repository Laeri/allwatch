# Default: list available recipes
default:
    @just --list

# --- Build (libraries + whole workspace) ---

# Build the entire workspace (release)
build:
    cargo build --release

# Build the core library
build-core:
    cargo build --release -p allwatch-core

# Build the daemon library
build-daemon:
    cargo build --release -p allwatch-daemon

# Build the CLI/TUI binary
build-cli:
    cargo build --release -p allwatch

# Build the GUI (excluded from workspace; needs the gpui feature + pinned toolchain)
build-gui:
    cd crates/allwatch-gui && cargo build --release --features gpui

# --- Install (put binaries on PATH via ~/.cargo/bin) ---

# Install both binaries
install: install-cli install-gui

# Install the allwatch CLI/TUI/daemon binary
install-cli:
    cargo install --path crates/allwatch

# Install the allwatch-gui binary (gpui feature, own toolchain)
install-gui:
    cd crates/allwatch-gui && cargo install --path . --features gpui

# Uninstall both binaries from ~/.cargo/bin
uninstall:
    cargo uninstall allwatch || true
    cargo uninstall allwatch-gui || true

# --- Run ---

# Launch the TUI (default app)
run:
    cargo run -p allwatch

# First-run setup wizard
init:
    cargo run -p allwatch -- init

# Run the daemon (foreground)
daemon:
    cargo run -p allwatch -- daemon --foreground

# Launch the GUI
gui:
    cd crates/allwatch-gui && cargo run --features gpui

# --- Quality ---

# Run the test suite
test:
    cargo test

# Format and lint
check:
    cargo fmt --all -- --check
    cargo clippy --all-targets

# --- Editor integration ---

# Install allwatch tasks into Zed's global tasks.json (idempotent; needs jq)
zed-setup:
    #!/usr/bin/env bash
    set -euo pipefail
    tasks_file="${HOME}/.config/zed/tasks.json"
    new_tasks='[
      {
        "label": "allwatch: history (TUI)",
        "command": "allwatch",
        "use_new_terminal": true,
        "reveal": "always",
        "allow_concurrent_runs": false
      },
      {
        "label": "allwatch: history (GUI)",
        "command": "allwatch-gui",
        "reveal": "no_focus",
        "allow_concurrent_runs": false
      },
      {
        "label": "allwatch: status",
        "command": "allwatch",
        "args": ["status"],
        "reveal": "always"
      }
    ]'
    if ! command -v jq >/dev/null 2>&1; then
      echo "jq is required to merge tasks.json. Install jq, or paste these tasks into ${tasks_file}:"
      echo "$new_tasks"
      exit 1
    fi
    mkdir -p "$(dirname "$tasks_file")"
    if [ -f "$tasks_file" ]; then
      tmp="$(mktemp)"
      if jq --argjson new "$new_tasks" \
          '(map(select((.label // "") | startswith("allwatch:") | not))) + $new' \
          "$tasks_file" > "$tmp" 2>/dev/null; then
        mv "$tmp" "$tasks_file"
      else
        rm -f "$tmp"
        echo "Could not parse ${tasks_file} (it may contain // comments)."
        echo "Add these tasks manually:"
        echo "$new_tasks"
        exit 1
      fi
    else
      echo "$new_tasks" | jq '.' > "$tasks_file"
    fi
    echo "Installed allwatch tasks into ${tasks_file}"
    echo "In Zed: open the command palette and run 'task: spawn'."

# --- Agent integration ---

# Install the allwatch agent skill (Claude Code skill + portable ALLWATCH_AGENTS.md)
agent-setup:
    cargo run -p allwatch -- agent-setup
