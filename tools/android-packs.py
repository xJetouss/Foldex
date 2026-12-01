"""Android-Zusatzpakete für Foldex packen: ffmpeg, llama (Textmodelle), sd (Bilder erzeugen), onnx (Bildeditor-KI).

Die APK bleibt klein (~26 MB); Foldex lädt die Pakete beim ersten Gebrauch selbst aus dem GitHub-Release
`android-runtime-<N>` (Prüfsumme in src/runtimes.rs). Quelle: android/runtime_libs/<abi>/ (gebaut mit
tools/android-ffmpeg.sh und tools/build-android-ai.sh).

Aufruf:  python tools/android-packs.py <Ausgabeordner>
Ausgabe: <pack>-<abi>.zip und die Zeilen für src/runtimes.rs (Name, ABI, Größe, SHA-256)
"""
import hashlib
import os
import sys
import zipfile

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'android', 'runtime_libs')
PACKS = {
    'ffmpeg': ['libffmpeg.so', 'libffprobe.so', 'libavcodec.so', 'libavfilter.so', 'libavformat.so', 'libavutil.so',
               'libswresample.so', 'libswscale.so', 'libmp3lame.so', 'libopus.so'],
    'llama': ['libllama-server.so'],
    'sd': ['libsd-cli.so'],
    'onnx': ['libonnxruntime.so'],
}
ABIS = ['arm64-v8a', 'x86_64']


def main():
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    for abi in ABIS:
        for pack, files in PACKS.items():
            dest = os.path.join(out, f'{pack}-{abi}.zip')
            with zipfile.ZipFile(dest, 'w', zipfile.ZIP_DEFLATED, compresslevel=9) as z:
                for f in files:
                    info = zipfile.ZipInfo(f, date_time=(2026, 1, 1, 0, 0, 0))
                    info.compress_type = zipfile.ZIP_DEFLATED
                    info.external_attr = 0o755 << 16
                    with open(os.path.join(ROOT, abi, f), 'rb') as fh:
                        z.writestr(info, fh.read(), compresslevel=9)
            data = open(dest, 'rb').read()
            print(f'("{pack}", "{abi}", {len(data)}, "{hashlib.sha256(data).hexdigest()}"),')


if __name__ == '__main__':
    main()
