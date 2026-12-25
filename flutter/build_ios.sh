#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
VERSION="${VERSION:-1.5.18}"

export IPHONEOS_DEPLOYMENT_TARGET="15.0"
IOS_SDK_PATH="$(xcrun --sdk iphoneos --show-sdk-path)"
export BINDGEN_EXTRA_CLANG_ARGS="-isysroot ${IOS_SDK_PATH} -target arm64-apple-ios15.0"
if [ -n "${VCPKG_ROOT:-}" ] && [ -d "${VCPKG_ROOT}/installed/arm64-ios/lib/pkgconfig" ]; then
  export SODIUM_USE_PKG_CONFIG=1
  export LIBSODIUM_STATIC=1
  export PKG_CONFIG_ALL_STATIC=1
  export PKG_CONFIG_ALLOW_CROSS=1
  if command -v brew >/dev/null 2>&1 && brew --prefix libsodium >/dev/null 2>&1; then
    export PKG_CONFIG_LIBDIR_aarch64_apple_darwin="$(brew --prefix libsodium)/lib/pkgconfig"
  fi
  export PKG_CONFIG_LIBDIR_aarch64_apple_ios="${VCPKG_ROOT}/installed/arm64-ios/lib/pkgconfig"
fi

pushd "${ROOT_DIR}"
cargo rustc --features flutter,hwcodec --release --target aarch64-apple-ios --lib -- --crate-type=staticlib

pushd flutter/ios
pod install || pod install --repo-update
popd

pushd flutter
flutter build ios --release --no-codesign
popd

APP_BUNDLE="flutter/build/ios/iphoneos/Runner.app"
rm -rf "${APP_BUNDLE}/_CodeSignature" "${APP_BUNDLE}/embedded.mobileprovision" ios_ipa_stage
mkdir -p ios_ipa_stage/Payload
cp -R "${APP_BUNDLE}" ios_ipa_stage/Payload/Runner.app
pushd ios_ipa_stage
ditto -c -k --sequesterRsrc --keepParent Payload "../laoluandesk-${VERSION}-ios-arm64-unsigned.ipa"
popd
rm -rf ios_ipa_stage
popd
