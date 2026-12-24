#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
VERSION="${VERSION:-1.5.11}"

export IPHONEOS_DEPLOYMENT_TARGET="15.0"
IOS_SDK_PATH="$(xcrun --sdk iphoneos --show-sdk-path)"
export BINDGEN_EXTRA_CLANG_ARGS="-isysroot ${IOS_SDK_PATH} -target arm64-apple-ios15.0"
if [ -n "${VCPKG_ROOT:-}" ] && [ -d "${VCPKG_ROOT}/installed/arm64-ios/lib" ]; then
  export SODIUM_LIB_DIR="${VCPKG_ROOT}/installed/arm64-ios/lib"
fi

pushd "${ROOT_DIR}"
cargo build --features flutter,hwcodec --release --target aarch64-apple-ios --lib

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
