#!/usr/bin/env bash
# Builds the Arch Linux package (packaging/arch/PKGBUILD) inside an archlinux
# container, so it works from macOS too. The result lands in dist/arch/.
#
#   scripts/build-arch.sh            # x86_64
#
# Cargo's registry and build directory live in Docker volumes, so rebuilds
# are incremental.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
mkdir -p "$root/dist/arch"

docker run --rm --platform linux/amd64 \
  -v "$root":/repo:ro \
  -v "$root/dist/arch":/out \
  -v prism-arch-cargo:/home/builder/.cargo \
  -v prism-arch-target:/target \
  archlinux:base-devel bash -euo pipefail -c '
    # pacman 7 sandboxes downloads with seccomp, which x86 emulation lacks
    sed -i "s/^\[options\]/[options]\nDisableSandbox/" /etc/pacman.conf
    pacman -Syu --noconfirm --needed rust nodejs pnpm webkit2gtk-4.1 gtk3 \
      libayatana-appindicator polkit iproute2 hicolor-icon-theme rsync >/dev/null
    useradd -m builder 2>/dev/null || true
    # a copy without the host build output (macOS node_modules, target/)
    rsync -a --delete --exclude /.git --exclude /target --exclude /dist \
      --exclude /ui/node_modules --exclude /ui/dist --exclude /src-tauri/binaries \
      --exclude /src-tauri/gen/android /repo/ /build/
    chown -R builder: /build /target /home/builder/.cargo
    cd /build/packaging/arch
    su builder -c "CARGO_TARGET_DIR=/target makepkg -f --noconfirm"
    cp -v ./*.pkg.tar.zst /out/
  '
ls -la "$root/dist/arch"
