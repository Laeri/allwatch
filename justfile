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
