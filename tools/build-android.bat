@echo off
rem Android-APK von Foldex bauen (Kern-App). Braucht: Android-SDK + NDK (z. B. über Android Studio),
rem   rustup target add aarch64-linux-android   und   cargo install cargo-apk
rem Ergebnis: dist\Foldex-Android.apk
setlocal
cd /d "%~dp0\.."
rem wenige parallele Jobs, damit der PC beim Bauen benutzbar bleibt (überschreibbar)
if not defined CARGO_BUILD_JOBS set "CARGO_BUILD_JOBS=1"
if not defined ANDROID_HOME set "ANDROID_HOME=%LOCALAPPDATA%\Android\Sdk"
if not exist "%ANDROID_HOME%" (
    echo FEHLER: Android-SDK nicht gefunden ^(%ANDROID_HOME%^).
    exit /b 1
)
if not defined ANDROID_NDK_ROOT for /d %%n in ("%ANDROID_HOME%\ndk\*") do set "ANDROID_NDK_ROOT=%%n"
if not defined JAVA_HOME if exist "%ProgramFiles%\Android\Android Studio\jbr" set "JAVA_HOME=%ProgramFiles%\Android\Android Studio\jbr"
set "PATH=%JAVA_HOME%\bin;%PATH%"
rem Signieren: eigener Schlüssel über CARGO_APK_RELEASE_KEYSTORE(_PASSWORD) – sonst der Debug-Schlüssel von
rem Android Studio (reicht zum Installieren auf dem eigenen Gerät, nicht für den Play Store)
rem Eigener Foldex-Schlüssel (nur auf dem Build-PC, nie ins Repo): foldex-release.jks + Passwort-Datei
if not defined CARGO_APK_RELEASE_KEYSTORE if exist "%USERPROFILE%\.android\foldex-release.jks" if exist "%USERPROFILE%\.android\foldex-release-passwort.txt" (
    set "CARGO_APK_RELEASE_KEYSTORE=%USERPROFILE%\.android\foldex-release.jks"
    set /p CARGO_APK_RELEASE_KEYSTORE_PASSWORD=<"%USERPROFILE%\.android\foldex-release-passwort.txt"
)
if not defined CARGO_APK_RELEASE_KEYSTORE if exist "%USERPROFILE%\.android\debug.keystore" (
    set "CARGO_APK_RELEASE_KEYSTORE=%USERPROFILE%\.android\debug.keystore"
    set "CARGO_APK_RELEASE_KEYSTORE_PASSWORD=android"
)
rem Icons und Themes liegen im Hauptordner – fürs Android-Projekt verlinken
if not exist "android\assets" mklink /J "android\assets" "assets" >nul
rem ffmpeg/ffprobe (LGPL) fuer die APK: einmal ueber WSL bauen (tools\android-ffmpeg.sh, dauert einige Minuten)
if not exist "android\runtime_libs\arm64-v8a\libffmpeg.so" (
    echo ffmpeg fuer Android wird gebaut ^(WSL^) ...
    wsl --cd "%CD%" -- bash tools/android-ffmpeg.sh
    if not exist "android\runtime_libs\arm64-v8a\libffmpeg.so" (
        echo FEHLER: ffmpeg fuer Android fehlt ^(tools\android-ffmpeg.sh unter Linux/WSL ausfuehren^).
        exit /b 1
    )
)
rem Lokale KI (llama.cpp, stable-diffusion.cpp, ONNX Runtime) als .so – einmal bauen, dauert eine Weile.
rem Git Bash ausdrücklich (ein nacktes „bash“ ist unter Windows oft WSL): liegt neben git.exe unter ..\bin
if not exist "android\runtime_libs\arm64-v8a\libllama-server.so" (
    set "GITBASH="
    if exist "%ProgramFiles%\Git\bin\bash.exe" set "GITBASH=%ProgramFiles%\Git\bin\bash.exe"
    for %%g in (git.exe) do if not "%%~$PATH:g"=="" if exist "%%~dp$PATH:g..\bin\bash.exe" set "GITBASH=%%~dp$PATH:g..\bin\bash.exe"
    call :aibuild || exit /b 1
)
set "VER="
for /f "tokens=3" %%v in ('findstr /b /c:"version = " Cargo.toml') do if not defined VER set "VER=%%~v"
pushd android
cargo apk build --release
if errorlevel 1 (
    popd
    echo FEHLER: APK konnte nicht gebaut werden.
    exit /b 1
)
popd
if not exist dist mkdir dist
copy /y "android\target\release\apk\Foldex.apk" "dist\Foldex-Android.apk" >nul || exit /b 1
echo Fertig: dist\Foldex-Android.apk
exit /b 0

:aibuild
if not defined GITBASH (
    echo FEHLER: Git Bash nicht gefunden ^(fuer tools/build-android-ai.sh^).
    exit /b 1
)
echo Lokale KI fuer Android wird gebaut ^(einmalig, dauert eine Weile^) ...
"%GITBASH%" tools/build-android-ai.sh
if errorlevel 1 (
    echo FEHLER: tools/build-android-ai.sh fehlgeschlagen ^(braucht NDK und CMake aus dem Android-SDK^).
    exit /b 1
)
exit /b 0
