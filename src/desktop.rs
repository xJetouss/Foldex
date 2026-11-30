//! Anbindung an die Oberfläche des Systems: Datei im Datei-Explorer des Systems zeigen und ein Bild als
//! Hintergrundbild festlegen (Windows, Linux, Android).

use std::path::{Path, PathBuf};

/// Name des Datei-Explorers des Systems (für Menüeinträge).
pub fn file_manager_label() -> &'static str {
    if cfg!(windows) {
        "Im Explorer anzeigen"
    } else if cfg!(target_os = "android") {
        "In Dateien-App anzeigen"
    } else {
        "Im Dateimanager anzeigen"
    }
}

/// Datei oder Ordner im Datei-Explorer des Systems zeigen (markiert).
pub fn reveal(p: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // explorer.exe /select,"Pfad" – den Pfad selbst in Anführungszeichen (Leerzeichen, Kommas)
        std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", p.display())).spawn().map(|_| ()).map_err(|e| e.to_string())
    }
    #[cfg(target_os = "android")]
    {
        let dir = if p.is_dir() { p.to_path_buf() } else { p.parent().map(Path::to_path_buf).unwrap_or_default() };
        crate::android::show_in_files(&dir)
    }
    #[cfg(all(unix, not(target_os = "android")))]
    {
        // freedesktop: Dateimanager über D-Bus (Nautilus, Dolphin, Nemo …), sonst den Ordner öffnen
        let uri = format!("file://{}", p.display());
        let ok = std::process::Command::new("dbus-send")
            .args(["--session", "--dest=org.freedesktop.FileManager1", "--type=method_call", "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1.ShowItems"])
            .arg(format!("array:string:{uri}"))
            .arg("string:")
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            return Ok(());
        }
        let dir = if p.is_dir() { p.to_path_buf() } else { p.parent().map(Path::to_path_buf).unwrap_or_default() };
        open::that_detached(dir).map_err(|e| e.to_string())
    }
}

/// Kann diese Datei Hintergrundbild werden?
pub fn wallpaper_ok(p: &Path) -> bool {
    matches!(crate::convert::ext_of(p).as_str(), "jpg" | "jpeg" | "png" | "bmp" | "webp" | "gif" | "tif" | "tiff" | "heic" | "avif")
}

/// Bild in ein Format bringen, das jedes System als Hintergrund annimmt (JPG/PNG/BMP bleiben, sonst PNG-Kopie).
fn wallpaper_file(p: &Path) -> Result<PathBuf, String> {
    let ext = crate::convert::ext_of(p);
    if matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "bmp") {
        return Ok(p.to_path_buf());
    }
    let img = crate::convert::load_image(p, 8192)?;
    let dir = dirs::config_dir().unwrap_or_else(std::env::temp_dir).join("foldex");
    let _ = std::fs::create_dir_all(&dir);
    let out = dir.join("wallpaper.png");
    img.save(&out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Bild als Hintergrundbild des Desktops bzw. Handys festlegen.
pub fn set_wallpaper(p: &Path) -> Result<(), String> {
    let f = wallpaper_file(p)?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SPI_SETDESKWALLPAPER};
        let full = std::path::absolute(&f).unwrap_or(f);
        let w: Vec<u16> = full.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let ok = unsafe { SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, w.as_ptr() as *mut _, SPIF_UPDATEINIFILE | SPIF_SENDCHANGE) };
        if ok == 0 {
            return Err("Windows hat das Hintergrundbild nicht übernommen".into());
        }
        Ok(())
    }
    #[cfg(target_os = "android")]
    {
        crate::android::set_wallpaper(&f)
    }
    #[cfg(all(unix, not(target_os = "android")))]
    {
        let uri = format!("file://{}", f.display());
        // GNOME (hell und dunkel), sonst KDE Plasma, sonst Xfce/andere über feh
        let gnome = ["picture-uri", "picture-uri-dark"].iter().all(|k| std::process::Command::new("gsettings").args(["set", "org.gnome.desktop.background", k, &uri]).status().is_ok_and(|s| s.success()));
        if gnome {
            return Ok(());
        }
        if std::process::Command::new("plasma-apply-wallpaperimage").arg(&f).status().is_ok_and(|s| s.success()) {
            return Ok(());
        }
        if std::process::Command::new("feh").arg("--bg-fill").arg(&f).status().is_ok_and(|s| s.success()) {
            return Ok(());
        }
        Err("Kein unterstützter Desktop gefunden (GNOME, KDE oder feh)".into())
    }
}
