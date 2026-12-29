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

command -v cmake >/dev/null || { echo '构建 Opus 需要 CMake。' >&2; exit 1; }
cargo ndk -t arm64-v8a -P 26 -o apps/android/app/src/main/jniLibs build --release -p paneferry-mobile-core
(cd apps/android && ./gradlew assembleDebug)
apk="$PWD/apps/android/app/build/outputs/apk/debug/app-debug.apk"
# Inspect the actual stripped library in the APK, including on Linux CI.
library=$(mktemp "${TMPDIR:-/tmp}/paneferry-mobile.XXXXXXXX")
trap 'rm -f "$library"' EXIT
if ! unzip -p "$apk" lib/arm64-v8a/libpaneferry_mobile.so > "$library"; then
  echo 'APK 缺少 arm64-v8a 原生接收核心。' >&2
  exit 1
fi
llvm=("$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*/bin)
exports=$("${llvm[0]}/llvm-nm" -D --defined-only "$library" | awk '{print $NF}')
for method in Create Client OpenWindow OpenDisplay OpenAudio Command Close; do
  if ! grep -Fxq "Java_io_lanremoteapp_android_nativebridge_NativeBridge_native$method" <<< "$exports"; then
    echo "APK 缺少 JNI 导出 native$method。" >&2
    exit 1
  fi
done
alignments=$("${llvm[0]}/llvm-readelf" -lW "$library" | awk '$1 == "LOAD" {print $NF}')
while read -r alignment; do
  if (( alignment < 16384 )); then
    echo 'APK 原生库未满足 16 KB ELF 对齐。' >&2
    exit 1
  fi
done <<< "$alignments"
printf 'APK  %s (%s bytes)\n' "$apk" "$(wc -c < "$apk" | tr -d ' ')"
