//! Papierkorb: Löschen, Auflisten, Wiederherstellen und endgültig Löschen.
//! Auflisten/Wiederherstellen gibt es nur unter Windows und Linux (die `trash`-Bibliothek kann das unter macOS nicht).

use std::path::PathBuf;

/// Kann dieses System den Papierkorb auflisten und daraus wiederherstellen?
pub const CAN_LIST: bool = cfg!(any(windows, all(unix, not(target_os = "macos"))));

/// Verschiebt alles in den Papierkorb (niemals endgültig löschen).
/// Ausnahme: Cloud-Laufwerke (rclone) haben keinen Windows-Papierkorb – dort wird direkt gelöscht, der Anbieter
/// (Google Drive, iCloud, OneDrive, Dropbox …) legt die Dateien dann in seinen eigenen Papierkorb.
pub fn delete(paths: &[PathBuf]) -> Result<(), String> {
    delete_ex(paths).0
}

/// In den Google-Drive-Papierkorb gelegt: (Konto, Kennungen, Pfade) – für „Rückgängig“
pub struct CloudTrashed {
    pub remote: String,
    pub ids: Vec<String>,
    pub paths: Vec<PathBuf>,
}

/// wie `delete`, meldet zusätzlich, was in Cloud-Papierkörben liegt (zum Zurückholen)
pub fn delete_ex(paths: &[PathBuf]) -> (Result<(), String>, Vec<CloudTrashed>) {
    let (cloud, local): (Vec<PathBuf>, Vec<PathBuf>) = paths.iter().cloned().partition(|p| on_cloud(p));
    let mut err = None;
    let mut done: Vec<CloudTrashed> = Vec::new();
    for p in &cloud {
        match crate::cloudlogin::cloud_delete(p) {
            Ok(Some((remote, id))) => match done.iter_mut().find(|d| d.remote == remote) {
                Some(d) => {
                    d.ids.push(id);
                    d.paths.push(p.clone());
                }
                None => done.push(CloudTrashed { remote, ids: vec![id], paths: vec![p.clone()] }),
            },
            Ok(None) => {}
            Err(e) => err = Some(format!("{}: {e}", p.display())),
        }
    }
    // Android: eigener Papierkorb im internen Speicher (schnell, gleiche Partition)
    #[cfg(target_os = "android")]
    if !local.is_empty() {
        return (imp::put(&local).map(|_| ()).and(err.map_or(Ok(()), Err)), done);
    }
    if !local.is_empty() {
        if let Err(e) = trash::delete_all(&local) {
            return (Err(e.to_string()), done);
        }
    }
    (err.map_or(Ok(()), Err), done)
}

/// liegt der Pfad auf einem in Foldex angemeldeten Cloud-Laufwerk?
pub fn on_cloud(p: &std::path::Path) -> bool {
    // Linux: Cloud-Laufwerke sind Ordner (~/Cloud/<Name>)
    #[cfg(not(windows))]
    return crate::cloudlogin::accounts().iter().any(|a| p.starts_with(a.path()));
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        let mut c = s.chars();
        match (c.next(), c.next()) {
            (Some(l), Some(':')) => crate::cloudlogin::letters().contains(&l.to_ascii_uppercase()),
            _ => false,
        }
    }
}

/// Android: Papierkorb als versteckter Ordner im internen Speicher im freedesktop-Format
/// (`.Trash-foldex/files/<Name>` und `.Trash-foldex/info/<Name>.trashinfo` mit Originalpfad und Zeit)
#[cfg(target_os = "android")]
mod imp {
    use std::path::{Path, PathBuf};

    pub struct Row {
        pub name: String,
        pub parent: PathBuf,
        pub deleted: i64,
        pub size: Option<u64>,
        pub dir: bool,
        id: String,
    }

    fn root() -> PathBuf {
        PathBuf::from("/storage/emulated/0/.Trash-foldex")
    }

    fn now() -> i64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
    }

    /// in den Papierkorb verschieben
    pub fn put(paths: &[PathBuf]) -> Result<usize, String> {
        let (files, info) = (root().join("files"), root().join("info"));
        std::fs::create_dir_all(&files).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&info).map_err(|e| e.to_string())?;
        let mut n = 0;
        for p in paths {
            let base = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "datei".into());
            let mut id = base.clone();
            let mut k = 2;
            while files.join(&id).exists() || info.join(format!("{id}.trashinfo")).exists() {
                id = format!("{base} ({k})");
                k += 1;
            }
            std::fs::rename(p, files.join(&id)).map_err(|e| format!("{}: {e}", p.display()))?;
            let _ = std::fs::write(info.join(format!("{id}.trashinfo")), format!("[Trash Info]\nPath={}\nDeletionDate={}\n", p.display(), now()));
            n += 1;
        }
        Ok(n)
    }

    fn size(p: &Path) -> Option<u64> {
        std::fs::symlink_metadata(p).ok().filter(|m| m.is_file()).map(|m| m.len())
    }

    pub fn list() -> Result<Vec<Row>, String> {
        let mut rows = Vec::new();
        for e in std::fs::read_dir(root().join("info")).into_iter().flatten().flatten() {
            let f = e.file_name().to_string_lossy().into_owned();
            let Some(id) = f.strip_suffix(".trashinfo") else { continue };
            let txt = std::fs::read_to_string(e.path()).unwrap_or_default();
            let orig = txt.lines().find_map(|l| l.strip_prefix("Path=")).map(PathBuf::from).unwrap_or_default();
            let deleted = txt.lines().find_map(|l| l.strip_prefix("DeletionDate=")).and_then(|d| d.trim().parse().ok()).unwrap_or(0);
            let item = root().join("files").join(id);
            if !item.exists() {
                let _ = std::fs::remove_file(e.path());
                continue;
            }
            rows.push(Row {
                name: orig.file_name().map_or_else(|| id.to_string(), |n| n.to_string_lossy().into_owned()),
                parent: orig.parent().map(Path::to_path_buf).unwrap_or_default(),
                deleted,
                size: size(&item),
                dir: item.is_dir(),
                id: id.to_string(),
            });
        }
        rows.sort_by(|a, b| b.deleted.cmp(&a.deleted).then_with(|| a.name.cmp(&b.name)));
        Ok(rows)
    }

    fn forget(id: &str) {
        let _ = std::fs::remove_file(root().join("info").join(format!("{id}.trashinfo")));
    }

    pub fn restore(rows: &[&Row]) -> (usize, Vec<String>) {
        let (mut ok, mut errs) = (0, Vec::new());
        for r in rows {
            let to = r.parent.join(&r.name);
            if to.exists() {
                errs.push(format!("{}: am ursprünglichen Ort existiert bereits ein Element mit diesem Namen", r.name));
                continue;
            }
            let _ = std::fs::create_dir_all(&r.parent);
            match std::fs::rename(root().join("files").join(&r.id), &to) {
                Ok(()) => {
                    forget(&r.id);
                    ok += 1;
                }
                Err(e) => errs.push(format!("{}: {e}", r.name)),
            }
        }
        (ok, errs)
    }

    pub fn purge(rows: &[&Row]) -> Result<(), String> {
        for r in rows {
            let p = root().join("files").join(&r.id);
            let res = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
            res.map_err(|e| format!("{}: {e}", r.name))?;
            forget(&r.id);
        }
        Ok(())
    }

    pub fn empty_all(rows: &[&Row]) -> Result<(), String> {
        purge(rows)
    }

    /// „Rückgängig“: zuletzt gelöschte Einträge mit diesen Originalpfaden zurückholen
    pub fn restore_paths(paths: &[PathBuf]) -> Result<usize, String> {
        let all = list()?;
        let pick: Vec<&Row> = paths.iter().filter_map(|p| all.iter().filter(|r| r.parent.join(&r.name) == *p).max_by_key(|r| r.deleted)).collect();
        if pick.is_empty() {
            return Err("nicht mehr im Papierkorb gefunden".into());
        }
        let (n, errs) = restore(&pick);
        if errs.is_empty() { Ok(n) } else { Err(errs.join("; ")) }
    }
}

#[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "android"))))]
mod imp {
    use std::path::PathBuf;
    use trash::os_limited as os;

    pub struct Row {
        pub name: String,
        pub parent: PathBuf,
        /// Sekunden seit 1970
        pub deleted: i64,
        pub size: Option<u64>,
        pub dir: bool,
        item: trash::TrashItem,
    }

    fn why(e: &trash::Error) -> String {
        match e {
            trash::Error::RestoreCollision { .. } => {
                "am ursprünglichen Ort existiert bereits ein Element mit diesem Namen".into()
            }
            e => e.to_string(),
        }
    }

    pub fn list() -> Result<Vec<Row>, String> {
        let items = os::list().map_err(|e| e.to_string())?;
        let mut rows: Vec<Row> = items
            .into_iter()
            .map(|item| {
                let (size, dir) = match os::metadata(&item) {
                    Ok(m) => match m.size {
                        trash::TrashItemSize::Bytes(b) => (Some(b), false),
                        trash::TrashItemSize::Entries(_) => (None, true),
                    },
                    Err(_) => (None, false),
                };
                Row {
                    name: item.name.to_string_lossy().into_owned(),
                    parent: item.original_parent.clone(),
                    deleted: item.time_deleted,
                    size,
                    dir,
                    item,
                }
            })
            .collect();
        rows.sort_by(|a, b| b.deleted.cmp(&a.deleted).then_with(|| a.name.cmp(&b.name)));
        Ok(rows)
    }

    /// Stellt einzeln wieder her; Rückgabe: (erfolgreich, Fehlertexte).
    pub fn restore(rows: &[&Row]) -> (usize, Vec<String>) {
        let (mut ok, mut errs) = (0, Vec::new());
        for r in rows {
            match os::restore_all([r.item.clone()]) {
                Ok(_) => ok += 1,
                Err(e) => errs.push(format!("{}: {}", r.name, why(&e))),
            }
        }
        (ok, errs)
    }

    pub fn purge(rows: &[&Row]) -> Result<(), String> {
        os::purge_all(rows.iter().map(|r| r.item.clone())).map_err(|e| e.to_string())
    }

    /// Papierkorb ganz leeren: unter Windows auf einmal über das System (schnell, alle Laufwerke, ohne
    /// Rückfrage – die stellt Foldex selbst), sonst Eintrag für Eintrag
    pub fn empty_all(rows: &[&Row]) -> Result<(), String> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::UI::Shell::{SHEmptyRecycleBinW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND};
            let hr = unsafe { SHEmptyRecycleBinW(std::ptr::null_mut(), std::ptr::null(), SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND) };
            // S_OK; bei leerem Papierkorb meldet Windows teils einen Fehler – dann Eintrag für Eintrag
            if hr >= 0 {
                return Ok(());
            }
        }
        purge(rows)
    }

    /// Stellt die zuletzt gelöschten Einträge mit diesen Originalpfaden wieder her (für „Rückgängig“).
    pub fn restore_paths(paths: &[PathBuf]) -> Result<usize, String> {
        let all = os::list().map_err(|e| e.to_string())?;
        let mut pick = Vec::new();
        for p in paths {
            if let Some(best) = all
                .iter()
                .filter(|i| i.original_path() == *p)
                .max_by_key(|i| i.time_deleted)
            {
                pick.push(best.clone());
            }
        }
        if pick.is_empty() {
            return Err("nicht mehr im Papierkorb gefunden".into());
        }
        let n = pick.len();
        os::restore_all(pick).map_err(|e| why(&e))?;
        Ok(n)
    }
}

#[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
mod imp {
    use std::path::PathBuf;

    pub struct Row {
        pub name: String,
        pub parent: PathBuf,
        pub deleted: i64,
        pub size: Option<u64>,
        pub dir: bool,
    }

    const NO: &str = "Wiederherstellen aus dem Papierkorb wird auf diesem System nicht unterstützt";

    pub fn list() -> Result<Vec<Row>, String> {
        Err(NO.into())
    }
    pub fn restore(_: &[&Row]) -> (usize, Vec<String>) {
        (0, vec![NO.into()])
    }
    pub fn purge(_: &[&Row]) -> Result<(), String> {
        Err(NO.into())
    }
    pub fn empty_all(_: &[&Row]) -> Result<(), String> {
        Err(NO.into())
    }
    pub fn restore_paths(_: &[PathBuf]) -> Result<usize, String> {
        Err(NO.into())
    }
}

pub use imp::*;

/// Gesamtgröße des Papierkorbs in Bytes (läuft im Hintergrund; nicht lesbare Teile zählen nicht).
pub fn total_size() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    let (bytes, files) = (AtomicU64::new(0), AtomicU64::new(0));
    let mut roots: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    for c in b'A'..=b'Z' {
        let rb = PathBuf::from(format!("{}:\\$Recycle.Bin", c as char));
        if let Ok(rd) = std::fs::read_dir(&rb) {
            roots.extend(rd.flatten().map(|e| e.path()));
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(h) = dirs::home_dir() {
        roots.push(h.join(".Trash"));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Some(d) = dirs::data_dir() {
        roots.push(d.join("Trash").join("files"));
    }
    for r in roots {
        crate::fsops::folder_size(&r, &bytes, &files);
    }
    bytes.load(Relaxed)
}

#[cfg(test)]
mod tests {
    #[test]
    fn space_and_trash_size() {
        let (f, t) = (fs4::available_space("/").unwrap(), fs4::total_space("/").unwrap());
        assert!(t > 0 && f <= t);
        let _ = super::total_size();
    }
}
