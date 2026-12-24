#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

echo "=== Building laoluandesk for Arch Linux (x86_64) ==="
export CXXFLAGS="${CXXFLAGS:-} -include cstdint"

BUILD_ARGS=(--flutter --unix-file-copy-paste)
if [ -n "${VCPKG_ROOT:-}" ]; then
  echo "Using VCPKG_ROOT=$VCPKG_ROOT (with hwcodec)"
  BUILD_ARGS+=(--hwcodec)
else
  echo "Using Arch system libraries via pkg-config (--linux-pkg-config)"
  TMP_PC_DIR="$(mktemp -d)"
  trap 'rm -rf "$TMP_PC_DIR"' EXIT
  cat > "$TMP_PC_DIR/libyuv.pc" <<'EOF'
prefix=/usr
exec_prefix=${prefix}
libdir=${exec_prefix}/lib
includedir=${prefix}/include

Name: libyuv
Description: YUV scaling and conversion library
Version: 1.0.0
Libs: -L${libdir} -lyuv
Cflags: -I${includedir}
EOF
  export PKG_CONFIG_PATH="$TMP_PC_DIR:/usr/lib/pkgconfig:/usr/share/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
  export SODIUM_USE_PKG_CONFIG=1
  BUILD_ARGS+=(--linux-pkg-config)
fi

if [ ! -f flutter/lib/generated_bridge.dart ]; then
  echo "Generating Flutter-Rust bridge (--class-name Laoluandesk)..."
  CLANG_INC="$(clang -print-resource-dir)/include"
  flutter_rust_bridge_codegen \
    --rust-input ./src/flutter_ffi.rs \
    --dart-output ./flutter/lib/generated_bridge.dart \
    --c-output ./flutter/macos/Runner/bridge_generated.h \
    --class-name Laoluandesk \
    --llvm-compiler-opts="-I${CLANG_INC} -std=gnu11"
fi

pushd flutter
flutter pub get --enforce-lockfile
popd

python3 ./build.py "${BUILD_ARGS[@]}"
echo "=== Arch package ready: ==="
ls -lh res/laoluandesk-*.pkg.tar.zst
