#!/usr/bin/env bash
# The tests on this machine, then clippy and a release build for aarch64
# Android. The tests need GStreamer's development files and base plugins; the
# rest needs the GStreamer Android SDK (GSTREAMER_ROOT_ANDROID, or gst.root in
# local.properties) and an NDK (ANDROID_NDK_HOME, or the newest in
# $ANDROID_HOME/ndk).
set -euo pipefail
cd "$(dirname "$0")/.."

lock=()
if [ -f Cargo.lock ]; then lock=(--locked); fi
# Before the Android pkg-config settings, which would break a host build.
(set -x; cargo clippy "${lock[@]}" --lib --tests; cargo test "${lock[@]}" --lib)

gst=${GSTREAMER_ROOT_ANDROID:-}
if [ -z "$gst" ] && [ -f local.properties ]; then
  gst=$(sed -n 's/^gst\.root=//p' local.properties)
fi
if [ ! -d "$gst/arm64/lib/pkgconfig" ]; then
  echo "no GStreamer Android SDK: set GSTREAMER_ROOT_ANDROID, or gst.root in local.properties" >&2
  exit 2
fi
ndk=${ANDROID_NDK_HOME:-}
if [ -z "$ndk" ]; then
  ndk=$(printf '%s\n' "${ANDROID_HOME:?set ANDROID_HOME or ANDROID_NDK_HOME}"/ndk/* | sort -V | tail -n 1)
fi
linker="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android27-clang"
if [ ! -x "$linker" ]; then
  echo "no NDK compiler at $linker" >&2
  exit 2
fi

export PKG_CONFIG_ALLOW_CROSS=1
export PKG_CONFIG_PATH="$gst/arm64/lib/pkgconfig"
export PKG_CONFIG_LIBDIR="$gst/arm64/lib/pkgconfig"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$linker"

set -x
cargo clippy "${lock[@]}" --release --target aarch64-linux-android
cargo build "${lock[@]}" --release --target aarch64-linux-android
