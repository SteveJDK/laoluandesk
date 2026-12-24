#!/usr/bin/env bash
# Fast local Arch Linux x86_64 (.pkg.tar.zst) builder on cachyos-t3 using persistent Docker cache
# (reuses Docker volume laoluandesk-arch-cache for Rust/Flutter/pacman/cargo).
set -euo pipefail
cd "$(dirname "$0")/.."

REPO_HOST="$(pwd)"
HOST_UID="$(id -u)"
HOST_GID="$(id -g)"
VERSION="$(grep -m1 '^version = ' Cargo.toml | sed -E 's/version = "(.*)"/\1/')"

echo "=== Building laoluandesk ${VERSION} Arch Linux (x86_64) locally via laoluandesk-arch-cache ==="
docker run --rm \
  -v "${REPO_HOST}:/work" \
  -v laoluandesk-arch-cache:/cache \
  archlinux:base-devel bash -ec '
    set -euo pipefail
    pacman -Sy --cachedir /cache/pacman-pkg --noconfirm --needed \
      git curl wget unzip zip tar zstd gcc clang llvm pkgconf cmake meson ninja make python \
      gtk3 xdotool libxcb libxfixes alsa-lib libpulse libva libappindicator-gtk3 \
      gst-plugins-base gst-plugin-pipewire opus libvpx aom libyuv libsodium pam libdrm libglvnd >/dev/null

    export RUSTUP_HOME=/cache/rustup
    export CARGO_HOME=/cache/cargo
    export PUB_CACHE=/cache/pub-cache
    export PATH="/cache/flutter/bin:/cache/cargo/bin:$PATH"
    git config --global --add safe.directory "*"

    mkdir -p /opt/pkgconfig
    cat > /opt/pkgconfig/libyuv.pc <<EOF
prefix=/usr
exec_prefix=\${prefix}
libdir=\${exec_prefix}/lib
includedir=\${prefix}/include
Name: libyuv
Description: YUV scaling and conversion library
Version: 1.0.0
Libs: -L\${libdir} -lyuv
Cflags: -I\${includedir}
EOF
    export PKG_CONFIG_PATH="/opt/pkgconfig:/usr/lib/pkgconfig:/usr/share/pkgconfig"
    export SODIUM_USE_PKG_CONFIG=1
    export CXXFLAGS="-include cstdint"

    cd /work
    pushd flutter >/dev/null && flutter pub get --enforce-lockfile && popd >/dev/null
    cargo build --locked --features flutter,unix-file-copy-paste,drm,drm-wake,linux-pkg-config --lib --release
    python3 -c "import build; build.ffi_bindgen_function_refactor()"
    pushd flutter >/dev/null
    flutter build linux --release
    strip build/linux/x64/release/bundle/lib/liblaoluandesk.so
    popd >/dev/null
    python3 -c "import build; build.build_libdrmtap_so()"

    useradd -m builder
    chown -R builder:builder /work/res /work/third_party/libdrmtap/build-pkg
    su builder -c "cd /work/res && HBB=/work FLUTTER=1 makepkg -fd"
    chown -R '"${HOST_UID}:${HOST_GID}"' /work/res /work/third_party/libdrmtap/build-pkg /work/target /work/flutter/build 2>/dev/null || true
  '

PKGREL="$(grep -m1 '^pkgrel=' res/PKGBUILD | cut -d= -f2)"
cp -f "res/laoluandesk-${VERSION}-${PKGREL}-x86_64.pkg.tar.zst" "../laoluandesk-${VERSION}-${PKGREL}-x86_64.pkg.tar.zst"
echo "=== Local Arch package ready: ../laoluandesk-${VERSION}-${PKGREL}-x86_64.pkg.tar.zst ==="
ls -lh "../laoluandesk-${VERSION}-${PKGREL}-x86_64.pkg.tar.zst"
