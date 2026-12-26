#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
NDK_DIR="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"
if [[ -z "${NDK_DIR}" ]]; then
  echo "error: set ANDROID_NDK_HOME to your Android NDK directory" >&2
  exit 1
fi

HOST_OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
case "${HOST_OS}" in
  linux*)  PREBUILT="linux-x86_64" ;;
  darwin*) PREBUILT="darwin-x86_64" ;;
  *) echo "error: unsupported host OS ${HOST_OS}" >&2; exit 1 ;;
esac

TOOLCHAIN_BIN="${NDK_DIR}/toolchains/llvm/prebuilt/${PREBUILT}/bin"
export PATH="${TOOLCHAIN_BIN}:${PATH}"

export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="${TOOLCHAIN_BIN}/aarch64-linux-android26-clang"
export CC_aarch64_linux_android="${TOOLCHAIN_BIN}/aarch64-linux-android26-clang"
export AR_aarch64_linux_android="${TOOLCHAIN_BIN}/llvm-ar"

export CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER="${TOOLCHAIN_BIN}/x86_64-linux-android26-clang"
export CC_x86_64_linux_android="${TOOLCHAIN_BIN}/x86_64-linux-android26-clang"
export AR_x86_64_linux_android="${TOOLCHAIN_BIN}/llvm-ar"

cd "${REPO_ROOT}"

echo "Building libquicshare_ffi.so for arm64-v8a..."
cargo build --release -p quicshare-ffi --target aarch64-linux-android

echo "Building libquicshare_ffi.so for x86_64..."
cargo build --release -p quicshare-ffi --target x86_64-linux-android

ARM_OUT="${REPO_ROOT}/apps/android/app/src/main/jniLibs/arm64-v8a"
X86_OUT="${REPO_ROOT}/apps/android/app/src/main/jniLibs/x86_64"
mkdir -p "${ARM_OUT}" "${X86_OUT}"

cp "${REPO_ROOT}/target/aarch64-linux-android/release/libquicshare_ffi.so" "${ARM_OUT}/libquicshare_ffi.so"
cp "${REPO_ROOT}/target/x86_64-linux-android/release/libquicshare_ffi.so" "${X86_OUT}/libquicshare_ffi.so"

KOTLIN_OUT="${REPO_ROOT}/apps/android/app/src/main/java"
mkdir -p "${KOTLIN_OUT}"

echo "Generating Kotlin UniFFI bindings..."
cargo run -p quicshare-ffi --features bindgen-cli --bin uniffi-bindgen -- \
  generate \
  --library "${ARM_OUT}/libquicshare_ffi.so" \
  --language kotlin \
  --out-dir "${KOTLIN_OUT}"

echo "Done: .so libraries and Kotlin bindings generated."
