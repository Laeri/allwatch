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

# Install allwatch tasks + a GUI keybinding into Zed's global config (idempotent; needs jq)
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
      },
      {
        "label": "allwatch: revisions (current file)",
        "command": "allwatch",
        "args": ["revisions", "$ZED_FILE"],
        "use_new_terminal": true,
        "reveal": "always",
        "allow_concurrent_runs": false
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
    # Bind a key to spawn the GUI task (Zed has no user-defined actions; bind task::Spawn instead).
    keymap_file="${HOME}/.config/zed/keymap.json"
    case "$(uname -s)" in
      Darwin) key="cmd-shift-h" ;;
      *)      key="ctrl-shift-h" ;;
    esac
    mkdir -p "$(dirname "$keymap_file")"
    if [ -f "$keymap_file" ]; then
      tmp="$(mktemp)"
      if jq --arg key "$key" '
          ( map(if has("bindings")
                then .bindings |= with_entries(
                       select(.value as $v
                         | (($v|type)=="array" and ($v[0]?=="task::Spawn")
                            and (($v[1].task_name? // "")|startswith("allwatch:"))) | not))
                else . end)
            | map(select((has("bindings") and (.bindings|length)==0) | not)) )
          + [ { bindings: { ($key): ["task::Spawn", {task_name: "allwatch: history (GUI)"}] } } ]
        ' "$keymap_file" > "$tmp" 2>/dev/null; then
        mv "$tmp" "$keymap_file"
        echo "Bound ${key} to 'allwatch: history (GUI)' in ${keymap_file}"
      else
        rm -f "$tmp"
        echo "Could not parse ${keymap_file} (it may contain // comments). Add this binding manually:"
        echo "{ \"bindings\": { \"$key\": [\"task::Spawn\", { \"task_name\": \"allwatch: history (GUI)\" }] } }"
      fi
    else
      jq -n --arg key "$key" '[{bindings: {($key): ["task::Spawn", {task_name: "allwatch: history (GUI)"}]}}]' > "$keymap_file"
      echo "Bound ${key} to 'allwatch: history (GUI)' in ${keymap_file}"
    fi
    echo "In Zed: open the command palette and run 'task: spawn'."

# --- Agent integration ---

# Install the allwatch agent skill (Claude Code skill + portable ALLWATCH_AGENTS.md)
agent-setup:
    cargo run -p allwatch -- agent-setup

# --- crates.io publishing ---
# Crates publish in dependency order: core -> daemon -> allwatch.
# Run `cargo login <token>` once before `just publish`.

# Dry-run publish core (downstream dry-runs only resolve after core is live on crates.io)
publish-check:
    cargo publish -p allwatch-core --dry-run

# Publish all three crates to crates.io, in dependency order
publish:
    cargo publish -p allwatch-core
    cargo publish -p allwatch-daemon
    cargo publish -p allwatch

# --- Release versioning ---
# Requires: cargo install cargo-edit  (for `cargo set-version`)

# Set the workspace version across all crates (e.g. `just release-version 0.2.0`)
release-version VERSION:
    cargo set-version --workspace {{VERSION}}
    @echo "Bumped to {{VERSION}}. Review the diff, update CHANGELOG.md, then commit."

# Tag the current commit and push it to trigger the GitHub release workflow
release-tag VERSION:
    git tag -a v{{VERSION}} -m "allwatch v{{VERSION}}"
    git push origin v{{VERSION}}

# --- Distribution artifacts ---
# Output goes to dist/. Used to test the tarball format that release.yml produces.

# Build a release tarball + sha256 for the host target
dist-tarball:
    #!/usr/bin/env bash
    set -euo pipefail
    ver="$(cargo metadata --no-deps --format-version 1 | \
        grep -o '"name":"allwatch","version":"[^"]*"' | grep -o '[0-9][^"]*' | head -1)"
    target="$(rustc -vV | sed -n 's/host: //p')"
    name="allwatch-${ver}-${target}"
    cargo build --release -p allwatch
    rm -rf "dist/${name}" && mkdir -p "dist/${name}"
    cp target/release/allwatch "dist/${name}/"
    cp README.md LICENSE-MIT LICENSE-APACHE "dist/${name}/"
    tar -C dist -czf "dist/${name}.tar.gz" "${name}"
    (cd dist && sha256sum "${name}.tar.gz" > "${name}.tar.gz.sha256")
    rm -rf "dist/${name}"
    echo "Wrote dist/${name}.tar.gz"

# --- Debian/Ubuntu .deb ---
# Requires: cargo install cargo-deb

# Build a .deb package (output under target/debian/)
deb:
    cargo deb -p allwatch

# --- Fedora/RHEL .rpm ---
# Requires: cargo install cargo-generate-rpm

# Build an .rpm package (output under target/generate-rpm/)
rpm:
    cargo build --release -p allwatch
    cargo generate-rpm -p crates/allwatch

# --- AUR (Arch User Repository) ---
# Requires: base-devel (makepkg), pacman-contrib (updpkgsums), namcap (lint)

# Regenerate .SRCINFO for both AUR packages from their PKGBUILDs
aur-srcinfo:
    cd packaging/aur/allwatch && makepkg --printsrcinfo > .SRCINFO
    cd packaging/aur/allwatch-bin && makepkg --printsrcinfo > .SRCINFO

# Refresh sha256 checksums in the -bin PKGBUILD from the release tarball
aur-update-sums:
    cd packaging/aur/allwatch-bin && updpkgsums

# Build the source package locally and lint it (run from packaging/aur/allwatch)
aur-test:
    cd packaging/aur/allwatch && makepkg -f --cleanbuild && namcap ./*.pkg.tar.zst

# --- Flatpak ---
# Requires: flatpak-builder, and flatpak-cargo-generator.py (vendors Cargo deps,
# since flatpak builds run with no network access)

# Regenerate cargo-sources.json from Cargo.lock
flatpak-sources:
    python3 packaging/flatpak/flatpak-cargo-generator.py Cargo.lock \
        -o packaging/flatpak/cargo-sources.json

# Build and install the Flatpak locally
flatpak-build:
    flatpak-builder --user --install --force-clean \
        packaging/flatpak/build packaging/flatpak/me.laeri.allwatch.yml
