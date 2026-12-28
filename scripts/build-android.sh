#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Library/Android/sdk}"

if [[ -z ${ANDROID_NDK_HOME:-} ]]; then
  # Sort dotted revisions numerically, including on macOS without GNU sort.
  ANDROID_NDK_HOME=$(
    for ndk in "$ANDROID_HOME"/ndk/*; do
      [[ -f "$ndk/source.properties" ]] && basename "$ndk" || continue
    done | sort -t. -k1,1n -k2,2n -k3,3n -k4,4n | tail -n 1
  )
  ANDROID_NDK_HOME="$ANDROID_HOME/ndk/$ANDROID_NDK_HOME"
fi
export ANDROID_NDK_HOME
if [[ ! -f "$ANDROID_NDK_HOME/source.properties" ]]; then
  echo '找不到 Android NDK，请检查 ANDROID_HOME 和 ANDROID_NDK_HOME。' >&2
  exit 1
fi

cargo ndk -t arm64-v8a -P 26 -o apps/android/app/src/main/jniLibs build --release -p paneferry-mobile-core
(cd apps/android && ./gradlew assembleDebug)
apk="$PWD/apps/android/app/build/outputs/apk/debug/app-debug.apk"
if ! unzip -Z1 "$apk" | grep -Fx 'lib/arm64-v8a/libpaneferry_mobile.so' >/dev/null; then
  echo 'APK 缺少 arm64-v8a 原生接收核心。' >&2
  exit 1
fi
printf 'APK  %s (%s bytes)\n' "$apk" "$(wc -c < "$apk" | tr -d ' ')"
