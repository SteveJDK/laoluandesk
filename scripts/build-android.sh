#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

ABI="${1:-arm64-v8a}"
echo "=== Building laoluandesk Signed Release APK ($ABI) ==="

if [ -z "${VCPKG_ROOT:-}" ] || [ -z "${ANDROID_NDK_HOME:-}" ]; then
  echo "ERROR: Please export VCPKG_ROOT and ANDROID_NDK_HOME before running." >&2
  exit 1
fi

if [ ! -f flutter/lib/generated_bridge.dart ]; then
  echo "Generating Flutter-Rust bridge (--class-name Laoluandesk)..."
  flutter_rust_bridge_codegen \
    --rust-input ./src/flutter_ffi.rs \
    --dart-output ./flutter/lib/generated_bridge.dart \
    --c-output ./flutter/macos/Runner/bridge_generated.h \
    --class-name Laoluandesk
fi

./flutter/build_android_deps.sh "$ABI"

case "$ABI" in
  arm64-v8a)
    RUST_TARGET="aarch64-linux-android"
    SYSROOT_TRIPLE="aarch64-linux-android"
    FLUTTER_ARCH="android-arm64"
    ./flutter/ndk_arm64.sh
    ;;
  armeabi-v7a)
    RUST_TARGET="armv7-linux-androideabi"
    SYSROOT_TRIPLE="arm-linux-androideabi"
    FLUTTER_ARCH="android-arm"
    ./flutter/ndk_arm.sh
    ;;
  *)
    echo "Unsupported ABI: $ABI (expected arm64-v8a or armeabi-v7a)" >&2
    exit 1
    ;;
esac

mkdir -p "./flutter/android/app/src/main/jniLibs/$ABI"
cp "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/sysroot/usr/lib/$SYSROOT_TRIPLE/libc++_shared.so" \
   "./flutter/android/app/src/main/jniLibs/$ABI/"
cp "./target/$RUST_TARGET/release/libliblaoluandesk.so" \
   "./flutter/android/app/src/main/jniLibs/$ABI/liblaoluandesk.so"

pushd flutter
flutter pub get
flutter build apk --release --target-platform "$FLUTTER_ARCH" --split-per-abi
cp "build/app/outputs/flutter-apk/app-$ABI-release.apk" "../laoluandesk-1.5.5-android-$ABI.apk"
popd

echo "=== Signed Android APK ready: ==="
ls -lh "laoluandesk-1.5.5-android-$ABI.apk"
