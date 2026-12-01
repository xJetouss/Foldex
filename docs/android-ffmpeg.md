# ffmpeg in der Android-APK

Foldex bringt auf Android ein eigenes ffmpeg mit – ohne Download, sofort nach der Installation. Damit laufen
Video- und Audiowiedergabe in der Vorschau, Standbilder von Videos, Umwandeln per Umbenennen (z. B. `.mov` → `.mp4`),
Audio- und Videoeditor sowie das Transkribieren.

## Wie es eingebunden ist

- ffmpeg ist **nicht in der APK** (die bleibt ~27 MB). Foldex lädt es beim ersten Start im Hintergrund als Paket
  `ffmpeg-<abi>.zip` aus dem GitHub-Release `android-runtime-1` und übernimmt es nur, wenn die SHA-256-Prüfsumme
  stimmt (`src/runtimes.rs`). Genauso, aber erst beim ersten Gebrauch: `llama` (Textmodelle), `sd` (Bilder
  erzeugen), `onnx` (Bildeditor-KI). Die Dateien liegen schreibgeschützt im privaten App-Ordner
  (`files/runtime/<paket>`).
- Android (ab 10) erlaubt Apps nicht, Programme aus dem eigenen Datenordner direkt zu starten (W^X). Foldex startet
  sie deshalb über den Lader des Systems: `/system/bin/linker64 libffmpeg.so …` mit `LD_LIBRARY_PATH` auf den
  Paketordner (`runtimes::command`). ONNX Runtime lädt Foldex als Bibliothek (dlopen).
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
(arm64-v8a, x86_64). Danach packt `python tools/android-packs.py <Ordner>` die Pakete und gibt die Prüfsummen für `src/runtimes.rs` aus;
die ZIPs kommen in einen neuen Release `android-runtime-<N>` (und `BASE` in runtimes.rs zeigt darauf).
Der Ordner ist nicht im Repository (gitignored).

Größe: Download arm64-v8a ≈ 10 MB (entpackt ≈ 23 MB), x86_64 ≈ 12 MB. Die APK selbst bleibt ~27 MB.

## Lizenz

Der Build ist **LGPL 2.1 oder neuer**: ffmpeg ohne `--enable-gpl` und ohne `--enable-nonfree`, gemeinsam genutzte
Bibliotheken (`.so`), dazu LAME (LGPL), Opus (BSD) und dav1d (BSD). Quellen: <https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz>,
<https://lame.sourceforge.io>, <https://opus-codec.org>. Das Build-Skript enthält alle Configure-Optionen, damit
die Bibliotheken nachgebaut und ausgetauscht werden können.

This software uses code of [FFmpeg](https://ffmpeg.org) licensed under the
[LGPLv2.1](https://www.gnu.org/licenses/old-licenses/lgpl-2.1.html); its source can be downloaded
[here](https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz).
