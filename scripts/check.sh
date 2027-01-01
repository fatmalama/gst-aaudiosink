#!/usr/bin/env bash
# Clippy and a release build for aarch64 Android. Needs the GStreamer Android
# SDK (GSTREAMER_ROOT_ANDROID, or gst.root in local.properties) and an NDK
# (ANDROID_NDK_HOME, or the newest in $ANDROID_HOME/ndk).
set -euo pipefail
cd "$(dirname "$0")/.."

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

export PKG_CONFIG_ALLOW_CROSS=1
export PKG_CONFIG_PATH="$gst/arm64/lib/pkgconfig"
export PKG_CONFIG_LIBDIR="$gst/arm64/lib/pkgconfig"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android27-clang"

lock=()
if [ -f Cargo.lock ]; then lock=(--locked); fi
set -x
cargo clippy "${lock[@]}" --release --target aarch64-linux-android
cargo build "${lock[@]}" --release --target aarch64-linux-android
