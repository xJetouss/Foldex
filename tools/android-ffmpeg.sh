#!/usr/bin/env bash
# ffmpeg für die Android-APK bauen (LGPL, ohne GPL- und Nonfree-Teile) – unter Linux oder WSL.
#
# Ergebnis: android/runtime_libs/<abi>/lib*.so  (cargo-apk packt den Ordner als native Bibliotheken in die APK;
# Android entpackt sie nach nativeLibraryDir – nur dort darf eine App Programme ausführen, W^X).
#   libffmpeg.so / libffprobe.so   die Programme ffmpeg und ffprobe (ausführbare Dateien, nur „lib…so“ benannt)
#   libavcodec.so, libavformat.so … die gemeinsamen ffmpeg-Bibliotheken (ohne Versionsnummer im Namen)
#   libmp3lame.so, libopus.so       MP3- und Opus-Encoder (LGPL bzw. BSD)
#   AV1-Dekoder dav1d (BSD) steckt statisch in libavcodec.so
#
# Aufruf:  tools/android-ffmpeg.sh [Arbeitsordner]       (Standard: ~/ffa)
# Braucht: curl, make, nasm, unzip, pkg-config, meson, ninja. Lädt NDK r28c, ffmpeg, LAME, Opus und dav1d von den
# offiziellen Seiten. Anderer Zielordner: FOLDEX_FFMPEG_DEST=/pfad (darin <abi>/…).
set -euo pipefail

FFMPEG_VER=9.1
LAME_VER=3.100
OPUS_VER=1.5.2
DAV1D_VER=1.5.5
NDK_VER=r28c
API=26

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DEST="${FOLDEX_FFMPEG_DEST:-$ROOT/android/runtime_libs}"
W="${1:-$HOME/ffa}"
mkdir -p "$W"
cd "$W"
JOBS="${JOBS:-$(nproc)}"   # weniger Last: JOBS=2

fetch() { [ -f "$2" ] || curl -fsSL -o "$2" "$1"; }
fetch "https://dl.google.com/android/repository/android-ndk-$NDK_VER-linux.zip" "ndk.zip"
[ -d "android-ndk-$NDK_VER" ] || unzip -q ndk.zip
fetch "https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VER.tar.xz" "ffmpeg-$FFMPEG_VER.tar.xz"
fetch "https://downloads.sourceforge.net/project/lame/lame/$LAME_VER/lame-$LAME_VER.tar.gz" "lame-$LAME_VER.tar.gz"
fetch "https://downloads.xiph.org/releases/opus/opus-$OPUS_VER.tar.gz" "opus-$OPUS_VER.tar.gz"
fetch "https://downloads.videolan.org/pub/videolan/dav1d/$DAV1D_VER/dav1d-$DAV1D_VER.tar.xz" "dav1d-$DAV1D_VER.tar.xz"
TC="$W/android-ndk-$NDK_VER/toolchains/llvm/prebuilt/linux-x86_64"
SYSROOT="$TC/sysroot"

# Encoder: nur was Foldex beim Umwandeln/Schneiden nutzt (Decoder, Demuxer, Muxer und Filter bleiben alle drin –
# die Vorschau soll möglichst jede Datei abspielen). H.264/H.265 kodiert das Telefon selbst (MediaCodec, Hardware).
ENCODERS="aac ac3 alac flac mp2 wmav2 opus vorbis libmp3lame libopus pcm_s16le pcm_s16be pcm_s24le pcm_f32le pcm_u8 \
mpeg4 mpeg2video msmpeg4v2 wmv2 mjpeg png gif bmp tiff rawvideo ffv1 h264_mediacodec hevc_mediacodec \
ssa ass srt subrip webvtt mov_text wrapped_avframe"

build_abi() {
    local abi="$1" triple="$2" arch="$3" cpu="$4"
    local cc="$TC/bin/$triple$API-clang"
    local pre="$W/out/$abi"
    mkdir -p "$pre" "$W/build/$abi"
    export PKG_CONFIG_LIBDIR="$pre/lib/pkgconfig" PKG_CONFIG_PATH=""

    # LAME (LGPL)
    if [ ! -f "$pre/lib/libmp3lame.so" ]; then
        rm -rf "$W/build/$abi/lame" && mkdir -p "$W/build/$abi/lame" && tar xzf "lame-$LAME_VER.tar.gz" -C "$W/build/$abi/lame" --strip-components=1
        (cd "$W/build/$abi/lame" && CC="$cc" AR="$TC/bin/llvm-ar" RANLIB="$TC/bin/llvm-ranlib" CFLAGS="-O2 -fPIC" LDFLAGS="-Wl,--undefined-version -Wl,-z,max-page-size=16384" \
            ./configure --host="$triple" --prefix="$pre" --enable-shared --disable-static --disable-frontend --disable-decoder --disable-gtktest >/dev/null \
            && sed -i 's/^\(library_names_spec=\).*/\1"\\$libname\\$shared_ext"/; s/^\(soname_spec=\).*/\1"\\$libname\\$shared_ext"/' libtool \
            && make -j"$JOBS" >/dev/null && make install >/dev/null)
    fi
    # Opus (BSD)
    if [ ! -f "$pre/lib/libopus.so" ]; then
        rm -rf "$W/build/$abi/opus" && mkdir -p "$W/build/$abi/opus" && tar xzf "opus-$OPUS_VER.tar.gz" -C "$W/build/$abi/opus" --strip-components=1
        (cd "$W/build/$abi/opus" && CC="$cc" AR="$TC/bin/llvm-ar" RANLIB="$TC/bin/llvm-ranlib" CFLAGS="-O2 -fPIC" LDFLAGS="-Wl,--undefined-version -Wl,-z,max-page-size=16384" \
            ./configure --host="$triple" --prefix="$pre" --enable-shared --disable-static --disable-doc --disable-extra-programs >/dev/null \
            && sed -i 's/^\(library_names_spec=\).*/\1"\\$libname\\$shared_ext"/; s/^\(soname_spec=\).*/\1"\\$libname\\$shared_ext"/' libtool \
            && make -j"$JOBS" >/dev/null && make install >/dev/null)
    fi

    # dav1d (BSD, AV1-Dekoder) – statisch, landet in libavcodec.so
    if [ ! -f "$pre/lib/libdav1d.a" ]; then
        local d="$W/build/$abi/dav1d"
        rm -rf "$d" && mkdir -p "$d" && tar xJf "dav1d-$DAV1D_VER.tar.xz" -C "$d" --strip-components=1
        cat > "$d/cross.txt" <<EOF
[binaries]
c = '$cc'
ar = '$TC/bin/llvm-ar'
strip = '$TC/bin/llvm-strip'
nasm = 'nasm'
[host_machine]
system = 'android'
cpu_family = '$arch'
cpu = '$arch'
endian = 'little'
EOF
        (cd "$d" && meson setup b --cross-file cross.txt --prefix="$pre" --libdir=lib --buildtype=release \
            -Ddefault_library=static -Db_staticpic=true -Denable_tools=false -Denable_tests=false >/dev/null \
            && ninja -C b install >/dev/null) || { echo "dav1d ($abi) fehlgeschlagen"; exit 1; }
    fi

    # ffmpeg (LGPL 2.1+: kein --enable-gpl, kein --enable-nonfree)
    local src="$W/build/$abi/ffmpeg"
    rm -rf "$src" && mkdir -p "$src" && tar xJf "ffmpeg-$FFMPEG_VER.tar.xz" -C "$src" --strip-components=1
    local enc=""
    for e in $ENCODERS; do enc="$enc --enable-encoder=$e"; done
    local extra=()
    [ "$arch" = x86_64 ] && extra+=(--x86asmexe=nasm)
    (cd "$src" && ./configure \
        --prefix="$pre" --target-os=android --arch="$arch" --cpu="$cpu" --enable-cross-compile \
        --cc="$cc" --cxx="$TC/bin/$triple$API-clang++" --sysroot="$SYSROOT" \
        --nm="$TC/bin/llvm-nm" --ar="$TC/bin/llvm-ar" --ranlib="$TC/bin/llvm-ranlib" --strip="$TC/bin/llvm-strip" \
        --pkg-config=pkg-config --pkg-config-flags=--static \
        --extra-cflags="-O2 -fPIC -I$pre/include" --extra-ldflags="-L$pre/lib -Wl,-z,max-page-size=16384" \
        --enable-shared --disable-static --enable-pic \
        --disable-doc --disable-debug --disable-ffplay --disable-avdevice --disable-network \
        --disable-indevs --disable-outdevs --disable-hwaccels --enable-jni --enable-mediacodec \
        --disable-encoders $enc --enable-libmp3lame --enable-libopus --enable-libdav1d \
        --disable-vulkan --disable-autodetect --enable-pthreads --enable-zlib \
        "${extra[@]}" >/dev/null \
        && make -j"$JOBS" >/dev/null && make install >/dev/null) || { echo "ffmpeg ($abi) fehlgeschlagen – siehe $src/ffbuild/config.log"; exit 1; }

    # in die APK: Programme als lib<name>.so, Bibliotheken ohne Versionsnummer
    local dst="$DEST/$abi"
    mkdir -p "$dst"   # (der Ordner enthält evtl. auch die Programme der lokalen KI – nichts löschen)
    cp "$pre/bin/ffmpeg" "$dst/libffmpeg.so"
    cp "$pre/bin/ffprobe" "$dst/libffprobe.so"
    for l in avcodec avformat avfilter avutil swresample swscale mp3lame opus; do
        cp -L "$pre/lib/lib$l.so" "$dst/lib$l.so"
    done
    for f in libffmpeg libffprobe libavcodec libavformat libavfilter libavutil libswresample libswscale libmp3lame libopus; do "$TC/bin/llvm-strip" --strip-unneeded "$dst/$f.so"; done
    echo "$abi:"; ls -la "$dst"
}

build_abi arm64-v8a aarch64-linux-android aarch64 armv8-a
build_abi x86_64 x86_64-linux-android x86_64 x86-64
