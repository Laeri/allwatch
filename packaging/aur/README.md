# AUR packaging

Two AUR packages for allwatch:

- **`allwatch/`** — builds from source (the GitHub release source tarball for the
  matching `v$pkgver` tag). `makedepends=(cargo)`.
- **`allwatch-bin/`** — installs the prebuilt binary from the GitHub Release
  (produced by `.github/workflows/release.yml`). No Rust toolchain needed.

## Release checklist (per version)

1. Cut the upstream release first: `just release-version X.Y.Z` then
   `just release-tag X.Y.Z` (pushes the tag, CI builds the binaries).
2. Bump `pkgver` in both `PKGBUILD`s (and reset `pkgrel=1`).
3. Fill real checksums:
   - `allwatch-bin`: `just aur-update-sums` (downloads the release tarballs).
   - `allwatch`: run `updpkgsums` inside `packaging/aur/allwatch/` once the
     `v$pkgver` source tarball exists, or leave `SKIP` if you prefer.
4. Regenerate metadata: `just aur-srcinfo`.
5. Smoke-test locally: `just aur-test`.
6. Push each package dir to its AUR git remote
   (`ssh://aur@aur.archlinux.org/allwatch.git` and `…/allwatch-bin.git`).

The AUR repos track only the package directory contents (`PKGBUILD` + `.SRCINFO`),
not this monorepo.
