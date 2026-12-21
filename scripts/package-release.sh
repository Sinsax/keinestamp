#!/usr/bin/env bash
# Build uniformly named Linux release artifacts (installers / portable / CLI / SHA-256).
#
# Naming: Keinestamp_<version>_<os>-<arch>_<kind> (matches scripts/package-release.ps1)
#   Linux:
#     Keinestamp_<ver>_linux-x64.deb              Debian / Ubuntu installer
#     Keinestamp_<ver>_linux-x64.rpm              Fedora / RHEL installer
#     Keinestamp_<ver>_linux-x64.pkg.tar.zst      Arch Linux package (built with makepkg)
#     Keinestamp_<ver>_linux-x64.AppImage         portable AppImage
#     Keinestamp_<ver>_linux-x64_portable.tar.gz  portable GUI + lore-bin + docs
#     Keinestamp_<ver>_linux-x64_cli.tar.gz       CLI + lore-bin + docs + serve.toml sample
#     SHA256SUMS.txt                              `sha256sum -c` compatible
#
# Prerequisites (run from the repository root first):
#   cargo build --release
#   cargo tauri build --bundles deb,rpm,pacman,appimage
# The pacman bundle is Tauri's AUR source archive; this script runs `makepkg` on it to
# produce an installable .pkg.tar.zst when makepkg is available.
#
# Usage:
#   scripts/package-release.sh [--version 0.5.4] [--platform linux-x64] [--out-dir dist/release] [--cli-only]

set -euo pipefail

VERSION=""
PLATFORM=""
OUT_DIR="dist/release"
CLI_ONLY=0

usage() {
  sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
  case "$1" in
    --version) VERSION="${2:?}"; shift 2 ;;
    --platform) PLATFORM="${2:?}"; shift 2 ;;
    --out-dir) OUT_DIR="${2:?}"; shift 2 ;;
    --cli-only) CLI_ONLY=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown argument: $1" >&2; exit 2 ;;
  esac
done

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$script_dir/.." && pwd)"
[ -f "$root/Cargo.toml" ] || { echo "Cannot locate repo root from $script_dir" >&2; exit 1; }

if [ -z "$VERSION" ]; then
  VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$root/Cargo.toml" | head -n1)"
  [ -n "$VERSION" ] || { echo "Cannot read version from Cargo.toml" >&2; exit 1; }
fi

if [ -z "$PLATFORM" ]; then
  case "$(uname -m)" in
    x86_64|amd64) arch=x64 ;;
    aarch64|arm64) arch=arm64 ;;
    *) arch="$(uname -m)" ;;
  esac
  PLATFORM="linux-$arch"
fi
case "$PLATFORM" in
  linux-*) ;;
  *) echo "This script packages Linux artifacts only (got $PLATFORM)." >&2; exit 1 ;;
esac

out="$root/$OUT_DIR"
mkdir -p "$out"
prefix="Keinestamp_${VERSION}_${PLATFORM}"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

# Deterministic archive: no build-user names, no machine timestamps.
pack_tar() {
  local src="$1" dest="$2"
  tar --sort=name --mtime='UTC 2020-01-01' --owner=0 --group=0 --numeric-owner \
      -C "$src" -cf - . | gzip -n -9 > "$dest"
}

copy_common() {
  local dest="$1" lore_bin="$2"
  cp -a "$lore_bin" "$dest/lore-bin"
  local doc
  for doc in README.md README.zh-CN.md; do
    [ -f "$root/$doc" ] && cp "$root/$doc" "$dest/$doc"
  done
  [ -f "$root/docs/serve.toml.sample" ] && cp "$root/docs/serve.toml.sample" "$dest/serve.toml"
}

find_one() {
  local dir="$1" pattern="$2"
  [ -d "$dir" ] || return 0
  find "$dir" -maxdepth 1 -type f -name "$pattern" | LC_ALL=C sort | head -n1
}

warn() { echo "warning: $*" >&2; }

# 1) CLI package
cli_target="$root/target/release"
[ -x "$cli_target/keinestamp" ] || { echo "Missing build artifact: $cli_target/keinestamp (run cargo build --release first)" >&2; exit 1; }
[ -d "$cli_target/lore-bin" ] || { echo "Missing build artifact: $cli_target/lore-bin (run cargo build --release first)" >&2; exit 1; }
cli="$stage/cli"
mkdir -p "$cli"
cp -p "$cli_target/keinestamp" "$cli/keinestamp"
copy_common "$cli" "$cli_target/lore-bin"
pack_tar "$cli" "$out/${prefix}_cli.tar.gz"

if [ "$CLI_ONLY" -eq 0 ]; then
  gui_target="$root/src-tauri/target/release"
  bundle="$gui_target/bundle"
  [ -x "$gui_target/keinestamp-tauri" ] || { echo "Missing build artifact: $gui_target/keinestamp-tauri (run cargo tauri build first)" >&2; exit 1; }
  [ -d "$gui_target/lore-bin" ] || { echo "Missing build artifact: $gui_target/lore-bin (run cargo tauri build first)" >&2; exit 1; }

  # 2) installers (normalized names)
  deb="$(find_one "$bundle/deb" '*.deb')"
  if [ -n "$deb" ]; then cp "$deb" "$out/${prefix}.deb"; else warn "deb bundle not found"; fi
  rpm="$(find_one "$bundle/rpm" '*.rpm')"
  if [ -n "$rpm" ]; then cp "$rpm" "$out/${prefix}.rpm"; else warn "rpm bundle not found"; fi
  appimage="$(find_one "$bundle/appimage" '*.AppImage')"
  if [ -n "$appimage" ]; then cp "$appimage" "$out/${prefix}.AppImage"; else warn "AppImage bundle not found"; fi

  pac=""
  pac_bundle="$bundle/pacman"
  if [ -d "$pac_bundle" ]; then
    pac="$(find_one "$pac_bundle" '*.pkg.tar.*')"
    if [ -z "$pac" ] && [ -f "$pac_bundle/PKGBUILD" ] && command -v makepkg >/dev/null 2>&1; then
      pm_dir="$stage/makepkg"
      mkdir -p "$pm_dir"
      cp "$pac_bundle/PKGBUILD" "$pm_dir/"
      [ -f "$pac_bundle/.SRCINFO" ] && cp "$pac_bundle/.SRCINFO" "$pm_dir/"
      find "$pac_bundle" -maxdepth 1 -type f ! -name 'PKGBUILD' ! -name '.SRCINFO' ! -name '*.pkg.tar.*' -exec cp {} "$pm_dir/" \;
      if (cd "$pm_dir" && makepkg -d -f >/dev/null 2>&1); then
        pac="$(find_one "$pm_dir" '*.pkg.tar.*')"
      else
        warn "makepkg failed; skipping Arch package"
      fi
    fi
  fi
  if [ -n "$pac" ]; then
    cp "$pac" "$out/${prefix}.pkg.tar.${pac##*.}"
  else
    warn "pacman package not found/skipped"
  fi

  # 3) portable GUI package
  portable="$stage/portable"
  mkdir -p "$portable"
  cp -p "$gui_target/keinestamp-tauri" "$portable/Keinestamp"
  copy_common "$portable" "$gui_target/lore-bin"
  pack_tar "$portable" "$out/${prefix}_portable.tar.gz"
fi

# 4) SHA-256 sums (LF line endings, `sha256sum -c` compatible)
(
  cd "$out"
  find . -maxdepth 1 -type f ! -name 'SHA256SUMS.txt' -printf '%f\n' | LC_ALL=C sort | while IFS= read -r f; do
    sha256sum -- "$f"
  done
) > "$stage/SHA256SUMS.txt"
mv "$stage/SHA256SUMS.txt" "$out/SHA256SUMS.txt"

echo
echo "Release artifacts ($VERSION / $PLATFORM) -> $out"
find "$out" -maxdepth 1 -type f -printf '%f\n' | LC_ALL=C sort | while IFS= read -r f; do
  printf '  %-52s %10s bytes\n' "$f" "$(stat -c %s "$out/$f")"
done
