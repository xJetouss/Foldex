#!/usr/bin/env bash
# Lokale KI für die Android-APK bauen: llama.cpp (llama-server), stable-diffusion.cpp (sd-cli) und ONNX Runtime
# für arm64-v8a und x86_64. Android verbietet das Ausführen heruntergeladener Programme (W^X) – deshalb kommen
# die Programme als lib*.so in die APK (android/runtime_libs/<ABI>/) und laufen aus dem Bibliotheksordner der App.
#
# Aufruf (Git Bash):  tools/build-android-ai.sh            – alles, was noch fehlt
#                     tools/build-android-ai.sh --force    – alles neu
# Braucht: Android-SDK mit NDK und CMake (SDK-Manager), git. Quellen landen in android/native-src (ignoriert).
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT="$PWD"
FORCE=0
[ "${1:-}" = "--force" ] && FORCE=1

SDK="${ANDROID_HOME:-$LOCALAPPDATA/Android/Sdk}"
SDK="${SDK//\\//}"
NDK="${ANDROID_NDK_ROOT:-$(ls -d "$SDK"/ndk/* | sort -V | tail -1)}"
NDK="${NDK//\\//}"
CMAKE_DIR="$(ls -d "$SDK"/cmake/* | sort -V | tail -1)"
NINJA="$CMAKE_DIR/bin/ninja"
[ -x "$NINJA" ] || [ -x "$NINJA.exe" ] || { echo "FEHLER: ninja aus dem SDK-CMake fehlt ($CMAKE_DIR)"; exit 1; }
STRIP="$(ls "$NDK"/toolchains/llvm/prebuilt/*/bin/llvm-strip* | head -1)"
API=26
# parallele Compiler-Jobs: wenige, damit der PC benutzbar bleibt (stable-diffusion.cpp braucht je Job viel RAM)
JOBS="${JOBS:-1}"

LLAMA_TAG=b12110          # wie die Desktop-Pakete in src/localllm.rs
SD_REV=984eb06            # stable-diffusion.cpp master-1047-984eb06
ORT_VER=1.22.0            # passend zu ort 2.0.0-rc.10 (src/localai.rs)

SRC="$ROOT/android/native-src"
OUT="$ROOT/android/runtime_libs"
mkdir -p "$SRC"

if [ ! -d "$SRC/llama.cpp" ]; then
    git clone --depth 1 --branch "$LLAMA_TAG" https://github.com/ggml-org/llama.cpp.git "$SRC/llama.cpp"
fi
if [ ! -d "$SRC/stable-diffusion.cpp" ]; then
    git clone https://github.com/leejet/stable-diffusion.cpp.git "$SRC/stable-diffusion.cpp"
    git -C "$SRC/stable-diffusion.cpp" checkout "$SD_REV"
    git -C "$SRC/stable-diffusion.cpp" submodule update --init --recursive
fi

# gemeinsame CMake-Schalter: statisch gegen libc++ (keine libc++_shared.so nötig), nur CPU
common() {
    local abi="$1"
    echo -G Ninja "-DCMAKE_MAKE_PROGRAM=$NINJA" \
        "-DCMAKE_TOOLCHAIN_FILE=$NDK/build/cmake/android.toolchain.cmake" \
        "-DANDROID_ABI=$abi" "-DANDROID_PLATFORM=android-$API" -DANDROID_STL=c++_static \
        -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DGGML_NATIVE=OFF -DGGML_OPENMP=OFF \
        -DGGML_LLAMAFILE=ON
}
# Prozessor-Befehle: arm64 ab ARMv8.2 mit dotprod/fp16 (alle Pixel ab 4, praktisch alle Telefone seit 2019);
# x86_64 = Emulator/Chromebooks
cpu_flags() {
    case "$1" in
        arm64-v8a) echo "-DGGML_CPU_ARM_ARCH=armv8.2-a+dotprod+fp16" ;;
        x86_64) echo "-DGGML_SSE42=ON -DGGML_AVX=OFF -DGGML_AVX2=OFF -DGGML_FMA=OFF -DGGML_F16C=OFF -DGGML_AVX512=OFF" ;;
    esac
}

build_llama() {
    local abi="$1" b="$SRC/build-llama-$1"
    [ "$FORCE" = 0 ] && [ -f "$OUT/$abi/libllama-server.so" ] && return
    # shellcheck disable=SC2046
    cmake -S "$SRC/llama.cpp" -B "$b" $(common "$abi") $(cpu_flags "$abi") \
        -DLLAMA_OPENSSL=OFF -DLLAMA_CURL=OFF -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_EXAMPLES=OFF \
        -DLLAMA_BUILD_SERVER=ON -DLLAMA_BUILD_TOOLS=ON -DLLAMA_BUILD_APP=OFF -DLLAMA_SUBPROCESS=OFF -DLLAMA_USE_PREBUILT_UI=OFF -DLLAMA_BUILD_UI=OFF
    cmake --build "$b" --target llama-server -j "$JOBS"
    mkdir -p "$OUT/$abi"
    "$STRIP" -o "$OUT/$abi/libllama-server.so" "$(find "$b/bin" -name 'llama-server*' -type f | head -1)"
}

build_sd() {
    local abi="$1" b="$SRC/build-sd-$1"
    [ "$FORCE" = 0 ] && [ -f "$OUT/$abi/libsd-cli.so" ] && return
    # shellcheck disable=SC2046
    cmake -S "$SRC/stable-diffusion.cpp" -B "$b" $(common "$abi") $(cpu_flags "$abi") \
        -DSD_BUILD_EXAMPLES=ON -DSD_WEBM=OFF
    cmake --build "$b" --target sd-cli -j "$JOBS"
    mkdir -p "$OUT/$abi"
    "$STRIP" -o "$OUT/$abi/libsd-cli.so" "$(find "$b/bin" -name 'sd-cli*' -type f | head -1)"
}

# ONNX Runtime: offizielles Android-Paket von Microsoft (Maven Central), daraus nur die .so
fetch_ort() {
    [ "$FORCE" = 0 ] && [ -f "$OUT/arm64-v8a/libonnxruntime.so" ] && [ -f "$OUT/x86_64/libonnxruntime.so" ] && return
    local aar="$SRC/onnxruntime-android-$ORT_VER.aar" d="$SRC/ort-aar"
    [ -f "$aar" ] || curl -fL -o "$aar" "https://repo1.maven.org/maven2/com/microsoft/onnxruntime/onnxruntime-android/$ORT_VER/onnxruntime-android-$ORT_VER.aar"
    rm -rf "$d"; mkdir -p "$d"
    unzip -q -o "$aar" jni/arm64-v8a/libonnxruntime.so jni/x86_64/libonnxruntime.so -d "$d"
    for abi in arm64-v8a x86_64; do
        mkdir -p "$OUT/$abi"
        cp "$d/jni/$abi/libonnxruntime.so" "$OUT/$abi/"
    done
}

fetch_ort
for abi in arm64-v8a x86_64; do
    build_llama "$abi"
    build_sd "$abi"
done
ls -l "$OUT"/*/
echo "Fertig: $OUT"
