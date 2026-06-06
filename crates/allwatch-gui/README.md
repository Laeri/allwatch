# allwatch-gui

A [gpui](https://gpui.rs)-based graphical history browser and diff viewer for
allwatch — a full alternative to the ratatui TUI. It shows three navigation
panes (sources / files / timeline) plus a rich diff pane, opens the same SQLite
history database **read-only**, and refreshes when the daemon writes new data.

All browse and diff logic is shared with the TUI via
[`allwatch_core::session::Session`]; this crate only adds gpui rendering, input,
and the diff-color adapter.

## Status

The GUI is **feature-gated** behind `--features gpui`. Without the feature the
binary builds as a stub on any toolchain (so it never blocks the rest of the
workspace). The crate is also **excluded from the root workspace** so that
`cargo build`/`cargo test` at the repo root never resolve or fetch gpui.

> Verified: the GUI **builds and links cleanly** against the pinned gpui rev on
> Rust **1.96** stable (`cargo build --features gpui`). Running it needs a macOS
> session with the Metal Toolchain component installed
> (`xcodebuild -downloadComponent MetalToolchain`).

## Building

Requirements:

- **Rust 1.95+** (matches Zed's `rust-toolchain.toml`; `rustup` recommended).
- **macOS:** full **Xcode** installed and selected
  (`sudo xcode-select --switch /Applications/Xcode.app/Contents/Developer`) — gpui
  compiles Metal shaders at build time.
- **Linux:** Wayland/X11 + Vulkan + fontconfig/freetype dev packages (see Zed's
  `script/linux`).

The first build fetches gpui from the Zed git repo (large; several minutes).

```sh
cd crates/allwatch-gui
cargo run --features gpui          # launch the GUI
cargo build --features gpui        # just build
```

Populate some history first (`allwatch daemon` from the repo root), then launch
the GUI to browse it.

## Keys

`j`/`k` move · `g`/`G` top/bottom · `Tab`/`Shift-Tab` cycle pane ·
`a`/`b` mark A/B · `d` diff selected↔working · `D` diff A↔B ·
`Ctrl-d`/`Ctrl-u` scroll diff · `r` restore · `R` refresh · `?` help · `q` quit.

## Module layout

| File | Responsibility |
|---|---|
| `src/main.rs` | Feature dispatch: stub (no feature) vs. real GUI (`gpui`). |
| `src/ui/mod.rs` | Bootstrap: open config + read-only store, open the window. |
| `src/ui/app.rs` | Root view: layout, all key actions, the refresh timer, panes. |
| `src/ui/diff_view.rs` | Render a `DiffLine` as a row of per-span colored text. |
| `src/ui/theme.rs` | Palette + 256-color table + `Color` → `Hsla`, monospace font. |
| `src/ui/keymap.rs` | `actions!` declarations and the default key bindings. |

## Known limitations / next steps

- **DB + diff run on the UI thread.** `difftastic` is spawned synchronously on
  selection change (results are cached). For large files this can briefly jank;
  the planned improvement is a dedicated background DB worker thread (the
  read-only `rusqlite` connection is `!Send`, so it must own the `Session`) with
  results delivered back to the UI via `cx.spawn`.
- **No in-app search** yet (the TUI's `/` filter). Needs a gpui text input.
- **Diff width** is a fixed column count (160); could be derived from the diff
  pane's pixel width.

## Mouse

Clicking a row in the sources, files, or timeline pane focuses that pane and
selects the row (the keyboard shortcuts still work as before). The lists and the
diff pane scroll with the mouse wheel. Note: wheel-scrolling the diff does not
update the `Ctrl-d`/`Ctrl-u` page position, so a subsequent keyboard scroll
jumps back to the tracked offset.
