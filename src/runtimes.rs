//! Android: Zusatzpakete beim ersten Gebrauch laden statt sie in die APK zu packen (die APK bleibt ~26 MB).
//!
//! - ffmpeg   – Video/Audio abspielen, Standbilder, Umwandeln, Audio-/Videoeditor (lädt automatisch beim Start)
//! - llama    – lokale Textmodelle (llama-server)
//! - sd       – Bilder erzeugen (stable-diffusion.cpp)
//! - onnx     – Bildeditor-KI (ONNX Runtime)
//!
//! Die Pakete liegen als ZIP im GitHub-Release `android-runtime-<N>` (gepackt mit tools/android-packs.py) und
//! werden nur übernommen, wenn die SHA-256-Prüfsumme stimmt. Sie landen im privaten App-Ordner
//! (`$HOME/runtime/<paket>`), die Dateien schreibgeschützt.
//!
//! Starten: Android (ab 10) erlaubt Apps nicht, Programme aus dem eigenen Datenordner direkt auszuführen. Der
//! Lader des Systems (`/system/bin/linker64 <Programm> …`) darf sie aber laden – so starten ffmpeg, llama-server
//! und sd-cli. ONNX Runtime lädt Foldex als Bibliothek (dlopen), das ist ohnehin erlaubt.
#![cfg_attr(not(target_os = "android"), allow(dead_code))]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

const BASE: &str = "https://github.com/xJetouss/Foldex/releases/download/android-runtime-1/";

/// (Paket, ABI, Größe in Bytes, SHA-256) – aus `python tools/android-packs.py <Ordner>`
const PACKS: &[(&str, &str, u64, &str)] = &[
    ("ffmpeg", "arm64-v8a", 10941821, "44948be3835e4616074b403d6bf50bc8c7fe9e89a92ad58ce382526a18c46303"),
    ("llama", "arm64-v8a", 5047463, "5df9e68123f8a60046a0a0bf84f79216dd38d38fffaa6a708c7e86c28bb45d7b"),
    ("sd", "arm64-v8a", 16064691, "6ae6b6d69f662db064bdc7b74b98b2002b147cbe0cbb855ef6aa5e007f181a76"),
    ("onnx", "arm64-v8a", 6545110, "6f39530ccbfb9edc2086314cfecc9d443bcb12c8a39bcfeb592d2546f9f1379d"),
    ("ffmpeg", "x86_64", 12111676, "feef43057028a7f8e594e3d120c3391ffb8d870eaa009107abe65b538affe152"),
    ("llama", "x86_64", 5319974, "c95cf0ff34a63a55e10cc16cd80070c7cfaf192d96a8c5517e1c7249eb05444b"),
    ("sd", "x86_64", 16328046, "8b9bb482a9fcacec959854cef2010b4bd11921571e002eaa291620fdb44d245b"),
    ("onnx", "x86_64", 7775290, "5b9da551318d13d4616a01f35236c73d87aac1754020287dfd157312898dc727"),
];

/// Anzeigename eines Pakets
fn label(pack: &str) -> &'static str {
    match pack {
        "ffmpeg" => crate::i18n::pick("Video- und Audio-Unterstützung", "Video and audio support"),
        "llama" => crate::i18n::pick("Lokale Textmodelle", "Local text models"),
        "sd" => crate::i18n::pick("Bilder erzeugen", "Image generation"),
        _ => crate::i18n::pick("Bildeditor-KI", "Image editor AI"),
    }
}

fn abi() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64-v8a"
    } else {
        "x86_64"
    }
}

fn entry(pack: &str) -> Option<&'static (&'static str, &'static str, u64, &'static str)> {
    PACKS.iter().find(|p| p.0 == pack && p.1 == abi())
}

fn root() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("runtime")
}

/// Ordner eines Pakets
pub fn dir(pack: &str) -> PathBuf {
    root().join(pack)
}

/// Paket vollständig vorhanden (Prüfsumme der geladenen Fassung stimmt mit dieser App überein)
pub fn ready(pack: &str) -> bool {
    let Some(e) = entry(pack) else { return false };
    std::fs::read_to_string(dir(pack).join(".ok")).is_ok_and(|s| s.trim() == e.3)
}

/// Datei aus einem Paket; fehlt das Paket, wird es im Hintergrund geladen (dann `None`)
pub fn file(pack: &str, name: &str) -> Option<PathBuf> {
    if ready(pack) {
        return Some(dir(pack).join(name)).filter(|p| p.is_file());
    }
    ensure(pack);
    None
}

#[derive(Clone)]
enum State {
    Loading(f32),
    Failed(String, std::time::Instant),
}

fn states() -> &'static Mutex<HashMap<String, State>> {
    static S: OnceLock<Mutex<HashMap<String, State>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

static CTX: OnceLock<eframe::egui::Context> = OnceLock::new();

/// Oberfläche neu zeichnen lassen, während geladen wird
pub fn set_ctx(ctx: &eframe::egui::Context) {
    let _ = CTX.set(ctx.clone());
}

fn repaint() {
    if let Some(c) = CTX.get() {
        c.request_repaint();
    }
}

/// im Hintergrund laden, falls nötig (nach einem Fehler frühestens nach einer Minute erneut)
pub fn ensure(pack: &str) {
    if !cfg!(target_os = "android") || ready(pack) || entry(pack).is_none() {
        return;
    }
    {
        let Ok(mut s) = states().lock() else { return };
        match s.get(pack) {
            Some(State::Loading(_)) => return,
            Some(State::Failed(_, t)) if t.elapsed() < std::time::Duration::from_secs(60) => return,
            _ => {}
        }
        s.insert(pack.to_string(), State::Loading(0.0));
    }
    let pack = pack.to_string();
    std::thread::spawn(move || {
        let r = load(&pack, &|f, _| {
            if let Ok(mut s) = states().lock() {
                s.insert(pack.clone(), State::Loading(f));
            }
            repaint();
        });
        if let Ok(mut s) = states().lock() {
            match r {
                Ok(()) => {
                    s.remove(&pack);
                }
                Err(e) => {
                    s.insert(pack.clone(), State::Failed(e, std::time::Instant::now()));
                }
            }
        }
        repaint();
    });
}

/// laden und dabei warten (z. B. Bildeditor-KI mit eigenem Fortschritt); läuft schon ein Download, wird
/// auf ihn gewartet
pub fn fetch(pack: &str, progress: &dyn Fn(f32, String)) -> Result<(), String> {
    if ready(pack) {
        return Ok(());
    }
    let busy = || states().lock().is_ok_and(|s| matches!(s.get(pack), Some(State::Loading(_))));
    if busy() {
        while busy() {
            let f = states().lock().ok().and_then(|s| match s.get(pack) {
                Some(State::Loading(f)) => Some(*f),
                _ => None,
            });
            progress(f.unwrap_or(0.0), format!("{} {} …", label(pack), crate::i18n::pick("wird geladen", "loading")));
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        return if ready(pack) { Ok(()) } else { Err(format!("{} {}", label(pack), crate::i18n::pick("konnte nicht geladen werden", "could not be downloaded"))) };
    }
    if let Ok(mut s) = states().lock() {
        s.insert(pack.to_string(), State::Loading(0.0));
    }
    let r = load(pack, &|f, t| {
        if let Ok(mut s) = states().lock() {
            s.insert(pack.to_string(), State::Loading(f));
        }
        progress(f, t);
    });
    if let Ok(mut s) = states().lock() {
        s.remove(pack);
    }
    r
}

/// Download, Prüfsumme, Entpacken (erst in einen Nebenordner, dann umbenennen – nie halbe Pakete)
fn load(pack: &str, progress: &dyn Fn(f32, String)) -> Result<(), String> {
    use sha2::Digest;
    let (_, abi, size, sha) = *entry(pack).ok_or("unbekanntes Paket")?;
    let name = label(pack);
    std::fs::create_dir_all(root()).map_err(|e| e.to_string())?;
    let url = format!("{BASE}{pack}-{abi}.zip");
    let agent = ureq::AgentBuilder::new().timeout_connect(std::time::Duration::from_secs(20)).user_agent("Foldex").build();
    let resp = agent.get(&url).call().map_err(|e| format!("{name}: {e}"))?;
    let zip_path = root().join(format!("{pack}.zip.part"));
    let mut f = std::fs::File::create(&zip_path).map_err(|e| e.to_string())?;
    let mut rd = resp.into_reader().take(size + 1);
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut got = 0u64;
    loop {
        let n = rd.read(&mut buf).map_err(|e| format!("{name}: {e}"))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        f.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        got += n as u64;
        progress(got as f32 / size as f32, format!("{name} … {} / {} MB", got / 1_000_000, size / 1_000_000));
    }
    drop(f);
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != size || hex != sha {
        let _ = std::fs::remove_file(&zip_path);
        return Err(format!("{name}: {}", crate::i18n::pick("Download beschädigt (Prüfsumme falsch)", "download damaged (checksum mismatch)")));
    }
    let tmp = root().join(format!("{pack}.new"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let res = (|| -> Result<(), String> {
        let mut z = zip::ZipArchive::new(std::fs::File::open(&zip_path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        for i in 0..z.len() {
            let mut e = z.by_index(i).map_err(|e| e.to_string())?;
            // nur flache Dateinamen (keine Pfade aus dem Archiv)
            let n = e.name().to_string();
            if n.contains('/') || n.contains('\\') || n.starts_with('.') {
                continue;
            }
            let out = tmp.join(&n);
            let mut o = std::fs::File::create(&out).map_err(|e| e.to_string())?;
            std::io::copy(&mut e, &mut o).map_err(|e| e.to_string())?;
            drop(o);
            // schreibgeschützt: Programme und Bibliotheken ändern sich nach dem Laden nicht mehr
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o555));
            }
        }
        std::fs::write(tmp.join(".ok"), sha).map_err(|e| e.to_string())
    })();
    let _ = std::fs::remove_file(&zip_path);
    if let Err(e) = res {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(format!("{name}: {e}"));
    }
    let _ = std::fs::remove_dir_all(dir(pack));
    std::fs::rename(&tmp, dir(pack)).map_err(|e| e.to_string())?;
    progress(1.0, format!("{name} ✓"));
    Ok(())
}

/// laufende bzw. fehlgeschlagene Downloads für die Statuszeile
pub fn status() -> Option<String> {
    let s = states().lock().ok()?;
    let mut parts: Vec<String> = Vec::new();
    for (pack, st) in s.iter() {
        match st {
            State::Loading(f) => parts.push(format!("{} {} {:.0} %", label(pack), crate::i18n::pick("wird geladen", "downloading"), f * 100.0)),
            State::Failed(e, t) if t.elapsed() < std::time::Duration::from_secs(30) => parts.push(e.clone()),
            _ => {}
        }
    }
    (!parts.is_empty()).then(|| parts.join("  ·  "))
}

/// Programm starten: auf Android über den Lader des Systems (siehe oben), Bibliotheken aus dem Paketordner
pub fn command(exe: &Path) -> Command {
    if cfg!(target_os = "android") {
        let mut c = Command::new("/system/bin/linker64");
        c.arg(exe);
        if let Some(d) = exe.parent() {
            c.env("LD_LIBRARY_PATH", d);
        }
        c
    } else {
        Command::new(exe)
    }
}

/// Zustand eines Pakets für die Einstellungen
pub struct PackInfo {
    pub key: &'static str,
    pub name: &'static str,
    pub what: &'static str,
    /// Download-Größe in Bytes
    pub size: u64,
    pub ready: bool,
    /// lädt gerade (Anteil)
    pub loading: Option<f32>,
    pub error: Option<String>,
}

/// alle Pakete für dieses Gerät
pub fn packs() -> Vec<PackInfo> {
    let st = states().lock().ok().map(|s| s.clone()).unwrap_or_default();
    ["ffmpeg", "llama", "sd", "onnx"]
        .into_iter()
        .filter_map(|k| {
            let e = entry(k)?;
            let (loading, error) = match st.get(k) {
                Some(State::Loading(f)) => (Some(*f), None),
                Some(State::Failed(e, _)) => (None, Some(e.clone())),
                None => (None, None),
            };
            Some(PackInfo {
                key: e.0,
                name: label(k),
                what: match k {
                    "ffmpeg" => crate::i18n::pick("Videos und Musik abspielen, Standbilder, Umwandeln, Audio- und Videoeditor", "Play videos and music, stills, converting, audio and video editor"),
                    "llama" => crate::i18n::pick("Programm für lokale Sprachmodelle (Chat ohne Internet)", "Runs local language models (chat without internet)"),
                    "sd" => crate::i18n::pick("Programm für lokale Bildmodelle", "Runs local image models"),
                    _ => crate::i18n::pick("Freistellen, Objekte, Kolorieren, Hochskalieren", "Remove background, objects, colourise, upscale"),
                },
                size: e.2,
                ready: ready(k),
                loading,
                error,
            })
        })
        .collect()
}

/// Paket entfernen (wird bei Bedarf wieder geladen)
pub fn remove(pack: &str) {
    let _ = std::fs::remove_dir_all(dir(pack));
}

/// Paket jetzt laden (Knopf in den Einstellungen) – auch kurz nach einem Fehler
pub fn install(pack: &str) {
    if let Ok(mut s) = states().lock() {
        if matches!(s.get(pack), Some(State::Failed(..))) {
            s.remove(pack);
        }
    }
    ensure(pack);
}
