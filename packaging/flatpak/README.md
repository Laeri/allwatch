# Flatpak packaging

Manifest: `me.laeri.allwatch.yml` (app ID `me.laeri.allwatch`).

> **Note:** allwatch is a terminal (TUI) app whose whole job is watching files
> across your folders. Flatpak's sandbox restricts filesystem access, so the
> manifest grants `--filesystem=home`; paths outside what you grant are invisible
> to the daemon. Flatpak is the least natural channel for allwatch — prefer
> `cargo install`, the AUR, or the `.deb`/`.rpm` for full filesystem coverage.

## Building

Flatpak builds run with **no network access**, so all Cargo dependencies must be
vendored ahead of time into `cargo-sources.json`:

```sh
# 1. Vendor Cargo deps from Cargo.lock (needs python3 + aiohttp/PyYAML/tomlkit)
just flatpak-sources

# 2. Build + install locally (needs flatpak-builder + the freedesktop SDK and
#    the rust-stable SDK extension)
just flatpak-build

# 3. Run
flatpak run me.laeri.allwatch
```

Install the SDK + rust extension once:

```sh
flatpak install flathub org.freedesktop.Sdk//24.08 \
    org.freedesktop.Platform//24.08 \
    org.freedesktop.Sdk.Extension.rust-stable//24.08
```

## Per release

1. Update `url` (the `v$ver` tag) and `sha256` in `me.laeri.allwatch.yml`.
2. Regenerate `cargo-sources.json` with `just flatpak-sources` (Cargo.lock may
   have changed).

`cargo-sources.json` is generated; regenerate it rather than editing by hand.
