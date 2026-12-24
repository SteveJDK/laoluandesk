#!/usr/bin/env bash
# Fast local Android arm64-v8a Release APK builder on cachyos-t3 using persistent Docker cache
# (mounts host $HOME/Android/Sdk + persistent volume laoluandesk-arch-cache for Rust/Flutter/vcpkg/Gradle).
set -euo pipefail
cd "$(dirname "$0")/.."

REPO_HOST="$(pwd)"
HOST_UID="$(id -u)"
HOST_GID="$(id -g)"
ANDROID_SDK_HOST="${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}"
ABI="${1:-arm64-v8a}"
VERSION="$(grep -m1 '^version = ' Cargo.toml | sed -E 's/version = "(.*)"/\1/')"

if [ "$ABI" = "arm64-v8a" ]; then
  RUST_TARGET="aarch64-linux-android"
  FLUTTER_ARCH="android-arm64"
  NDK_SCRIPT="./flutter/ndk_arm64.sh"
  SYSROOT_TRIPLE="aarch64-linux-android"
else
  RUST_TARGET="armv7-linux-androideabi"
  FLUTTER_ARCH="android-arm"
  NDK_SCRIPT="./flutter/ndk_arm.sh"
  SYSROOT_TRIPLE="arm-linux-androideabi"
fi

NDK_DIR_NAME="$(ls -1 "$ANDROID_SDK_HOST/ndk" | sort -V | tail -n1)"
if [ -z "$NDK_DIR_NAME" ]; then
  echo "ERROR: No NDK found under $ANDROID_SDK_HOST/ndk" >&2
  exit 1
fi

echo "=== Building laoluandesk ${VERSION} Android (${ABI}) locally via laoluandesk-arch-cache (16 cores) ==="
docker run --rm \
  -v "${REPO_HOST}:/work" \
  -v "${ANDROID_SDK_HOST}:/android-sdk" \
  -v laoluandesk-arch-cache:/cache \
  archlinux:base-devel bash -ec '
    if ! grep -q "^\[multilib\]" /etc/pacman.conf; then
      printf "\n[multilib]\nInclude = /etc/pacman.d/mirrorlist\n" >> /etc/pacman.conf
    fi
    pacman -Sy --cachedir /cache/pacman-pkg --noconfirm --needed \
      git curl wget unzip zip tar zstd python cmake ninja clang llvm \
      nasm yasm pkgconf jdk17-openjdk lib32-glibc >/dev/null

    export JAVA_HOME=/usr/lib/jvm/java-17-openjdk
    export ANDROID_HOME=/android-sdk
    export ANDROID_SDK_ROOT=/android-sdk
    export ANDROID_NDK_HOME="/android-sdk/ndk/'"${NDK_DIR_NAME}"'"
    export ANDROID_NDK_ROOT="$ANDROID_NDK_HOME"
    export BINDGEN_EXTRA_CLANG_ARGS="--sysroot=${ANDROID_NDK_HOME}/toolchains/llvm/prebuilt/linux-x86_64/sysroot"
    export RUSTUP_HOME=/cache/rustup
    export CARGO_HOME=/cache/cargo
    export CARGO_TARGET_DIR=/cache/target-android
    export PUB_CACHE=/cache/pub-cache
    export GRADLE_USER_HOME=/cache/gradle
    export VCPKG_ROOT=/cache/vcpkg
    export PATH="$JAVA_HOME/bin:/cache/flutter/bin:/cache/cargo/bin:$PATH"

    git config --global --add safe.directory "*"
    if ! grep -q "maven-central.storage-download.googleapis.com" /cache/flutter/packages/flutter_tools/gradle/src/main/groovy/flutter.groovy 2>/dev/null; then
      sed -i '\''s|mavenCentral()|maven { url = uri("https://maven-central.storage-download.googleapis.com/maven2/") }\n        mavenCentral()|g'\'' \
        /cache/flutter/packages/flutter_tools/gradle/settings.gradle.kts \
        /cache/flutter/packages/flutter_tools/gradle/src/main/kotlin/dependency_version_checker.gradle.kts 2>/dev/null || true
      sed -i '\''s|mavenCentral()|maven { url "https://maven-central.storage-download.googleapis.com/maven2/" }\n        mavenCentral()|g'\'' \
        /cache/flutter/packages/flutter_tools/gradle/resolve_dependencies.gradle \
        /cache/flutter/packages/flutter_tools/gradle/src/main/groovy/flutter.groovy 2>/dev/null || true
    fi

    # Ensure Rust Android target & cargo-ndk are cached
    rustup target add '"${RUST_TARGET}"'
    if [ ! -x /cache/cargo/bin/cargo-ndk ]; then
      cargo install cargo-ndk --version 3.1.2 --locked
    fi

    # Ensure vcpkg Android dependencies are cached
    if [ ! -d /cache/vcpkg/.git ]; then
      git clone https://github.com/microsoft/vcpkg.git /cache/vcpkg
      pushd /cache/vcpkg >/dev/null
      git checkout 9e593bb18ea69cc5095e012465dcd675a822ed0d
      ./bootstrap-vcpkg.sh -disableMetrics
      popd >/dev/null
    fi

    cd /work
    if [ ! -d "/cache/vcpkg/installed/arm64-android" ] && [ "'"${ABI}"'" = "arm64-v8a" ]; then
      ./flutter/build_android_deps.sh "'"${ABI}"'"
    fi

    STORE_PW="$(grep "^storePassword=" flutter/android/key.properties | cut -d= -f2-)"
    KEY_PW="$(grep "^keyPassword=" flutter/android/key.properties | cut -d= -f2-)"
    KEY_ALIAS="$(grep "^keyAlias=" flutter/android/key.properties | cut -d= -f2-)"
    export ANDROID_KEY_ALIAS="$KEY_ALIAS"
    export ANDROID_STORE_PASSWORD="$STORE_PW"
    export ANDROID_KEY_PASSWORD="$KEY_PW"

    '"${NDK_SCRIPT}"'
    mkdir -p "./flutter/android/app/src/main/jniLibs/'"${ABI}"'"
    cp "${ANDROID_NDK_HOME}/toolchains/llvm/prebuilt/linux-x86_64/sysroot/usr/lib/'"${SYSROOT_TRIPLE}"'/libc++_shared.so" \
      "./flutter/android/app/src/main/jniLibs/'"${ABI}"'/"
    cp "${CARGO_TARGET_DIR}/'"${RUST_TARGET}"'/release/libliblaoluandesk.so" \
      "./flutter/android/app/src/main/jniLibs/'"${ABI}"'/liblaoluandesk.so"

    pushd flutter >/dev/null
    flutter pub get --enforce-lockfile
    flutter build apk --release --target-platform "'"${FLUTTER_ARCH}"'" --split-per-abi
    cp -f "build/app/outputs/flutter-apk/app-'"${ABI}"'-release.apk" "/work/laoluandesk-'"${VERSION}"'-android-'"${ABI}"'.apk"
    popd >/dev/null

    chown '"${HOST_UID}:${HOST_GID}"' "/work/laoluandesk-'"${VERSION}"'-android-'"${ABI}"'.apk"
    chown -R '"${HOST_UID}:${HOST_GID}"' /work/target /work/flutter/build /work/flutter/android/app/src/main/jniLibs 2>/dev/null || true
  '

mv -f "laoluandesk-${VERSION}-android-${ABI}.apk" "../laoluandesk-${VERSION}-android-${ABI}.apk"
git checkout -- flutter/pubspec.lock 2>/dev/null || true
echo "=== Local Android APK ready: ../laoluandesk-${VERSION}-android-${ABI}.apk ==="
ls -lh "../laoluandesk-${VERSION}-android-${ABI}.apk"
