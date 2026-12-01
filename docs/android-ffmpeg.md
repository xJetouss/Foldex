# ffmpeg in der Android-APK

Foldex bringt auf Android ein eigenes ffmpeg mit – ohne Download, sofort nach der Installation. Damit laufen
Video- und Audiowiedergabe in der Vorschau, Standbilder von Videos, Umwandeln per Umbenennen (z. B. `.mov` → `.mp4`),
Audio- und Videoeditor sowie das Transkribieren.

## Wie es eingebunden ist

- Android lässt Apps nur Programme aus dem Ordner der nativen Bibliotheken ausführen (W^X). ffmpeg und ffprobe
  liegen deshalb als `libffmpeg.so` und `libffprobe.so` (echte ausführbare Dateien, nur so benannt) neben ihren
  Bibliotheken in `lib/<abi>/` der APK. `extract_native_libs = true` sorgt dafür, dass Android sie bei der
  Installation entpackt.
- Foldex fragt den Ordner über JNI ab (`ApplicationInfo.nativeLibraryDir`, `android::native_lib_dir`) und startet
  ffmpeg mit `LD_LIBRARY_PATH` auf diesen Ordner (`convert::quiet`).
- H.264/H.265 kodiert das Telefon selbst (MediaCodec über das NDK, `-ndk_async 1`). Lehnt das Gerät den
  Hardware-Encoder ab oder liefert er kein Bild, wiederholt Foldex die Umwandlung mit dem eingebauten MPEG-4-Encoder.
  `convert::adapt_encoders` ersetzt dafür die Desktop-Encoder (libx264, libvorbis …).
- Nicht enthalten (keine LGPL-taugliche oder zu große Bibliothek): VP9/WebM-, Theora-, AMR-, WebP- und AVIF-Encoder.
  Diese Ziele bietet Foldex auf Android nicht an. Abspielen/Dekodieren geht für alle Formate, die ffmpeg selbst kennt
  (H.264, H.265/HEVC, VP8/VP9, MPEG-2/4, ProRes, MP3, AAC, Opus, Vorbis, FLAC …), AV1 über dav1d (BSD, statisch in
  libavcodec.so).

## Bauen

`tools/android-ffmpeg.sh` (Linux oder WSL; braucht `curl make nasm unzip pkg-config meson ninja`; `JOBS=2` begrenzt die Last) lädt NDK r28c, ffmpeg 9.1,
LAME 3.100, Opus 1.5.2 und dav1d 1.5.5 von den offiziellen Seiten und legt die Dateien nach `android/runtime_libs/<abi>/`
(arm64-v8a, x86_64). `tools/build-android.bat` ruft das Skript über WSL auf, wenn `libffmpeg.so` fehlt.
Der Ordner ist nicht im Repository (gitignored).

Größe (entpackt, gestrippt): arm64-v8a ≈ 23 MB, x86_64 ≈ 29 MB. Die APK (beide ABIs) wächst von 26,6 MB auf 49,9 MB.
Auf dem Telefon (arm64) belegt die installierte App rund 23 MB mehr.

## Lizenz

Der Build ist **LGPL 2.1 oder neuer**: ffmpeg ohne `--enable-gpl` und ohne `--enable-nonfree`, gemeinsam genutzte
Bibliotheken (`.so`), dazu LAME (LGPL), Opus (BSD) und dav1d (BSD). Quellen: <https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz>,
<https://lame.sourceforge.io>, <https://opus-codec.org>. Das Build-Skript enthält alle Configure-Optionen, damit
die Bibliotheken nachgebaut und ausgetauscht werden können.

This software uses code of [FFmpeg](https://ffmpeg.org) licensed under the
[LGPLv2.1](https://www.gnu.org/licenses/old-licenses/lgpl-2.1.html); its source can be downloaded
[here](https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz).
