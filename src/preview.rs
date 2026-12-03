//! Vorschau-Panel rechts neben der Dateiliste. Alles wird im Hintergrund geladen; die Oberfläche
//! blockiert nie. Unterstützt:
//! - Bilder (PNG, JPG, GIF, BMP, ICO, WebP, TIFF, SVG) mit Abmessungen
//! - Text und Quellcode mit Zeilennummern und Syntaxfarben, Markdown formatiert
//! - ZIP/TAR-Archive (Inhaltsliste)
//! - Audio/Video: integrierter Player (siehe media.rs) mit Play/Pause, Zeitleiste, Lautstärke und Vollbild;
//!   technische Daten (Format, Dauer, Auflösung, Codecs, Bitrate) und Standbild bzw. Cover
//! - alles andere (PDF, Office, Schriften …): Miniaturansicht von Windows, sonst Hex-Ansicht
//! - Ordner: Anzahl Unterordner/Dateien und die ersten Einträge

use crate::convert::{self, Class};
use crate::media::{self, Player};
use crate::fsops::ext_buf;
use crate::icons::{IconKind, Icons};
use crate::themes::Theme;
use eframe::egui::{self, pos2, vec2, Color32, FontId, Margin, Rect, Rounding, Stroke, TextureHandle, Vec2};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    sync::Arc,
};

enum Data {
    Image(egui::ColorImage, Vec<(String, String)>),
    Text(String, String, bool),
    Archive(Vec<(String, u64, bool)>),
    Folder { dirs: usize, files: usize, bytes: u64, names: Vec<(String, bool)> },
    Media(media::Info, Option<egui::ColorImage>),
    Hex(Vec<u8>),
    /// PDF: Seiten rendert `pdfview` im Hintergrund
    Pdf,
    Error(String),
}

pub struct Preview {
    target: Option<PathBuf>,
    rx: Option<Receiver<(PathBuf, Data, bool)>>,
    /// angezeigtes Bild hat durchsichtige Stellen
    alpha: bool,
    /// Texterkennung erst starten, wenn das Bild eine Weile gezeigt wird (nicht beim schnellen Durchblättern)
    ocr_due: Option<std::time::Instant>,
    /// Bereich, in dem Bild, Video oder Cover gezeigt wird (dort sitzen die Vor/Zurück-Knöpfe)
    stage: Option<Rect>,
    /// großes Preview: Spalte mit allen Details rechts
    show_details: bool,
    /// angezeigter Maßstab bezogen aufs Original (Zoomanzeige) und Originalbreite
    fit_k: f32,
    orig_w: f32,
    /// Cloud: Eckdaten (Größe, Datum) kommen aus dem Hintergrund
    info_rx: Option<Receiver<Vec<(String, String)>>>,
    data: Option<Data>,
    tex: Option<TextureHandle>,
    info: Vec<(String, String)>,
    md_source: bool,
    /// laufende Wiedergabe der angezeigten Datei
    player: Option<Player>,
    /// Lautstärke bleibt beim Dateiwechsel erhalten
    volume: f32,
    /// Maus über dem Player → Tasten (Leertaste, Pfeile) gehören dem Player
    hot: bool,
    /// Syntaxfarben für Quelltext (im Hintergrund, Zeile für Zeile)
    hl: Option<crate::syntax::Highlight>,
    /// Wellenform der angezeigten Audiodatei
    wave: Option<media::Waveform>,
    /// das Video dieser Vorschau läuft gerade im Bild-in-Bild-Fenster
    pip_out: bool,
    /// PDF-Seiten der angezeigten Datei
    pdf: Option<crate::pdfview::PdfView>,
    /// Text- und Quelltextansicht (markieren, kopieren; im großen Preview auch bearbeiten)
    code: crate::codeedit::CodeEdit,
    /// Bearbeitung läuft (nur im großen Preview)
    edit: Option<Edit>,
    /// große Vorschau (eigener Tab): dort lässt sich Text bearbeiten
    pub big: bool,
    /// erkannter Text im angezeigten Bild (markierbar)
    ocr: Option<Ocr>,
    /// Bild- bzw. Audioeditor (nur im großen Preview)
    img_edit: Option<crate::imgedit::ImageEditor>,
    aud_edit: Option<crate::audioedit::AudioEditor>,
    vid_edit: Option<crate::videoedit::VideoEditor>,
    /// Bildzoom im großen Preview (None = einpassen) und Verschiebung der Bildmitte
    img_zoom: Option<f32>,
    /// beim nächsten Zeichnen gleich den Bildeditor öffnen (z. B. „Im Editor“ aus dem KI-Chat)
    pub want_editor: bool,
    img_pan: Vec2,
    /// kurze Rückmeldung („Kopiert“) mit Zeitpunkt; auch aus Hintergrund-Threads gesetzt
    note: Arc<std::sync::Mutex<Option<(String, std::time::Instant)>>>,
}

impl Default for Preview {
    fn default() -> Self {
        Preview { target: None, rx: None, alpha: false, ocr_due: None, stage: None, show_details: std::env::var_os("FOLDEX_SHOT_DETAILS").is_some(), fit_k: 1.0, orig_w: 1.0, info_rx: None, data: None, tex: None, info: Vec::new(), md_source: false, player: None, volume: 0.8, hot: false, hl: None, wave: None, pip_out: false, pdf: None, code: crate::codeedit::CodeEdit::new(""), edit: None, big: false, ocr: None, img_edit: None, aud_edit: None, vid_edit: None, img_zoom: None, want_editor: false, img_pan: Vec2::ZERO, note: Arc::default() }
    }
}

/// Bearbeitung einer Textdatei im großen Preview. Zeilenenden (CRLF) und BOM bleiben beim Speichern erhalten.
/// Texterkennung im angezeigten Bild (läuft im Hintergrund an, sobald das Bild da ist).
struct Ocr {
    rx: Option<Receiver<Result<Vec<crate::ocr::Word>, String>>>,
    words: Vec<crate::ocr::Word>,
    err: Option<String>,
    sel: crate::ocr::Selection,
}

impl Ocr {
    fn start(img: egui::ColorImage, ctx: &egui::Context) -> Ocr {
        let (tx, rx) = mpsc::channel();
        let c = ctx.clone();
        std::thread::spawn(move || {
            // Umwandlung im Hintergrund (bei großen Bildern sonst ein spürbarer Ruckler)
            let px: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_srgba_unmultiplied()).collect();
            let (w, h) = (img.size[0] as u32, img.size[1] as u32);
            let r = image::RgbaImage::from_raw(w, h, px).ok_or_else(|| "Bild ungültig".to_string()).and_then(|i| crate::ocr::recognize(&image::DynamicImage::ImageRgba8(i)));
            let _ = tx.send(r);
            c.request_repaint();
        });
        Ocr { rx: Some(rx), words: Vec::new(), err: None, sel: Default::default() }
    }
}

struct Edit {
    text: String,
    /// Prüfsumme des zuletzt gespeicherten Stands (zeigt „geändert“)
    saved: u64,
    crlf: bool,
    bom: bool,
    /// Syntaxfarben; nach einer Tipppause neu berechnet
    hl: Option<crate::syntax::Highlight>,
    hl_of: u64,
    changed_at: std::time::Instant,
    err: Option<String>,
}

fn text_hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Datei zum Bearbeiten ganz lesen (nur UTF-8, höchstens 8 MB).
fn open_edit(p: &Path, ctx: &egui::Context) -> Result<Edit, String> {
    let bytes = std::fs::read(p).map_err(|e| e.to_string())?;
    if bytes.len() > 8 * 1024 * 1024 {
        return Err("Zu groß zum Bearbeiten (über 8 MB)".into());
    }
    let bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
    let raw = std::str::from_utf8(&bytes[if bom { 3 } else { 0 }..]).map_err(|_| "Keine UTF-8-Textdatei – Bearbeiten würde sie beschädigen".to_string())?;
    let crlf = raw.contains("\r\n");
    let text = raw.replace("\r\n", "\n");
    let name = p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let h = text_hash(&text);
    Ok(Edit { hl: Some(crate::syntax::Highlight::start(Arc::from(text.as_str()), &name, ctx)), hl_of: h, saved: h, text, crlf, bom, changed_at: std::time::Instant::now(), err: None })
}

fn set_note(note: &std::sync::Mutex<Option<(String, std::time::Instant)>>, msg: &str) {
    if let Ok(mut n) = note.lock() {
        *n = Some((msg.to_string(), std::time::Instant::now()));
    }
}

/// Bild in die Zwischenablage (im Hintergrund, Rückmeldung über `note`).
fn copy_image_bg(p: PathBuf, note: Arc<std::sync::Mutex<Option<(String, std::time::Instant)>>>, ctx: egui::Context) {
    std::thread::spawn(move || {
        // Android: die Datei selbst (Adresse) in die Zwischenablage – andere Apps fügen sie als Bild ein
        #[cfg(target_os = "android")]
        let r = crate::android::set_clip_file(&p, "image/*");
        #[cfg(not(target_os = "android"))]
        let r = convert::load_image(&p, 2048).and_then(|img| crate::clip::set_image(&img));
        if let Ok(mut n) = note.lock() {
            *n = Some((if r.is_ok() { "Bild kopiert".into() } else { format!("Kopieren fehlgeschlagen: {}", r.err().unwrap_or_default()) }, std::time::Instant::now()));
        }
        ctx.request_repaint();
    });
}

/// Was der Explorer nach einer Aktion in der Vorschau tun soll.
pub enum PreviewOut {
    /// ffmpeg installieren (winget in einem Terminal-Tab)
    InstallFfmpeg,
    /// Video ins Bild-in-Bild-Fenster geben (der Explorer übernimmt den Player mit `take_player`)
    Pip,
    /// Bild-in-Bild beenden und hier weiterspielen
    PipBack,
    /// Zur vorigen/nächsten Datei derselben Art (Bild, Audio, Video) im selben Ordner wechseln
    Goto(PathBuf),
    /// Datei teilen (Foldex-Teilen bzw. Teilen-Menü von Android)
    Share(PathBuf),
}

/// Nachbardatei derselben Art (Bild/Audio/Video) im Ordner von `p`, `dir` = -1 oder +1, am Ende geht es von vorn los.
pub fn sibling(p: &Path, dir: i32) -> Option<PathBuf> {
    let class = convert::class_of(p);
    if !matches!(class, Class::Image | Class::Audio | Class::Video) {
        return None;
    }
    let parent = p.parent()?;
    let mut v: Vec<PathBuf> = std::fs::read_dir(parent)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|q| convert::class_of(q) == class && q.is_file())
        .collect();
    if v.len() < 2 {
        return None;
    }
    let key = |q: &PathBuf| q.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    v.sort_by(|a, b| crate::pane::natural_cmp(&key(a), &key(b)));
    let i = v.iter().position(|q| q == p)? as i32;
    let n = v.len() as i32;
    Some(v[((i + dir) % n + n) as usize % n as usize].clone())
}

fn human(n: u64) -> String {
    crate::fsops::human(n)
}

fn meta_info(p: &Path) -> Vec<(String, String)> {
    let mut v = Vec::new();
    if let Ok(m) = std::fs::metadata(p) {
        if m.is_file() {
            v.push((crate::i18n::tr("Größe").into(), human(m.len())));
        }
        if let Ok(t) = m.modified() {
            v.push((crate::i18n::tr("Geändert").into(), chrono::DateTime::<chrono::Local>::from(t).format("%d.%m.%Y %H:%M").to_string()));
        }
    }
    let e = convert::ext_of(p);
    if !e.is_empty() {
        v.push((crate::i18n::tr("Typ").into(), format!("{} (.{e})", crate::i18n::tr(convert::class_name(convert::class(&e))))));
    }
    v
}

fn color_image(img: &image::DynamicImage) -> egui::ColorImage {
    let img = if img.width() > 2048 || img.height() > 2048 { img.thumbnail(2048, 2048) } else { img.clone() };
    let rgba = img.to_rgba8();
    egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw())
}

fn run(cmd: &str, args: &[&std::ffi::OsStr]) -> Option<Vec<u8>> {
    let mut c = convert::quiet(Path::new(cmd));
    c.args(args);
    let o = c.output().ok()?;
    o.status.success().then_some(o.stdout)
}

/// Audio/Video: Kenndaten (ffprobe bzw. eingebauter Dekoder) und gleichzeitig Standbild bzw. Cover über ffmpeg,
/// sonst Vorschau/Cover von Windows.
fn media(p: &Path) -> Data {
    let video = convert::class_of(p) == Class::Video;
    let (info, frame) = std::thread::scope(|s| {
        let fr = s.spawn(|| convert::ffmpeg().and_then(|ff| grab_frame(&ff, p, video)));
        let info = media::probe(p);
        (info, fr.join().ok().flatten())
    });
    Data::Media(info, frame.or_else(|| thumbnail(p)))
}

/// Erstes (sichtbares) Bild eines Videos, z. B. als Vorschaubild in der Dateiliste.
pub fn video_frame(p: &Path) -> Option<egui::ColorImage> {
    convert::ffmpeg().and_then(|ff| grab_frame(&ff, p, true))
}

/// Ein Bild aus der Datei: bei Videos nach einer Sekunde (zu kurz oder ohne Schlüsselbild: das erste), bei
/// Audio das eingebettete Cover. BMP statt PNG: schneller kodiert und gelesen.
fn grab_frame(ff: &Path, p: &Path, video: bool) -> Option<egui::ColorImage> {
    let grab = |at: Option<&str>| {
        let mut a: Vec<&std::ffi::OsStr> = ["-v", "error"].iter().map(std::ffi::OsStr::new).collect();
        if let Some(at) = at {
            a.push(std::ffi::OsStr::new("-ss"));
            a.push(std::ffi::OsStr::new(at));
        }
        a.push(std::ffi::OsStr::new("-i"));
        a.push(p.as_os_str());
        a.extend(["-an", "-sn", "-frames:v", "1", "-vf", "scale='min(960,iw)':-2", "-f", "image2pipe", "-vcodec", "bmp", "-"].iter().map(std::ffi::OsStr::new));
        run(&ff.to_string_lossy(), &a).filter(|b| !b.is_empty()).and_then(|b| image::load_from_memory(&b).ok()).map(|i| color_image(&i))
    };
    if !video {
        return grab(None);
    }
    // das erste Bild; ist es (fast) schwarz (Einblendung), eines nach einer Sekunde
    let first = grab(None);
    let dark = |i: &egui::ColorImage| {
        let n = i.pixels.len().max(1);
        let step = (n / 4096).max(1);
        let sum: u64 = i.pixels.iter().step_by(step).map(|c| c.r() as u64 + c.g() as u64 + c.b() as u64).sum();
        sum / ((n / step) as u64 * 3).max(1) < 14
    };
    match first {
        Some(f) if !dark(&f) => Some(f),
        f => grab(Some("1")).filter(|i| !dark(i)).or(f),
    }
}

// ───────────── Zwischenspeicher: zuletzt gezeigte und vorab geladene Bilder und Medien ─────────────

struct Cached {
    path: PathBuf,
    stamp: (u64, Option<std::time::SystemTime>),
    bytes: usize,
    data: Data,
}

const CACHE_BYTES: usize = if cfg!(target_os = "android") { 64 << 20 } else { 192 << 20 };

fn cache() -> &'static std::sync::Mutex<std::collections::VecDeque<Cached>> {
    static C: std::sync::OnceLock<std::sync::Mutex<std::collections::VecDeque<Cached>>> = std::sync::OnceLock::new();
    C.get_or_init(Default::default)
}

fn stamp(p: &Path) -> Option<(u64, Option<std::time::SystemTime>)> {
    let m = std::fs::metadata(p).ok()?;
    m.is_file().then(|| (m.len(), m.modified().ok()))
}

impl Data {
    /// Kopie für den Zwischenspeicher (nur Bilder und Medien) und ihr ungefährer Speicherbedarf
    fn for_cache(&self) -> Option<(Data, usize)> {
        let px = |i: &egui::ColorImage| i.pixels.len() * 4;
        match self {
            Data::Image(i, x) => Some((Data::Image(i.clone(), x.clone()), px(i) + 512)),
            Data::Media(info, f) => Some((Data::Media(info.clone(), f.clone()), f.as_ref().map_or(0, px) + 1024)),
            _ => None,
        }
    }
}

fn cache_get(p: &Path) -> Option<Data> {
    let st = stamp(p)?;
    let mut c = cache().lock().ok()?;
    let i = c.iter().position(|e| e.path == p && e.stamp == st)?;
    let e = c.remove(i)?;
    let d = e.data.for_cache().map(|x| x.0);
    c.push_back(e);
    d
}

fn cache_has(p: &Path) -> bool {
    let st = stamp(p);
    cache().lock().is_ok_and(|c| c.iter().any(|e| e.path == p && Some(e.stamp) == st))
}

fn cache_put(p: &Path, d: &Data) {
    let (Some(st), Some((data, bytes))) = (stamp(p), d.for_cache()) else { return };
    if bytes > CACHE_BYTES / 3 {
        return;
    }
    if let Ok(mut c) = cache().lock() {
        c.retain(|e| e.path != p);
        c.push_back(Cached { path: p.to_path_buf(), stamp: st, bytes, data });
        while c.iter().map(|e| e.bytes).sum::<usize>() > CACHE_BYTES {
            c.pop_front();
        }
    }
}

/// Zähler der angezeigten Dateien: Vorladen bricht ab, sobald eine andere Datei gewählt wurde
static SHOWN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Nach dem Laden die Nachbardateien derselben Art vorab laden (Bilder: nächste und vorige, Medien: nächste),
/// damit Vor/Zurück sofort da ist.
fn prefetch(p: &Path, gen: u64) {
    let dirs: &[i32] = match convert::class_of(p) {
        Class::Image => &[1, -1],
        Class::Audio | Class::Video => &[1],
        _ => return,
    };
    for &d in dirs {
        if SHOWN.load(std::sync::atomic::Ordering::Relaxed) != gen {
            return;
        }
        if let Some(q) = sibling(p, d) {
            if !cache_has(&q) {
                let _ = load(&q);
            }
        }
    }
}

/// Miniaturansicht von Windows (PDF, Office, Videos, Schriften …).
fn thumbnail(p: &Path) -> Option<egui::ColorImage> {
    shell_image(p, 512)
}

/// Bild von Windows (Shell/WIC): Vorschauen, aber auch HEIC, AVIF, PDF (erste Seite) in `px` Größe.
#[cfg(windows)]
pub fn shell_image(p: &Path, px: i32) -> Option<egui::ColorImage> {
    shell_bitmap(&p.to_string_lossy(), px, false)
}

/// Programmsymbol über die Shell: Pfad einer EXE oder „shell:AppsFolder\<App-ID>“ (Store-Apps).
#[cfg(windows)]
pub fn shell_icon(name: &str, px: i32) -> Option<egui::ColorImage> {
    shell_bitmap(name, px, true)
}

#[cfg(not(windows))]
pub fn shell_icon(_name: &str, _px: i32) -> Option<egui::ColorImage> {
    None
}

#[cfg(windows)]
fn shell_bitmap(name: &str, px: i32, icon: bool) -> Option<egui::ColorImage> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SIIGBF_THUMBNAILONLY};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| {
            let f: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(name), None).ok()?;
            let flags = if icon { SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK } else { SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK };
            let hb = f.GetImage(SIZE { cx: px, cy: px }, flags).ok()?;
            let mut bmp: BITMAP = std::mem::zeroed();
            let ok = GetObjectW(hb.into(), std::mem::size_of::<BITMAP>() as i32, Some((&raw mut bmp).cast())) != 0;
            let (w, h) = (bmp.bmWidth.max(0) as usize, bmp.bmHeight.unsigned_abs() as usize);
            let mut px = vec![0u8; w * h * 4];
            let mut bi: BITMAPINFO = std::mem::zeroed();
            bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = w as i32;
            bi.bmiHeader.biHeight = -(h as i32);
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB.0;
            let dc = CreateCompatibleDC(None);
            let lines = if ok && w > 0 && h > 0 { GetDIBits(dc, hb, 0, h as u32, Some(px.as_mut_ptr().cast()), &raw mut bi, DIB_RGB_COLORS) } else { 0 };
            let _ = DeleteDC(dc);
            let _ = DeleteObject(hb.into());
            if lines == 0 {
                return None;
            }
            let no_alpha = px.chunks_exact(4).all(|c| c[3] == 0);
            for c in px.chunks_exact_mut(4) {
                c.swap(0, 2);
                if no_alpha {
                    c[3] = 255;
                }
            }
            Some(egui::ColorImage::from_rgba_unmultiplied([w, h], &px))
        })();
        CoUninitialize();
        res
    }
}

#[cfg(not(windows))]
pub fn shell_image(_p: &Path, _px: i32) -> Option<egui::ColorImage> {
    None
}

/// Inhalt laden – Bilder und Medien zuerst aus dem Zwischenspeicher.
fn load(p: &Path) -> Data {
    let cacheable = matches!(convert::class_of(p), Class::Image | Class::Audio | Class::Video);
    if cacheable {
        if let Some(d) = cache_get(p) {
            return d;
        }
    }
    let d = load_raw(p);
    if cacheable {
        cache_put(p, &d);
    }
    d
}

fn load_raw(p: &Path) -> Data {
    let md = match std::fs::metadata(p) {
        Ok(m) => m,
        Err(e) => return Data::Error(e.to_string()),
    };
    if md.is_dir() {
        let (mut dirs, mut files, mut bytes, mut names) = (0, 0, 0u64, Vec::new());
        match std::fs::read_dir(p) {
            Ok(rd) => {
                for e in rd.flatten() {
                    let d = e.file_type().is_ok_and(|t| t.is_dir());
                    if d {
                        dirs += 1;
                    } else {
                        files += 1;
                        bytes += e.metadata().map_or(0, |m| m.len());
                    }
                    if names.len() < 60 {
                        names.push((e.file_name().to_string_lossy().into_owned(), d));
                    }
                }
            }
            Err(e) => return Data::Error(e.to_string()),
        }
        names.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.to_lowercase().cmp(&b.0.to_lowercase())));
        return Data::Folder { dirs, files, bytes, names };
    }
    let ext = convert::ext_of(p);
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // Schnellansicht: Schriften, 3D-Modelle, Office-Dokumente
    match ext.as_str() {
        "ttf" | "otf" | "ttc" => {
            return match crate::quicklook::font_specimen(p) {
                Ok((img, info)) => Data::Image(img, info),
                Err(e) => Data::Error(e),
            }
        }
        "obj" | "stl" | "glb" | "gltf" if md.len() < 400 << 20 => {
            return match crate::quicklook::load_model(p, &ext) {
                Ok(t) => Data::Image(crate::quicklook::render_model(&t, 900, 680, 35.0, 22.0, [90, 150, 255]), crate::quicklook::model_info(&t)),
                Err(e) => Data::Error(e),
            }
        }
        "docx" | "odt" | "rtf" | "epub" | "xlsx" | "pptx" | "odp" => {
            if let Some(md) = crate::quicklook::office_markdown(p, &ext) {
                return Data::Text(md, "md".into(), false);
            }
        }
        _ => {}
    }
    match convert::class(&ext) {
        // nur so groß wie die Vorschau braucht (JPEG wird schon beim Dekodieren verkleinert)
        Class::Image => match convert::load_image_max(p, if cfg!(target_os = "android") { 1440 } else { 1800 }) {
            Ok((img, (w, h))) => {
                let info = vec![("Abmessungen".to_string(), format!("{w} × {h} px"))];
                Data::Image(color_image(&img), info)
            }
            Err(e) => thumbnail(p).map(|i| Data::Image(i, vec![])).unwrap_or(Data::Error(e)),
        },
        Class::Audio | Class::Video => media(p),
        Class::Document if ext == "pdf" && (cfg!(windows) || cfg!(target_os = "android")) => Data::Pdf,
        Class::Archive if ext == "zip" => match std::fs::File::open(p).map_err(|e| e.to_string()).and_then(|f| zip::ZipArchive::new(f).map_err(|e| e.to_string())) {
            Ok(mut z) => Data::Archive(
                (0..z.len().min(2000)).filter_map(|i| z.by_index(i).ok().map(|f| (f.name().to_string(), f.size(), f.is_dir()))).collect(),
            ),
            Err(e) => Data::Error(e),
        },
        Class::Archive if ext == "tar" || name.ends_with(".tar.gz") || ext == "tgz" => {
            let f = match std::fs::File::open(p) {
                Ok(f) => f,
                Err(e) => return Data::Error(e.to_string()),
            };
            let r: Box<dyn std::io::Read> = if ext == "tar" { Box::new(f) } else { Box::new(flate2::read::GzDecoder::new(f)) };
            let mut a = tar::Archive::new(r);
            match a.entries() {
                Ok(es) => Data::Archive(
                    es.flatten()
                        .take(2000)
                        .filter_map(|e| Some((e.path().ok()?.to_string_lossy().into_owned(), e.header().size().unwrap_or(0), e.header().entry_type().is_dir())))
                        .collect(),
                ),
                Err(e) => Data::Error(e.to_string()),
            }
        }
        _ => {
            // Text erkennen: die ersten Bytes ohne Nullbytes und gültiges UTF-8
            let mut buf = vec![0u8; 256 * 1024];
            let n = match std::fs::File::open(p).and_then(|mut f| std::io::Read::read(&mut f, &mut buf)) {
                Ok(n) => n,
                Err(e) => return Data::Error(e.to_string()),
            };
            buf.truncate(n);
            let texty = !buf.iter().take(8192).any(|&b| b == 0);
            if texty && (crate::editors::is_text(&name) || std::str::from_utf8(&buf[..buf.len().min(8192)]).is_ok() || ext.is_empty()) {
                let truncated = md.len() > buf.len() as u64;
                // Zeilenenden vereinheitlichen (Markieren/Kopieren, Syntaxfarben je Zeile)
                return Data::Text(String::from_utf8_lossy(&buf).replace("\r\n", "\n"), ext, truncated);
            }
            match thumbnail(p) {
                Some(i) => Data::Image(i, vec![]),
                None => {
                    buf.truncate(1024);
                    Data::Hex(buf)
                }
            }
        }
    }
}

impl Preview {
    /// Neue Datei anzeigen: alles zurücksetzen und im Hintergrund laden.
    fn retarget(&mut self, target: Option<&Path>, ctx: &egui::Context) {
        if let Some(p) = self.player.take() {
            self.volume = p.volume;
        }
        self.hot = false;
        self.target = target.map(Path::to_path_buf);
        self.data = None;
        self.tex = None;
        self.hl = None;
        self.img_zoom = None;
        self.img_pan = Vec2::ZERO;
        self.wave = None;
        self.edit = None;
        self.code = crate::codeedit::CodeEdit::new(&target.map_or_else(String::new, |p| p.display().to_string()));
        self.pip_out = false;
        self.pdf = None;
        self.ocr = None;
        self.img_edit = None;
        self.aud_edit = None;
        self.vid_edit = None;
        self.info.clear();
        self.alpha = false;
        self.ocr_due = None;
        self.stage = None;
        let gen = SHOWN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if let Some(p) = &self.target {
            let (tx, rx) = mpsc::channel();
            let (p2, c2) = (p.clone(), ctx.clone());
            let cloud = crate::fsx::slow(p);
            let (itx, irx) = mpsc::channel();
            std::thread::spawn(move || {
                // Cloud: auch die Eckdaten erst hier lesen – das Laufwerk kann gerade hängen
                if cloud {
                    let _ = itx.send(meta_info(&p2));
                    c2.request_repaint();
                }
                let d = load(&p2);
                // durchsichtig? Dann Schachbrett dahinter, sonst abgerundete Ecken
                let alpha = matches!(&d, Data::Image(i, _) if i.pixels.iter().any(|c| c.a() < 250));
                let _ = tx.send((p2.clone(), d, alpha));
                c2.request_repaint();
                // Cloud-Dateien nicht vorab laden (das hieße herunterladen)
                if !cloud {
                    prefetch(&p2, gen);
                }
            });
            self.rx = Some(rx);
            if cloud {
                self.info_rx = Some(irx);
            } else {
                self.info = meta_info(p);
            }
        }
    }

    /// Vorschau für die Datei eines Players aus dem Bild-in-Bild, die ihn sofort weiterspielen lässt.
    pub fn with_player(pl: Player, ctx: &egui::Context) -> Preview {
        let mut pv = Preview::default();
        pv.retarget(Some(&pl.path.clone()), ctx);
        let _ = pv.adopt(pl);
        pv
    }

    /// Inhalt neu laden lassen (z. B. nach Änderungen von außen) – nur, wenn nichts bearbeitet wird
    pub fn invalidate(&mut self) {
        if !self.unsaved() && self.player.is_none() {
            self.target = None;
        }
    }

    /// Gibt es ungespeicherte Änderungen im Bearbeitungsmodus?
    pub fn unsaved(&self) -> bool {
        self.edit.as_ref().is_some_and(|e| text_hash(&e.text) != e.saved) || self.img_edit.as_ref().is_some_and(|e| e.modified) || self.aud_edit.as_ref().is_some_and(|e| e.modified) || self.vid_edit.as_ref().is_some_and(|e| e.modified)
    }

    /// Bild- oder Audioeditor geöffnet (übernimmt Tasten und den ganzen Bereich)
    pub fn editing_media(&self) -> bool {
        self.img_edit.is_some() || self.aud_edit.is_some() || self.vid_edit.is_some()
    }

    /// Kurze Rückmeldung („Kopiert“) unten rechts, zwei Sekunden lang.
    fn draw_note(&self, ui: &egui::Ui, rect: Rect, th: &Theme) {
        let Some((msg, at)) = self.note.lock().ok().and_then(|n| n.clone()) else { return };
        let age = at.elapsed().as_secs_f32();
        if age > 2.2 {
            return;
        }
        let g = ui.fonts(|f| f.layout_no_wrap(msg, FontId::proportional(12.5), th.text));
        let r = Rect::from_min_size(rect.right_bottom() - g.size() - vec2(34.0, 30.0), g.size() + vec2(20.0, 10.0));
        let p = ui.painter();
        p.rect(r, crate::ui::rad(6.0), th.bg, Stroke::new(1.0, th.line));
        p.galley(r.min + vec2(10.0, 5.0), g, th.text);
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
    }

    /// Text und Quelltext: markieren/kopieren; im großen Preview bearbeiten (Vorschläge, Symbole, Strg+S).
    fn text_ui(&mut self, ui: &mut egui::Ui, th: &Theme, p: &Path) {
        use crate::ui::{cmd_btn, Ic};
        let Some(Data::Text(mut t, ext, mut truncated)) = self.data.take() else { return };
        let ctx = ui.ctx().clone();
        let md = matches!(ext.as_str(), "md" | "markdown");
        let modified = self.unsaved();
        let (mut start, mut stop, mut save, mut jump) = (false, false, false, None);
        if self.edit.is_some() && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S)) {
            save = true;
        }
        // nur für Bildschirmfotos (FOLDEX_SHOT): FOLDEX_SHOT_EDIT="<Zeile>:<Text>" öffnet die Bearbeitung und tippt
        static DEV_EDIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if self.big && std::env::var_os("FOLDEX_SHOT").is_some() && !DEV_EDIT.swap(true, std::sync::atomic::Ordering::Relaxed) {
            if let Some((l, s)) = std::env::var("FOLDEX_SHOT_EDIT").ok().as_deref().and_then(|v| v.split_once(':')) {
                start = true;
                self.code.dev_type = l.parse().ok().map(|l: usize| (l, s.to_string()));
            }
        }
        ui.horizontal(|ui| {
            if let Some(e) = &self.edit {
                ui.label(egui::RichText::new(crate::i18n::tr("Bearbeiten")).size(13.0).strong());
                if modified {
                    ui.label(egui::RichText::new(crate::i18n::tr("● geändert")).size(12.0).color(th.accent));
                }
                if let Some((l, c)) = self.code.caret {
                    ui.label(egui::RichText::new(format!("Z. {l}, Sp. {c}")).size(12.0).color(th.sub));
                }
                if let Some(err) = &e.err {
                    ui.label(egui::RichText::new(err).size(12.0).color(th.danger));
                }
            } else if md {
                ui.selectable_value(&mut self.md_source, false, "Formatiert");
                ui.selectable_value(&mut self.md_source, true, "Quelltext");
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.edit.is_some() {
                    if cmd_btn(ui, th, Some(Ic::Check), "Speichern", modified, false).on_hover_text(crate::i18n::tr("Strg+S")).clicked() {
                        save = true;
                    }
                    let close = cmd_btn(ui, th, Some(Ic::Close), if modified { "Verwerfen" } else { "Fertig" }, true, false);
                    if close.on_hover_text(if modified { "Änderungen verwerfen und zurück zur Ansicht" } else { "Zurück zur Ansicht" }).clicked() {
                        stop = true;
                    }
                    // Definitionen der Datei (Funktionen, Typen, Variablen) – Klick springt hin
                    let resp = cmd_btn(ui, th, Some(Ic::Code), "Symbole", true, true);
                    let pid = ui.id().with("pv_syms");
                    if resp.clicked() {
                        ui.memory_mut(|m| m.toggle_popup(pid));
                    }
                    egui::popup_below_widget(ui, pid, &resp, egui::PopupCloseBehavior::CloseOnClick, |ui| {
                        ui.set_min_width(260.0);
                        let defs = self.code.definitions();
                        if defs.is_empty() {
                            ui.label(egui::RichText::new(crate::i18n::tr("Keine Definitionen erkannt")).color(th.sub));
                        }
                        egui::ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
                            for s in defs {
                                let what = match s.kind {
                                    crate::codeedit::Kind::Function => "ƒ",
                                    crate::codeedit::Kind::Type => "T",
                                    _ => "v",
                                };
                                let line = s.line.unwrap_or(0);
                                if ui.selectable_label(false, format!("{what}  {}   · Z. {}", s.name, line + 1)).clicked() {
                                    jump = Some(line);
                                }
                            }
                        });
                    });
                } else {
                    if cmd_btn(ui, th, Some(Ic::Copy), "Kopieren", true, false).on_hover_text(crate::i18n::tr("Ganzen Text kopieren – oder Text markieren und Strg+C")).clicked() {
                        ctx.copy_text(t.clone());
                        set_note(&self.note, "Text kopiert");
                    }
                    if self.big && cmd_btn(ui, th, Some(Ic::Rename), "Bearbeiten", true, false).on_hover_text(crate::i18n::tr("Text hier bearbeiten – mit Vorschlägen beim Schreiben")).clicked() {
                        start = true;
                    }
                }
            });
        });
        if let Some(l) = jump {
            self.code.jump_to(l);
        }
        // Platz für den Hinweis unten freihalten, damit er nicht aus dem Bereich rutscht
        let note_h = if truncated && self.edit.is_none() { 20.0 } else { 0.0 };
        let size = vec2(ui.available_width(), (ui.available_height() - note_h).max(40.0));
        if let Some(e) = &mut self.edit {
            if self.code.show(ui, th, &mut e.text, true, &ext, e.hl.as_ref(), size) {
                e.changed_at = std::time::Instant::now();
                e.err = None;
            }
            // Syntaxfarben nach einer kurzen Tipppause neu berechnen
            let h = text_hash(&e.text);
            if h != e.hl_of {
                if e.changed_at.elapsed() > std::time::Duration::from_millis(600) {
                    let name = p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    e.hl = Some(crate::syntax::Highlight::start(Arc::from(e.text.as_str()), &name, &ctx));
                    e.hl_of = h;
                } else {
                    ctx.request_repaint_after(std::time::Duration::from_millis(650));
                }
            }
        } else if md && !self.md_source {
            egui::ScrollArea::vertical().id_salt("pv_md").auto_shrink([false, false]).max_height(size.y).show(ui, |ui| markdown(ui, th, &t));
        } else {
            let mut s: &str = &t;
            self.code.show(ui, th, &mut s, false, &ext, self.hl.as_ref(), size);
        }
        if truncated && self.edit.is_none() {
            ui.label(egui::RichText::new(crate::i18n::tr("Nur die ersten 256 KB werden angezeigt.")).size(11.5).color(th.sub));
        }
        if start {
            match open_edit(p, &ctx) {
                Ok(e) => self.edit = Some(e),
                Err(err) => set_note(&self.note, &err),
            }
        }
        if save {
            if let Some(e) = &mut self.edit {
                let body = if e.crlf { e.text.replace('\n', "\r\n") } else { e.text.clone() };
                let mut bytes = if e.bom { vec![0xEF, 0xBB, 0xBF] } else { Vec::new() };
                bytes.extend_from_slice(body.as_bytes());
                // Cloud: im Hintergrund speichern (das Laufwerk kann gerade hängen), Fehler kommen als Hinweis
                let r = if crate::fsx::slow(p) {
                    let (p2, note) = (p.to_path_buf(), self.note.clone());
                    std::thread::spawn(move || {
                        if let Err(e) = crate::themes::write_atomic(&p2, &bytes) {
                            set_note(&note, &format!("Speichern fehlgeschlagen: {e}"));
                        }
                    });
                    Ok(())
                } else {
                    crate::themes::write_atomic(p, &bytes)
                };
                match r {
                    Ok(()) => {
                        e.saved = text_hash(&e.text);
                        // die Ansicht zeigt ab jetzt den gespeicherten Stand
                        t = e.text.clone();
                        truncated = false;
                        let name = p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                        self.hl = Some(crate::syntax::Highlight::start(Arc::from(t.as_str()), &name, &ctx));
                        if !crate::fsx::slow(p) {
                            self.info = meta_info(p);
                        }
                        set_note(&self.note, "Gespeichert");
                    }
                    Err(err) => e.err = Some(format!("Speichern fehlgeschlagen: {err}")),
                }
            }
        }
        if stop {
            self.edit = None;
        }
        self.data = Some(Data::Text(t, ext, truncated));
    }

    /// Player für das Bild-in-Bild-Fenster herausgeben; die Vorschau zeigt solange einen Hinweis.
    pub fn take_player(&mut self) -> Option<Player> {
        let mut pl = self.player.take()?;
        self.volume = pl.volume;
        self.pip_out = true;
        self.hot = false;
        pl.pip = true;
        pl.pip_request = false;
        Some(pl)
    }

    /// Player aus dem Bild-in-Bild zurücknehmen – nur, wenn diese Vorschau dieselbe Datei zeigt
    /// (dann läuft die Wiedergabe hier ohne Unterbrechung weiter); sonst kommt er zurück.
    pub fn adopt(&mut self, mut pl: Player) -> Result<(), Player> {
        if self.target.as_deref() != Some(pl.path.as_path()) {
            return Err(pl);
        }
        pl.pip = false;
        pl.pip_request = false;
        // gilt ab jetzt als in dieser Vorschau gezeigt (sonst hielte `tick` ihn sofort an)
        pl.touch();
        self.pip_out = false;
        self.player = Some(pl);
        Ok(())
    }

    /// Gehören die Tasten gerade dem Player (Vollbild oder Maus über dem Player)?
    pub fn wants_keys(&self) -> bool {
        self.editing_media() || self.player.as_ref().is_some_and(|p| p.fullscreen) || (self.hot && self.player.is_some())
    }

    /// Nach dem Zeichnen jedes Frames: Wurde die Vorschau nicht gezeigt (ausgeblendet, anderer Tab), pausiert
    /// die Wiedergabe und das Vollbild endet – sonst liefe der Ton unsichtbar weiter.
    pub fn tick(&mut self, ctx: &egui::Context, th: &Theme) {
        if let Some(e) = &mut self.vid_edit {
            e.tick(ctx);
        }
        if let Some(e) = &mut self.aud_edit {
            e.tick(ctx);
        }
        if let Some(p) = &mut self.player {
            if p.last_frame + 1 < ctx.cumulative_pass_nr() {
                p.pause();
                p.fullscreen = false;
                p.fullscreen_ui(ctx, th);
            }
        }
    }

    /// Vorschau für `target` anzeigen (lädt bei Wechsel neu). `multi` = (Anzahl, Größe) bei Mehrfachauswahl.
    /// `icons`: dieselben Symbole wie in der Dateiliste (Ordner- und Dateitypen einheitlich).
    pub fn ui(&mut self, ui: &mut egui::Ui, th: &Theme, icons: &mut Icons, target: Option<&Path>, multi: Option<(usize, u64)>) -> Option<PreviewOut> {
        let ctx = ui.ctx().clone();
        let mut out = None;
        if target.map(Path::to_path_buf) != self.target {
            self.retarget(target, &ctx);
        }
        if let Some(Ok(v)) = self.info_rx.as_ref().map(|r| r.try_recv()) {
            // vorne einsortieren; was die Vorschau schon ergänzt hat, bleibt dahinter
            let extra = std::mem::take(&mut self.info);
            self.info = v;
            for x in extra {
                if !self.info.contains(&x) {
                    self.info.push(x);
                }
            }
            self.info_rx = None;
        }
        if let Some(rx) = &self.rx {
            if let Ok((p, d, alpha)) = rx.try_recv() {
                if Some(&p) == self.target.as_ref() {
                    self.alpha = alpha;
                    match &d {
                        Data::Image(img, extra) => {
                            // kleine Bilder (Symbole, Pixelgrafik) scharf vergrößern; große mit Mipmaps glatt verkleinern
                            let small = img.size[0].max(img.size[1]) <= 256;
                            let opts = egui::TextureOptions {
                                magnification: if small { egui::TextureFilter::Nearest } else { egui::TextureFilter::Linear },
                                mipmap_mode: Some(egui::TextureFilter::Linear),
                                ..egui::TextureOptions::LINEAR
                            };
                            self.tex = Some(ctx.load_texture("preview", img.clone(), opts));
                            // Originalbreite aus „Abmessungen“ (das geladene Bild kann verkleinert sein)
                            self.orig_w = extra.iter().find(|(k, _)| k == "Abmessungen").and_then(|(_, v)| v.split(' ').next()?.parse::<f32>().ok()).unwrap_or(img.size[0] as f32);
                            // Text im Bild erkennen (winzige Symbole lohnen nicht; nur Windows hat eine Texterkennung).
                            // Erst nach kurzer Zeit: beim schnellen Durchblättern bremst sie sonst das Laden.
                            if cfg!(windows) && img.size[0].max(img.size[1]) >= 48 {
                                self.ocr_due = Some(std::time::Instant::now() + std::time::Duration::from_millis(450));
                            }
                            for x in extra {
                                if !self.info.contains(x) {
                                    self.info.insert(1.min(self.info.len()), x.clone());
                                }
                            }
                        }
                        Data::Pdf => self.pdf = Some(crate::pdfview::PdfView::open(&p, &ctx)),
                        Data::Media(info, frame) => {
                            if let Some(f) = frame {
                                self.tex = Some(ctx.load_texture("preview", f.clone(), egui::TextureOptions::LINEAR));
                            }
                            self.info.extend(info.rows.iter().cloned());
                            if info.has_audio && !info.has_video {
                                self.wave = Some(media::Waveform::start(&p, &ctx));
                            }
                        }
                        Data::Text(t, ext, _) if !matches!(ext.as_str(), "md" | "markdown") && !plain_text(ext) => {
                            // Syntaxfarben im Hintergrund berechnen; der Name bestimmt die Sprache
                            let name = p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                            self.hl = Some(crate::syntax::Highlight::start(Arc::from(t.as_str()), &name, &ctx));
                        }
                        _ => {}
                    }
                    self.data = Some(d);
                }
                self.rx = None;
            }
        }

        let rect = ui.available_rect_before_wrap();
        // nur für Bildschirmfotos (FOLDEX_SHOT): FOLDEX_SHOT_EDITOR=1 öffnet den Bild- bzw. Audioeditor mit Beispielen
        if self.big && !self.editing_media() && std::env::var_os("FOLDEX_SHOT").is_some() && std::env::var_os("FOLDEX_SHOT_EDITOR").is_some() {
            static DEV: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            match (&self.data, &self.target) {
                (Some(Data::Image(..)), Some(p)) if !DEV.swap(true, std::sync::atomic::Ordering::Relaxed) => {
                    if let Ok(mut e) = crate::imgedit::ImageEditor::open(p) {
                        e.dev_demo();
                        self.img_edit = Some(e);
                    }
                }
                (Some(Data::Media(info, _)), Some(p)) if !info.has_video && !DEV.swap(true, std::sync::atomic::Ordering::Relaxed) => {
                    if let Ok(mut e) = crate::audioedit::AudioEditor::open(p, info, &ctx, self.volume) {
                        e.dev_demo();
                        self.aud_edit = Some(e);
                    }
                }
                (Some(Data::Media(info, _)), Some(p)) if info.has_video && !DEV.swap(true, std::sync::atomic::Ordering::Relaxed) => {
                    if let Ok(mut e) = crate::videoedit::VideoEditor::open(p, info, &ctx, self.volume, self.tex.clone()) {
                        e.dev_demo();
                        self.vid_edit = Some(e);
                    }
                }
                _ => {}
            }
        }
        // Bild-/Audio-/Videoeditor nutzt den ganzen Bereich (nur im großen Preview)
        if self.big && self.editing_media() {
            ui.set_clip_rect(rect.intersect(ui.clip_rect()));
            // (neu laden?, Bildeditor danach offen lassen?)
            let (reload, keep_img) = if let Some(e) = &mut self.img_edit {
                match e.ui(ui, th, rect) {
                    Some(crate::imgedit::EditOut::Close) => {
                        self.img_edit = None;
                        (false, false)
                    }
                    Some(crate::imgedit::EditOut::Saved(p)) => (Some(p) == self.target, true),
                    None => (false, true),
                }
            } else if let Some(e) = &mut self.aud_edit {
                match e.ui(ui, th, rect) {
                    Some(crate::audioedit::AudioOut::Close) => {
                        self.aud_edit = None;
                        (false, false)
                    }
                    // Datei überschrieben: Editor zu, Vorschau zeigt den neuen Stand
                    Some(crate::audioedit::AudioOut::Saved(p)) => {
                        self.aud_edit = None;
                        (Some(p) == self.target, false)
                    }
                    None => (false, false),
                }
            } else if let Some(e) = &mut self.vid_edit {
                match e.ui(ui, th, rect) {
                    Some(crate::videoedit::VideoOut::Close) => {
                        self.vid_edit = None;
                        (false, false)
                    }
                    Some(crate::videoedit::VideoOut::Saved(p)) => {
                        self.vid_edit = None;
                        (Some(p) == self.target, false)
                    }
                    None => (false, false),
                }
            } else {
                (false, false)
            };
            if reload {
                // Vorschau neu laden; ein Bildeditor bleibt dabei offen
                let keep = if keep_img { self.img_edit.take() } else { None };
                let t = self.target.clone();
                self.retarget(t.as_deref(), &ctx);
                self.img_edit = keep;
                set_note(&self.note, "Gespeichert");
            }
            return out;
        }
        ui.painter().rect_filled(rect, 0.0, th.panel);
        self.hot = false;
        self.stage = None;
        // nichts zeichnet über den Vorschaubereich hinaus
        ui.set_clip_rect(rect.intersect(ui.clip_rect()));
        egui::Frame::none().inner_margin(Margin::same(14.0)).show(ui, |ui| {
            ui.set_width((rect.width() - 28.0).max(1.0));
            ui.set_max_height((rect.height() - 28.0).max(1.0));
            // Name, Kenndaten, formatiertes Markdown usw. lassen sich markieren und kopieren
            ui.style_mut().interaction.selectable_labels = true;
            if let Some((n, bytes)) = multi {
                ui.label(egui::RichText::new(format!("{n} Elemente ausgewählt")).size(16.0).strong());
                if bytes > 0 {
                    ui.label(egui::RichText::new(format!("Dateien zusammen {}", human(bytes))).color(th.sub));
                }
                return;
            }
            let Some(p) = self.target.clone() else {
                ui.add_space(30.0);
                ui.vertical_centered(|ui| {
                    ui.label(egui::RichText::new(crate::i18n::tr("Keine Auswahl")).size(15.0).color(th.sub));
                    ui.label(egui::RichText::new(crate::i18n::tr("Eine Datei auswählen, um sie hier anzusehen.")).size(12.5).color(th.sub));
                });
                return;
            };
            let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
            // Bild, Video, Audio: eigene Darstellung mit Bühne (auch schon, während noch geladen wird)
            let visual = match &self.data {
                Some(Data::Image(..)) | Some(Data::Media(..)) => true,
                None => matches!(convert::class_of(&p), Class::Image | Class::Audio | Class::Video),
                _ => false,
            };
            if visual {
                if let Some(o) = self.visual_ui(ui, th, icons, &p, &name) {
                    out = Some(o);
                }
                return;
            }
            ui.horizontal(|ui| {
                let is_dir = crate::fsx::is_dir(&p);
                let (r, _) = ui.allocate_exact_size(vec2(28.0, 28.0), egui::Sense::hover());
                icons.paint(ui.painter(), r, if is_dir { IconKind::Dir } else { IconKind::File }, &name, ext_buf(&name).as_str(), false, || p.clone());
                let w = ui.available_width();
                crate::ui::name_label(ui, egui::RichText::new(&name).size(15.0).strong(), w);
            });
            ui.add_space(4.0);
            egui::Grid::new("pv_info").num_columns(2).spacing([10.0, 3.0]).show(ui, |ui| {
                for (k, v) in &self.info {
                    ui.label(egui::RichText::new(crate::i18n::tr(k)).size(12.0).color(th.sub));
                    ui.add(egui::Label::new(egui::RichText::new(v).size(12.0)).wrap());
                    ui.end_row();
                }
            });
            ui.add_space(8.0);
            let avail = ui.available_size();
            match &self.data {
                None => {
                    ui.spinner();
                }
                Some(Data::Error(e)) => {
                    ui.label(egui::RichText::new(e).color(th.danger));
                }
                Some(Data::Image(..)) | Some(Data::Media(..)) => {}
                Some(Data::Text(..)) => self.text_ui(ui, th, &p),
                Some(Data::Archive(v)) => {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(format!("{} Einträge", v.len())).size(12.5).color(th.sub));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if crate::ui::cmd_btn(ui, th, Some(crate::ui::Ic::Copy), "Liste kopieren", true, false).clicked() {
                                ui.ctx().copy_text(v.iter().map(|e| e.0.as_str()).collect::<Vec<_>>().join("\n"));
                                set_note(&self.note, "Liste kopiert");
                            }
                        });
                    });
                    egui::ScrollArea::vertical().id_salt("pv_arc").auto_shrink([false, false]).show_rows(ui, 20.0, v.len(), |ui, range| {
                        for (n, s, d) in &v[range] {
                            let short = n.trim_end_matches('/').rsplit('/').next().unwrap_or(n);
                            entry_row(ui, th, icons, short, n, *d, (!d).then(|| human(*s)), || PathBuf::new());
                        }
                    });
                }
                Some(Data::Folder { dirs, files, bytes, names }) => {
                    ui.horizontal(|ui| {
                        // schmale Vorschau: nur das Symbol, sonst überdeckt der Knopf den Text
                        let narrow = ui.available_width() < 340.0;
                        ui.label(if crate::i18n::english() { format!("{dirs} folders, {files} files") } else { format!("{dirs} Ordner, {files} Dateien") });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if crate::ui::cmd_btn(ui, th, Some(crate::ui::Ic::Copy), if narrow { "" } else { "Namen kopieren" }, true, false).on_hover_text(crate::i18n::tr("Namen der angezeigten Einträge kopieren")).clicked() {
                                ui.ctx().copy_text(names.iter().map(|n| n.0.as_str()).collect::<Vec<_>>().join("\n"));
                                set_note(&self.note, "Namen kopiert");
                            }
                        });
                    });
                    if *bytes > 0 {
                        ui.label(egui::RichText::new(format!("{}: {}", crate::i18n::pick("Dateien direkt darin", "Files directly inside"), human(*bytes))).size(12.5).color(th.sub));
                    }
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().id_salt("pv_dir").auto_shrink([false, false]).show_rows(ui, 22.0, names.len(), |ui, range| {
                        for (n, d) in &names[range] {
                            entry_row(ui, th, icons, n, n, *d, None, || p.join(n));
                        }
                    });
                }
                Some(Data::Pdf) => {
                    if let Some(v) = &mut self.pdf {
                        v.ui(ui, th, avail);
                        if !v.pages.is_empty() && !self.info.iter().any(|(k, _)| k == crate::i18n::tr("Seiten")) {
                            self.info.insert(1.min(self.info.len()), (crate::i18n::tr("Seiten").into(), v.pages.len().to_string()));
                        }
                    }
                }
                Some(Data::Hex(b)) => {
                    ui.label(egui::RichText::new(crate::i18n::tr("Keine Vorschau verfügbar – die ersten Bytes:")).size(12.5).color(th.sub));
                    let mut s = String::new();
                    for (i, chunk) in b.chunks(8).enumerate() {
                        let hex: Vec<String> = chunk.iter().map(|x| format!("{x:02x}")).collect();
                        let asc: String = chunk.iter().map(|&x| if (32..127).contains(&x) { x as char } else { '.' }).collect();
                        s.push_str(&format!("{:04x}  {:<24} {asc}\n", i * 8, hex.join(" ")));
                    }
                    if crate::ui::cmd_btn(ui, th, Some(crate::ui::Ic::Copy), "Kopieren", true, false).clicked() {
                        ui.ctx().copy_text(s.clone());
                        set_note(&self.note, "Kopiert");
                    }
                    egui::ScrollArea::vertical().id_salt("pv_hex").auto_shrink([false, false]).show(ui, |ui| {
                        ui.label(egui::RichText::new(&s).monospace().size(11.5).color(th.sub));
                    });
                }
            }
        });
        // Vor/Zurück zur nächsten Datei derselben Art (Bild, Audio, Video) – am Rand der Bühne
        if multi.is_none() {
            if let (Some(p), Some(stage)) = (self.target.clone(), self.stage) {
                if let Some(o) = self.nav_ui(ui, th, stage, &p) {
                    out = Some(o);
                }
            }
        }
        self.draw_note(ui, rect, th);
        if let Some(pl) = &mut self.player {
            pl.fullscreen_ui(&ctx, th);
        }
        out
    }

    /// Zwei Pfeilknöpfe links und rechts in der Bühne, senkrecht mittig. Bilder: auch Pfeiltasten links/rechts im großen Preview.
    fn nav_ui(&mut self, ui: &mut egui::Ui, th: &Theme, stage: Rect, p: &Path) -> Option<PreviewOut> {
        let d = if media::TOUCH { 44.0 } else { 34.0 };
        // zu schmal für zwei Knöpfe neben dem Inhalt: keine Knöpfe (Pfeiltasten gehen weiter)
        let show = stage.width() >= d * 4.0 && stage.height() >= d + 8.0;
        let y = stage.center().y;
        let mut go = 0;
        let hover = ui.input(|i| i.pointer.hover_pos());
        for (dir, x) in [(-1, stage.left() + 10.0 + d / 2.0), (1, stage.right() - 10.0 - d / 2.0)] {
            if !show {
                break;
            }
            let r = Rect::from_center_size(pos2(x, y), vec2(d, d));
            // nur in der Nähe des Knopfes sichtbar (ein Streifen am Rand der Bühne, halbe Höhe); weich ein- und ausblenden
            let zone = Rect::from_center_size(r.center(), vec2(d * 2.6, (stage.height() * 0.5).max(d * 2.0))).intersect(stage.expand(10.0));
            let near = media::TOUCH || hover.is_some_and(|h| zone.contains(h));
            let a = ui.ctx().animate_bool_with_time(ui.id().with(("pv_nav_a", dir)), near, 0.14);
            if a <= 0.01 {
                continue;
            }
            let resp = ui.interact(r, ui.id().with(("pv_nav", dir)), egui::Sense::click());
            let hot = resp.hovered();
            let mut painter = ui.painter().clone();
            painter.set_opacity(a);
            let down = resp.is_pointer_button_down_on();
            // Fläche und Rand aus dem Theme, leichter Schatten; außerhalb der Bühne zurückhaltend
            let fade = if hot || near || media::TOUCH { 1.0 } else { 0.55 };
            let rad = crate::ui::rad(10.0);
            painter.add(egui::epaint::Shadow { offset: vec2(0.0, 2.0), blur: 8.0, spread: 0.0, color: Color32::from_black_alpha(if th.dark { 110 } else { 45 }).gamma_multiply(fade) }.as_shape(r, rad));
            painter.rect_filled(r, rad, th.panel);
            if hot || down {
                painter.rect_filled(r, rad, if down { th.press } else { th.hover });
            }
            painter.rect_stroke(r, rad, Stroke::new(1.0, if hot { th.accent } else { th.line.gamma_multiply(fade) }));
            // schlanker Winkel in Textfarbe (beim Zeigen in Akzentfarbe)
            let (c, k) = (r.center(), d * 0.14);
            let sx = if dir < 0 { 1.0 } else { -1.0 };
            let st = Stroke::new(1.8, if hot { th.accent } else { th.text.gamma_multiply(fade) });
            painter.line_segment([c + vec2(sx * k * 0.6, -k * 1.2), c + vec2(-sx * k * 0.6, 0.0)], st);
            painter.line_segment([c + vec2(-sx * k * 0.6, 0.0), c + vec2(sx * k * 0.6, k * 1.2)], st);

            let tip = if dir < 0 { crate::i18n::tr("Vorherige Datei") } else { crate::i18n::tr("Nächste Datei") };
            if resp.on_hover_text(tip).clicked() {
                go = dir;
            }
        }
        // Pfeiltasten nur bei Bildern im großen Preview (bei Audio/Video spulen sie)
        if go == 0 && self.big && matches!(self.data, Some(Data::Image(..))) && ui.ctx().memory(|m| m.focused().is_none()) {
            ui.input(|i| {
                if i.key_pressed(egui::Key::ArrowLeft) {
                    go = -1;
                } else if i.key_pressed(egui::Key::ArrowRight) {
                    go = 1;
                }
            });
        }
        if go != 0 {
            return sibling(p, go).map(PreviewOut::Goto);
        }
        None
    }

    /// Ergebnis der Texterkennung abholen; die Erkennung selbst startet erst nach kurzer Anzeigezeit.
    fn poll_ocr(&mut self, ui: &egui::Ui) {
        if let (Some(due), Some(Data::Image(img, _))) = (self.ocr_due, &self.data) {
            let now = std::time::Instant::now();
            if now >= due {
                self.ocr = Some(Ocr::start(img.clone(), ui.ctx()));
                self.ocr_due = None;
            } else {
                ui.ctx().request_repaint_after(due - now);
            }
        }
        if let Some(o) = &mut self.ocr {
            if let Some(r) = o.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
                o.rx = None;
                match r {
                    Ok(w) => o.words = w,
                    Err(e) => o.err = Some(e),
                }
                // nur für Bildschirmfotos: FOLDEX_SHOT_SELECT=1 markiert und kopiert den erkannten Text
                if std::env::var_os("FOLDEX_SHOT").is_some() && std::env::var_os("FOLDEX_SHOT_SELECT").is_some() {
                    o.sel = crate::ocr::Selection::all(o.words.len());
                    ui.ctx().copy_text(crate::ocr::all_text(&o.words));
                }
            }
        }
    }

    /// Kennzeile: Typ · Maße · Dauer · Größe
    fn facts(&self, p: &Path) -> String {
        let get = |k: &str| self.info.iter().find(|(a, _)| a == k || a == crate::i18n::tr(k)).map(|(_, v)| v.clone());
        let ext = convert::ext_of(p).to_uppercase();
        let dims = get("Abmessungen").or_else(|| get("Auflösung")).map(|d| d.trim_end_matches(" px").to_string());
        [Some(ext).filter(|e| !e.is_empty()), dims, get("Dauer"), get("Größe")].into_iter().flatten().collect::<Vec<_>>().join("  ·  ")
    }

    /// Player bereitstellen (angehalten), sobald die Kenndaten da sind. Err = nicht abspielbar (Grund).
    fn ensure_player(&mut self, ui: &egui::Ui, p: &Path, info: &media::Info) -> Result<(), String> {
        if self.player.is_some() || self.pip_out {
            return Ok(());
        }
        media::playable(p, info)?;
        let mut pl = Player::new(p.to_path_buf(), info.clone(), ui.ctx(), self.volume);
        pl.poster = self.tex.clone().filter(|_| info.has_video);
        // nur für Bildschirmfotos (FOLDEX_SHOT): FOLDEX_SHOT_PLAYER="<Sekunden>[,menu]"
        if let Some(v) = std::env::var("FOLDEX_SHOT_PLAYER").ok().filter(|_| std::env::var("FOLDEX_SHOT").is_ok()) {
            pl.dev_shot(&v);
        }
        self.player = Some(pl);
        Ok(())
    }

    /// Bild, Video, Audio: oben die Bühne mit dem Inhalt, darunter Name, Kennzeile, Steuerung und Details.
    /// Im großen Preview: Kopfzeile mit den Aktionen, die Bühne füllt den Rest, Details auf Wunsch rechts.
    fn visual_ui(&mut self, ui: &mut egui::Ui, th: &Theme, icons: &mut Icons, p: &Path, name: &str) -> Option<PreviewOut> {
        self.poll_ocr(ui);
        let info = match &self.data {
            Some(Data::Media(i, _)) => Some(i.clone()),
            _ => None,
        };
        let kind = match (&self.data, &info) {
            (Some(Data::Image(..)), _) => Kind::Image,
            (_, Some(i)) if i.has_video => Kind::Video,
            (_, Some(_)) => Kind::Audio,
            _ => match convert::class_of(p) {
                Class::Video => Kind::Video,
                Class::Audio => Kind::Audio,
                _ => Kind::Image,
            },
        };
        let (title, byline) = match &info {
            Some(i) if kind == Kind::Audio => (
                i.title.clone().unwrap_or_else(|| Path::new(name).file_stem().map_or_else(|| name.to_string(), |s| s.to_string_lossy().into_owned())),
                [i.artist.clone(), i.album.clone()].into_iter().flatten().collect::<Vec<_>>().join("  ·  "),
            ),
            _ => (name.to_string(), String::new()),
        };
        let why = info.as_ref().and_then(|i| self.ensure_player(ui, p, i).err());
        let v = Vis { kind, facts: self.facts(p), title, byline, why };
        let mut out = if self.big { self.visual_big(ui, th, icons, p, name, &v) } else { self.visual_side(ui, th, icons, p, &v) };
        if let Some(pl) = &mut self.player {
            if std::mem::take(&mut pl.pip_request) {
                out = Some(PreviewOut::Pip);
            }
        }
        out
    }

    /// Schmale Vorschau neben der Liste
    fn visual_side(&mut self, ui: &mut egui::Ui, th: &Theme, icons: &mut Icons, p: &Path, v: &Vis) -> Option<PreviewOut> {
        let mut out = None;
        let w = ui.available_width();
        let full_h = ui.available_height();
        let top = ui.cursor().min;
        match v.kind {
            Kind::Image => {
                let a = self.aspect_hint(icons, p, 4.0 / 3.0);
                let h = (w / a).min(full_h * 0.62).max(90.0);
                let (stage, _) = ui.allocate_exact_size(vec2(w, h), egui::Sense::hover());
                self.stage = Some(stage);
                self.image_view(ui, th, icons, p, stage, None);
            }
            Kind::Video => {
                let a = self.player.as_ref().map_or_else(|| self.aspect_hint(icons, p, 16.0 / 9.0), Player::aspect);
                let h = (w / a).min(full_h * 0.55).max(90.0);
                let (stage, _) = ui.allocate_exact_size(vec2(w, h), egui::Sense::hover());
                self.stage = Some(stage);
                if let Some(o) = self.video_stage(ui, th, icons, p, stage) {
                    out = Some(o);
                }
                if self.player.is_some() {
                    ui.add_space(8.0);
                    let (cr, _) = ui.allocate_exact_size(vec2(w, BAR), egui::Sense::hover());
                    self.controls_bar(ui, th, cr);
                }
            }
            Kind::Audio => {
                let side = (w * 0.62).clamp(96.0, 240.0).min((full_h * 0.38).max(96.0));
                let (stage, _) = ui.allocate_exact_size(vec2(w, side + 8.0), egui::Sense::hover());
                self.stage = Some(stage);
                self.cover_art(ui, th, Rect::from_center_size(stage.center() - vec2(0.0, 4.0), vec2(side, side)));
            }
        }
        ui.add_space(12.0);
        let w = ui.available_width();
        crate::ui::name_label(ui, egui::RichText::new(&v.title).size(16.0).strong().color(th.text), w);
        if !v.byline.is_empty() {
            ui.add(egui::Label::new(egui::RichText::new(&v.byline).size(12.5).color(th.text.gamma_multiply(0.75))).wrap());
        }
        if !v.facts.is_empty() {
            ui.add_space(1.0);
            ui.add(egui::Label::new(egui::RichText::new(&v.facts).size(12.0).color(th.sub)).wrap());
        }
        if v.kind == Kind::Audio && self.player.is_some() {
            ui.add_space(12.0);
            let (wr, _) = ui.allocate_exact_size(vec2(w, 60.0), egui::Sense::hover());
            self.wave_ui(ui, th, wr);
            ui.add_space(8.0);
            let (cr, _) = ui.allocate_exact_size(vec2(w, BAR), egui::Sense::hover());
            self.controls_bar(ui, th, cr);
        }
        if self.player.is_some() {
            self.player_keys(ui, Rect::from_min_max(top, pos2(top.x + w, ui.cursor().min.y)));
        }
        if let Some(why) = &v.why {
            ui.add_space(10.0);
            if let Some(o) = why_ui(ui, th, why) {
                out = Some(o);
            }
        }
        if v.kind == Kind::Image && self.tex.is_some() {
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| self.image_actions(ui, th, p, false));
        }
        ui.add_space(14.0);
        self.details_ui(ui, th);
        out
    }

    /// Großes Preview (eigener Tab)
    fn visual_big(&mut self, ui: &mut egui::Ui, th: &Theme, icons: &mut Icons, p: &Path, name: &str, v: &Vis) -> Option<PreviewOut> {
        let mut out = None;
        let mut zoom_req: Option<f32> = None;
        let mut edit = false;
        let w = ui.available_width();
        // schmal (Handy): Knöpfe nur als Symbol, kein Zoom-Feld (Zwei-Finger-Zoom), Details als Blatt von unten
        let narrow = w < 560.0;
        // Kopfzeile: Symbol, Name und Kennzeile links, Aktionen rechts
        let (hr, _) = ui.allocate_exact_size(vec2(w, 42.0), egui::Sense::hover());
        let mut right = ui.new_child(egui::UiBuilder::new().max_rect(hr).layout(egui::Layout::right_to_left(egui::Align::Center)));
        right.spacing_mut().item_spacing.x = 6.0;
        if crate::ui::tool_btn(&mut right, th, crate::ui::Ic::Info, crate::i18n::tr("Details"), true, self.show_details).clicked() {
            self.show_details = !self.show_details;
        }
        if crate::ui::tool_btn(&mut right, th, crate::ui::Ic::Share, crate::i18n::tr("Teilen"), true, false).clicked() {
            out = Some(PreviewOut::Share(p.to_path_buf()));
        }
        match v.kind {
            Kind::Image => {
                if std::mem::take(&mut self.want_editor) {
                    self.open_image_editor(p);
                }
                if self.tex.is_some() {
                    if crate::ui::cmd_btn(&mut right, th, Some(crate::ui::Ic::Pencil), if narrow { "" } else { "Bearbeiten" }, true, false).on_hover_text(crate::i18n::tr("Bildeditor: Werkzeuge, Anpassungen, Filter")).clicked() {
                        self.open_image_editor(p);
                    }
                    self.image_actions(&mut right, th, p, narrow);
                    if !narrow {
                        right.add_space(4.0);
                        zoom_req = self.zoom_group(&mut right, th);
                    }
                }
            }
            _ => {
                if self.player.is_some() {
                    let tip = if v.kind == Kind::Video { "Videoeditor: zuschneiden, ausschneiden, Ton, Tempo, Drehen, Auflösung, Format" } else { "Audioeditor: schneiden, ein-/ausblenden, Lautstärke, Normalisieren, Format" };
                    edit = crate::ui::cmd_btn(&mut right, th, Some(crate::ui::Ic::Pencil), if narrow { "" } else { "Bearbeiten" }, true, false).on_hover_text(crate::i18n::tr(tip)).clicked();
                }
            }
        }
        let used = right.min_rect();
        let text_right = if used.width() > 1.0 { used.left() - 14.0 } else { hr.right() };
        let ir = Rect::from_center_size(pos2(hr.left() + 13.0, hr.center().y), vec2(26.0, 26.0));
        icons.paint(ui.painter(), ir, IconKind::File, name, ext_buf(name).as_str(), false, || p.to_path_buf());
        let tr_ = Rect::from_min_max(pos2(ir.right() + 10.0, hr.top()), pos2(text_right.max(ir.right() + 40.0), hr.bottom()));
        let mut tu = ui.new_child(egui::UiBuilder::new().max_rect(tr_).layout(egui::Layout::top_down(egui::Align::Min)));
        tu.spacing_mut().item_spacing.y = 1.0;
        tu.add_space(2.0);
        tu.add(egui::Label::new(egui::RichText::new(name).size(15.0).strong().color(th.text)).truncate());
        if !v.facts.is_empty() {
            tu.add(egui::Label::new(egui::RichText::new(&v.facts).size(12.0).color(th.sub)).truncate());
        }
        ui.add_space(10.0);
        let body = ui.available_rect_before_wrap();
        ui.allocate_rect(body, egui::Sense::hover());
        let (content, side) = if self.show_details && body.width() > 560.0 {
            let sw = 270.0;
            (Rect::from_min_max(body.min, pos2(body.right() - sw - 12.0, body.bottom())), Some(Rect::from_min_max(pos2(body.right() - sw, body.top()), body.max)))
        } else {
            (body, None)
        };
        if let Some(sr) = side {
            ui.painter().rect_filled(sr, crate::ui::rad(10.0), th.field);
            let mut su = ui.new_child(egui::UiBuilder::new().max_rect(sr.shrink(14.0)).layout(egui::Layout::top_down(egui::Align::Min)));
            su.set_clip_rect(sr.intersect(ui.clip_rect()));
            self.details_list(&mut su, th);
        }
        match v.kind {
            Kind::Image => {
                self.stage = Some(content);
                self.image_view(ui, th, icons, p, content, zoom_req);
            }
            Kind::Video => {
                let stage = Rect::from_min_max(content.min, pos2(content.right(), (content.bottom() - BAR - 10.0).max(content.top() + 40.0)));
                self.stage = Some(stage);
                if let Some(o) = self.video_stage(ui, th, icons, p, stage) {
                    out = Some(o);
                }
                if self.player.is_some() {
                    self.controls_bar(ui, th, Rect::from_min_max(pos2(content.left(), stage.bottom() + 10.0), pos2(content.right(), stage.bottom() + 10.0 + BAR)));
                    self.player_keys(ui, content);
                }
            }
            Kind::Audio => {
                // Spalte in der Mitte: Cover, Titel, Wellenform, Steuerleiste
                self.stage = Some(content);
                let col_w = (content.width() - 120.0).clamp(120.0, 640.0);
                let mut cover = (content.height() - 250.0).clamp(0.0, 300.0);
                if cover < 90.0 {
                    cover = 0.0;
                }
                let total = cover + if cover > 0.0 { 22.0 } else { 0.0 } + 46.0 + 16.0 + 84.0 + 10.0 + BAR;
                let cx = content.center().x;
                let y0 = (content.center().y - total / 2.0).max(content.top());
                let mut y = y0;
                if cover > 0.0 {
                    self.cover_art(ui, th, Rect::from_center_size(pos2(cx, y + cover / 2.0), vec2(cover, cover)));
                    y += cover + 22.0;
                }
                let mut tu = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(pos2(cx - col_w / 2.0, y), vec2(col_w, 46.0))).layout(egui::Layout::top_down(egui::Align::Center)));
                tu.spacing_mut().item_spacing.y = 2.0;
                tu.add(egui::Label::new(egui::RichText::new(&v.title).size(18.0).strong().color(th.text)).truncate());
                if !v.byline.is_empty() {
                    tu.add(egui::Label::new(egui::RichText::new(&v.byline).size(13.0).color(th.sub)).truncate());
                }
                y += 46.0 + 16.0;
                if self.player.is_some() {
                    self.wave_ui(ui, th, Rect::from_min_size(pos2(cx - col_w / 2.0, y), vec2(col_w, 84.0)));
                    y += 84.0 + 10.0;
                    self.controls_bar(ui, th, Rect::from_min_size(pos2(cx - col_w / 2.0, y), vec2(col_w, BAR)));
                    self.player_keys(ui, Rect::from_min_max(pos2(cx - col_w / 2.0, y0), pos2(cx + col_w / 2.0, y + BAR)));
                } else if let Some(why) = &v.why {
                    let mut wu = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(pos2(cx - col_w / 2.0, y), vec2(col_w, 80.0))).layout(egui::Layout::top_down(egui::Align::Center)));
                    if let Some(o) = why_ui(&mut wu, th, why) {
                        out = Some(o);
                    }
                }
            }
        }
        if v.kind == Kind::Video && self.player.is_none() {
            if let (Some(why), Some(stage)) = (&v.why, self.stage) {
                let mut wu = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(pos2(stage.left(), stage.bottom() + 10.0), vec2(stage.width(), 70.0))).layout(egui::Layout::top_down(egui::Align::Min)));
                if let Some(o) = why_ui(&mut wu, th, why) {
                    out = Some(o);
                }
            }
        }
        // Details auf schmalen Bildschirmen: Blatt von unten über dem Inhalt (mit eigenem Schließen-Knopf)
        if self.show_details && side.is_none() {
            // so hoch wie der Inhalt (Kopfzeile + Zeilen), höchstens 60 % der Fläche
            let row = if media::TOUCH { 34.0 } else { 26.0 };
            let want = 24.0 + 34.0 + 6.0 + self.info.len().max(1) as f32 * row + 8.0;
            let h = want.min(body.height() * 0.6).max(160.0).min(body.height());
            let sr = Rect::from_min_max(pos2(body.left(), body.bottom() - h), body.max);
            // fängt Klicks und Wischen ab, damit darunter nichts reagiert
            ui.interact(sr, ui.id().with("pv_det_sheet"), egui::Sense::click_and_drag());
            ui.painter().rect(sr, crate::ui::rad(14.0), th.panel, Stroke::new(1.0, th.line));
            let mut su = ui.new_child(egui::UiBuilder::new().max_rect(sr.shrink(12.0)).layout(egui::Layout::top_down(egui::Align::Min)));
            su.set_clip_rect(sr.intersect(ui.clip_rect()));
            let mut close = false;
            su.horizontal(|ui| {
                ui.label(egui::RichText::new(crate::i18n::tr("Details")).size(15.0).strong().color(th.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| close = crate::ui::close_btn(ui, th).clicked());
            });
            su.add_space(6.0);
            egui::ScrollArea::vertical().id_salt("pv_det_sc").auto_shrink([false, false]).show(&mut su, |ui| self.details_rows(ui, th));
            if close {
                self.show_details = false;
            }
        }
        // Audio- bzw. Videoeditor (Knopf oben in der Kopfzeile)
        if edit {
            if let (Some(pl), Some(Data::Media(info, _))) = (&mut self.player, &self.data) {
                pl.pause();
                let vol = pl.volume;
                if pl.has_video() {
                    match crate::videoedit::VideoEditor::open(p, info, ui.ctx(), vol, self.tex.clone()) {
                        Ok(e) => self.vid_edit = Some(e),
                        Err(e) => set_note(&self.note, &e),
                    }
                } else {
                    match crate::audioedit::AudioEditor::open(p, info, ui.ctx(), vol) {
                        Ok(e) => self.aud_edit = Some(e),
                        Err(e) => set_note(&self.note, &e),
                    }
                }
            }
        }
        out
    }

    fn open_image_editor(&mut self, p: &Path) {
        match crate::imgedit::ImageEditor::open(p) {
            Ok(e) => self.img_edit = Some(e),
            Err(e) => set_note(&self.note, &e),
        }
    }

    /// Bild kopieren, erkannten Text kopieren
    fn image_actions(&mut self, ui: &mut egui::Ui, th: &Theme, p: &Path, compact: bool) {
        let words_n = self.ocr.as_ref().map_or(0, |o| o.words.len());
        if crate::ui::cmd_btn(ui, th, Some(crate::ui::Ic::Copy), if compact { "" } else { "Bild kopieren" }, true, false).on_hover_text(crate::i18n::tr("Bild in die Zwischenablage")).clicked() {
            set_note(&self.note, "Bild wird kopiert …");
            copy_image_bg(p.to_path_buf(), self.note.clone(), ui.ctx().clone());
        }
        if words_n > 0 && crate::ui::cmd_btn(ui, th, Some(crate::ui::Ic::Docs), if compact { "" } else { "Text kopieren" }, true, false).on_hover_text(crate::i18n::tr("Gesamten erkannten Text kopieren")).clicked() {
            if let Some(o) = &self.ocr {
                ui.ctx().copy_text(crate::ocr::all_text(&o.words));
                set_note(&self.note, "Text kopiert");
            }
        }
    }

    /// Zoom als eine Gruppe: − | 100 % | + | Einpassen. Rückgabe: Faktor, 0 = einpassen.
    fn zoom_group(&self, ui: &mut egui::Ui, th: &Theme) -> Option<f32> {
        let mut req = None;
        egui::Frame::none().fill(th.field).stroke(Stroke::new(1.0, th.line)).rounding(crate::ui::rad(8.0)).inner_margin(Margin::symmetric(3.0, 2.0)).show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let btn = |ui: &mut egui::Ui, s: &str, on: bool, tip: &str| {
                ui.add_enabled(on, egui::Button::new(egui::RichText::new(s).size(13.0).color(th.text)).frame(false).min_size(vec2(28.0, 24.0))).on_hover_text(crate::i18n::tr(tip)).clicked()
            };
            let zoomed = self.img_zoom.is_some();
            if btn(ui, crate::i18n::tr("Einpassen"), zoomed, "Ganzes Bild zeigen (Doppelklick ins Bild)") {
                req = Some(0.0);
            }
            let (sep, _) = ui.allocate_exact_size(vec2(9.0, 18.0), egui::Sense::hover());
            ui.painter().line_segment([sep.center_top(), sep.center_bottom()], Stroke::new(1.0, th.line));
            if btn(ui, "+", true, "Vergrößern (Mausrad)") {
                req = Some(1.25);
            }
            let pct = format!("{:.0} %", self.fit_k * 100.0);
            let (lr, _) = ui.allocate_exact_size(vec2(52.0, 24.0), egui::Sense::hover());
            ui.painter().text(lr.center(), egui::Align2::CENTER_CENTER, pct, FontId::proportional(12.0), th.sub);
            if btn(ui, "−", zoomed, "Verkleinern (Mausrad)") {
                req = Some(0.8);
            }
        });
        req
    }

    /// Seitenverhältnis für die Bühne, bevor das Bild da ist: geladenes Bild, Miniatur aus der Liste, sonst `def`
    fn aspect_hint(&self, icons: &Icons, p: &Path, def: f32) -> f32 {
        let s = self.tex.as_ref().map(TextureHandle::size_vec2).or_else(|| icons.thumb_of(p).map(|t| t.size_vec2()));
        s.filter(|s| s.x > 0.0 && s.y > 0.0).map_or(def, |s| s.x / s.y).clamp(0.3, 4.0)
    }

    /// Bild in `view` zeichnen: eingepasst; im großen Preview mit Zoom (Mausrad, Knöpfe, Doppelklick) und
    /// Verschieben. Solange es lädt: die Miniatur aus der Dateiliste (falls vorhanden) mit kleinem Ladekreis.
    fn image_view(&mut self, ui: &mut egui::Ui, th: &Theme, icons: &Icons, p: &Path, view: Rect, zoom_req: Option<f32>) {
        let Some(t) = self.tex.clone() else {
            match icons.thumb_of(p) {
                Some(th_tex) => {
                    let s = th_tex.size_vec2().max(vec2(1.0, 1.0));
                    let r = Rect::from_center_size(view.center(), s * (view.width() / s.x).min(view.height() / s.y));
                    egui::Image::from_texture((th_tex.id(), r.size())).rounding(crate::ui::rad(8.0)).tint(Color32::from_gray(210)).paint_at(ui, r);
                    let c = pos2(r.right() - 16.0, r.bottom() - 16.0);
                    ui.painter().circle_filled(c, 12.0, Color32::from_black_alpha(130));
                    ui.put(Rect::from_center_size(c, vec2(14.0, 14.0)), egui::Spinner::new().color(Color32::WHITE));
                }
                None => {
                    ui.painter().rect_filled(view, crate::ui::rad(10.0), th.field);
                    ui.put(Rect::from_center_size(view.center(), vec2(22.0, 22.0)), egui::Spinner::new().color(th.sub));
                }
            }
            return;
        };
        let s = t.size_vec2().max(vec2(1.0, 1.0));
        let fit = (view.width() / s.x).min(view.height() / s.y).max(0.0);
        let k = if self.big { self.img_zoom.unwrap_or(fit) } else { fit };
        // Zoomanzeige bezieht sich aufs Original (die Vorschau ist evtl. verkleinert geladen)
        self.fit_k = k * s.x / self.orig_w.max(1.0);
        let size = s * k;
        // Verschiebung so begrenzen, dass kein leerer Rand ins Bild wandert
        let clamp = |pan: Vec2, size: Vec2| {
            let lim = ((size - view.size()) / 2.0).max(Vec2::ZERO);
            vec2(pan.x.clamp(-lim.x, lim.x), pan.y.clamp(-lim.y, lim.y))
        };
        let pan = if self.big { clamp(self.img_pan, size) } else { Vec2::ZERO };
        let r = ui.painter().round_rect_to_pixels(Rect::from_center_size(view.center() + pan, size));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
        child.set_clip_rect(view.intersect(ui.clip_rect()));
        let zoomed = self.img_zoom.is_some() && self.big;
        if self.alpha {
            checker(&child, r, th);
        }
        // abgerundete Ecken, solange das ganze Bild zu sehen ist (kleine Pixelbilder bleiben eckig und scharf)
        let round = if zoomed || self.alpha || s.x.max(s.y) <= 256.0 { 0.0 } else { crate::ui::rad(8.0) };
        egui::Image::from_texture((t.id(), size)).rounding(round).paint_at(&child, r);
        if let Some(o) = self.ocr.as_mut() {
            if let Some(m) = crate::ocr::text_layer(&mut child, th, ui.id().with("pv_ocr"), r, &o.words, &mut o.sel) {
                set_note(&self.note, &m);
            }
        }
        if !self.big {
            return;
        }
        // großes Preview: Mausrad rein/raus am Zeiger, vergrößert mit der Maus ziehen
        let drag = ui.interact(view, ui.id().with("pv_img_pan"), if zoomed { egui::Sense::click_and_drag() } else { egui::Sense::hover() });
        if zoomed {
            if drag.dragged() {
                self.img_pan = clamp(pan + drag.drag_delta(), size);
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            } else if drag.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
        }
        let hover = ui.input(|i| i.pointer.hover_pos()).filter(|h| view.contains(*h));
        let mut f = 1.0;
        if hover.is_some() {
            let wheel = ui.input(|i| i.raw_scroll_delta.y);
            f = ui.input(|i| i.zoom_delta()) * if wheel > 0.0 { 1.2 } else if wheel < 0.0 { 1.0 / 1.2 } else { 1.0 };
        }
        let dbl = hover.is_some() && ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary));
        let at = hover.unwrap_or(view.center());
        let new_k = match zoom_req {
            Some(z) if z == 0.0 => Some(fit),
            Some(z) => Some(k * z),
            None if dbl => Some(if zoomed { fit } else { 1.0f32.max(fit * 2.0) }),
            None if (f - 1.0).abs() > 1e-3 => Some(k * f),
            None => None,
        };
        if let Some(nk) = new_k {
            let nk = nk.min(16.0);
            if nk <= fit + 1e-4 {
                self.img_zoom = None;
                self.img_pan = Vec2::ZERO;
            } else {
                // Punkt unter dem Zeiger bleibt stehen
                let u = (at - r.min) / k;
                let nsize = s * nk;
                let center = at - u * nk + nsize / 2.0;
                self.img_pan = clamp(center - view.center(), nsize);
                self.img_zoom = Some(nk);
            }
            ui.ctx().request_repaint();
        }
    }

    /// Video (bzw. Standbild, Bild-in-Bild-Hinweis, Ladeanzeige) in `r`
    fn video_stage(&mut self, ui: &mut egui::Ui, th: &Theme, icons: &Icons, p: &Path, r: Rect) -> Option<PreviewOut> {
        let rad = crate::ui::rad(10.0);
        let poster = |ui: &egui::Ui, t: &TextureHandle, tint: Color32| {
            let s = t.size_vec2().max(vec2(1.0, 1.0));
            let ir = Rect::from_center_size(r.center(), s * (r.width() / s.x).min(r.height() / s.y));
            egui::Image::from_texture((t.id(), ir.size())).rounding(rad).tint(tint).paint_at(ui, ir);
        };
        if self.pip_out && self.player.is_none() {
            // läuft im Bild-in-Bild-Fenster: Standbild abgedunkelt, Klick holt es zurück
            let resp = ui.interact(r, ui.id().with("pv_pipback"), egui::Sense::click());
            ui.painter().rect_filled(r, rad, Color32::BLACK);
            if let Some(t) = &self.tex {
                poster(ui, t, Color32::from_gray(70));
            }
            ui.painter().text(r.center() - vec2(0.0, 9.0), egui::Align2::CENTER_CENTER, crate::i18n::tr("Läuft im Bild-in-Bild-Fenster"), FontId::proportional(13.5), Color32::from_gray(235));
            ui.painter().text(r.center() + vec2(0.0, 11.0), egui::Align2::CENTER_CENTER, crate::i18n::tr("Klicken, um hier weiterzuspielen"), FontId::proportional(12.0), Color32::from_gray(170));
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                return Some(PreviewOut::PipBack);
            }
            return None;
        }
        match &mut self.player {
            Some(pl) if pl.fullscreen => {
                ui.painter().rect_filled(r, rad, Color32::BLACK);
                ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, crate::i18n::tr("Wiedergabe im Vollbild – Esc beendet"), FontId::proportional(13.0), Color32::from_gray(200));
            }
            Some(pl) => {
                pl.video(ui, r);
                // angehalten: ruhiger Abspielknopf in der Mitte (Klick ins Bild spielt ab)
                if pl.is_paused() && pl.err.is_none() && r.height() >= 90.0 {
                    let c = r.center();
                    let hot = ui.rect_contains_pointer(r);
                    let p = ui.painter();
                    p.circle_filled(c, 28.0, Color32::from_black_alpha(if hot { 170 } else { 130 }));
                    p.circle_stroke(c, 28.0, Stroke::new(1.0, Color32::from_white_alpha(50)));
                    let k = 10.0;
                    p.add(egui::Shape::convex_polygon(vec![c + vec2(-k * 0.7, -k), c + vec2(k * 1.0, 0.0), c + vec2(-k * 0.7, k)], Color32::WHITE, Stroke::NONE));
                }
            }
            None => {
                ui.painter().rect_filled(r, rad, Color32::BLACK);
                match self.tex.clone().or_else(|| icons.thumb_of(p)) {
                    Some(t) => poster(ui, &t, Color32::WHITE),
                    None if self.data.is_none() => {
                        ui.put(Rect::from_center_size(r.center(), vec2(22.0, 22.0)), egui::Spinner::new().color(Color32::from_gray(200)));
                    }
                    None => {}
                }
            }
        }
        None
    }

    /// Cover im Quadrat `r` (mittig beschnitten) mit weichem Schatten; ohne Cover ein ruhiges Motiv mit Note.
    fn cover_art(&self, ui: &egui::Ui, th: &Theme, r: Rect) {
        let rad = crate::ui::rad(12.0);
        let p = ui.painter();
        p.add(egui::epaint::Shadow { offset: vec2(0.0, 10.0), blur: 28.0, spread: 0.0, color: Color32::from_black_alpha(if th.dark { 120 } else { 40 }) }.as_shape(r, rad));
        match &self.tex {
            Some(t) => {
                let s = t.size_vec2().max(vec2(1.0, 1.0));
                let a = s.x / s.y;
                let uv = if a > 1.0 {
                    let d = (1.0 - 1.0 / a) / 2.0;
                    Rect::from_min_max(pos2(d, 0.0), pos2(1.0 - d, 1.0))
                } else {
                    let d = (1.0 - a) / 2.0;
                    Rect::from_min_max(pos2(0.0, d), pos2(1.0, 1.0 - d))
                };
                egui::Image::from_texture((t.id(), r.size())).uv(uv).rounding(rad).paint_at(ui, r);
            }
            None => audio_art(p, th, r, rad),
        }
    }

    fn wave_ui(&mut self, ui: &mut egui::Ui, th: &Theme, r: Rect) {
        match (&mut self.player, &self.wave) {
            (Some(pl), Some(wv)) => pl.waveform(ui, th, r, wv),
            _ => {
                ui.painter().rect_filled(r, crate::ui::rad(10.0), th.field);
            }
        }
    }

    fn controls_bar(&mut self, ui: &mut egui::Ui, th: &Theme, r: Rect) {
        if let Some(pl) = &mut self.player {
            ui.painter().rect_filled(r, crate::ui::rad(10.0), th.field);
            pl.controls(ui, th, r.shrink2(vec2(6.0, 2.0)), false);
        }
    }

    /// Maus über dem Player → Tasten (Leertaste, Pfeile) gehören ihm
    fn player_keys(&mut self, ui: &egui::Ui, area: Rect) {
        self.hot = ui.rect_contains_pointer(area);
        if let Some(pl) = &mut self.player {
            if self.hot && !pl.fullscreen {
                pl.keys(ui);
            }
        }
    }

    /// Details als ruhige Liste unter einer feinen Linie (schmale Vorschau)
    fn details_ui(&self, ui: &mut egui::Ui, th: &Theme) {
        if self.info.is_empty() {
            return;
        }
        let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), egui::Sense::hover());
        ui.painter().rect_filled(line, 0.0, th.line);
        ui.add_space(12.0);
        egui::ScrollArea::vertical().id_salt("pv_details").auto_shrink([false, true]).show(ui, |ui| self.details_list(ui, th));
    }

    fn details_list(&self, ui: &mut egui::Ui, th: &Theme) {
        ui.label(egui::RichText::new(crate::i18n::tr("Details")).size(12.5).strong().color(th.text));
        ui.add_space(6.0);
        self.details_rows(ui, th);
    }

    /// Zeilen „Schlüssel – Wert“: Schlüsselspalte so breit wie der längste Schlüssel (höchstens 40 %),
    /// Werte umbrechen an Wortgrenzen, nie Buchstabe für Buchstabe
    fn details_rows(&self, ui: &mut egui::Ui, th: &Theme) {
        let w = ui.available_width().max(120.0);
        let fs = if media::TOUCH { 13.5 } else { 12.0 };
        let font = egui::FontId::proportional(fs);
        let key_w = ui.fonts(|f| self.info.iter().map(|(k, _)| f.layout_no_wrap(crate::i18n::tr(k).to_string(), font.clone(), th.sub).size().x).fold(0.0, f32::max)).min(w * 0.4).max(56.0);
        let gap = 14.0;
        let val_w = (w - key_w - gap).max(60.0);
        let pad = if media::TOUCH { 8.0 } else { 5.0 };
        for (i, (k, v)) in self.info.iter().enumerate() {
            let kg = ui.fonts(|f| {
                let mut job = egui::text::LayoutJob::simple_singleline(crate::i18n::tr(k).to_string(), font.clone(), th.sub);
                job.wrap = egui::text::TextWrapping::truncate_at_width(key_w);
                f.layout_job(job)
            });
            let vg = ui.fonts(|f| {
                let mut job = egui::text::LayoutJob::simple(v.clone(), font.clone(), th.text, val_w);
                job.wrap.max_rows = 4;
                job.wrap.break_anywhere = false;
                f.layout_job(job)
            });
            let h = kg.size().y.max(vg.size().y) + pad * 2.0;
            let (r, resp) = ui.allocate_exact_size(vec2(w, h), egui::Sense::click());
            if i > 0 {
                ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, th.line.gamma_multiply(0.6)));
            }
            ui.painter().galley(pos2(r.left(), r.top() + pad), kg, th.sub);
            ui.painter().galley(pos2(r.left() + key_w + gap, r.top() + pad), vg, th.text);
            // Wert kopieren: lange Werte (Pfade) sind gekürzt, der Tooltip zeigt sie ganz
            let resp = resp.on_hover_text(v.as_str());
            if resp.secondary_clicked() || resp.long_touched() {
                ui.ctx().copy_text(v.clone());
            }
        }
    }
}

/// Höhe der Steuerleiste des Players; auf dem Telefon höher (Fingerbedienung)
const BAR: f32 = if media::TOUCH { 52.0 } else { 38.0 };

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Image,
    Video,
    Audio,
}

/// Was die Bild-/Medienansicht zeigt
struct Vis {
    kind: Kind,
    /// Kennzeile: Typ · Maße · Dauer · Größe
    facts: String,
    title: String,
    /// Audio: Interpret · Album
    byline: String,
    /// nicht abspielbar: Grund
    why: Option<String>,
}

/// Motiv für Audio ohne Cover: getönte Kachel mit Schallplatte (Rillen, Etikett in Akzentfarbe) und
/// einer Pegelleiste darunter – erkennbar als Musik, ohne nach Clipart auszusehen.
fn audio_art(p: &egui::Painter, th: &Theme, r: Rect, rad: f32) {
    let base = lerp_color(th.field, th.accent, if th.dark { 0.16 } else { 0.10 });
    p.rect_filled(r, rad, base);
    p.rect_stroke(r, rad, Stroke::new(1.0, th.accent.gamma_multiply(0.22)));
    let s = r.width();
    let c = r.center() - vec2(0.0, s * 0.07);
    let disc = s * 0.30;
    let vinyl = if th.dark { Color32::from_gray(18) } else { Color32::from_gray(34) };
    p.circle_filled(c + vec2(0.0, s * 0.012), disc, Color32::from_black_alpha(60));
    p.circle_filled(c, disc, vinyl);
    // Rillen
    for k in 1..6 {
        let rr = disc * (0.42 + k as f32 * 0.1);
        p.circle_stroke(c, rr, Stroke::new((s * 0.004).max(0.8), Color32::from_white_alpha(14)));
    }
    // Lichtkante
    let arc: Vec<egui::Pos2> = (0..=16).map(|i| {
        let t = -2.4 + i as f32 / 16.0 * 1.0;
        c + vec2(t.cos(), t.sin()) * disc * 0.86
    }).collect();
    p.add(egui::Shape::line(arc, Stroke::new((s * 0.012).max(1.2), Color32::from_white_alpha(40))));
    p.circle_filled(c, disc * 0.36, th.accent);
    p.circle_filled(c, disc * 0.07, base);
    // Pegelleiste unter der Platte
    let n = 13;
    let bw = s * 0.026;
    let gap = s * 0.022;
    let total = n as f32 * bw + (n - 1) as f32 * gap;
    let y = r.bottom() - s * 0.13;
    for i in 0..n {
        let h = s * (0.025 + 0.06 * (((i as f32 * 1.7).sin() * 0.5 + 0.5) * (1.0 - ((i as f32 - 6.0) / 7.0).abs() * 0.6)));
        let x = r.center().x - total / 2.0 + i as f32 * (bw + gap);
        p.rect_filled(Rect::from_min_max(pos2(x, y - h), pos2(x + bw, y + h)), bw / 2.0, th.accent.gamma_multiply(0.55));
    }
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// Nicht abspielbar: Grund und (Windows) ffmpeg installieren
fn why_ui(ui: &mut egui::Ui, th: &Theme, why: &str) -> Option<PreviewOut> {
    ui.add(egui::Label::new(egui::RichText::new(crate::i18n::tr(why)).size(12.5).color(th.sub)).wrap());
    if cfg!(windows) && ui.button(crate::i18n::tr("ffmpeg installieren …")).on_hover_text(crate::i18n::tr("Öffnet ein Terminal mit „winget install Gyan.FFmpeg“")).clicked() {
        return Some(PreviewOut::InstallFfmpeg);
    }
    None
}

/// Zeile einer Inhaltsliste (Ordner, Archiv): Symbol wie in der Dateiliste, Name, rechts optional Größe.
#[allow(clippy::too_many_arguments)]
fn entry_row(ui: &mut egui::Ui, th: &Theme, icons: &mut Icons, name: &str, tip: &str, dir: bool, right: Option<String>, path: impl FnOnce() -> PathBuf) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), egui::Sense::hover());
    if resp.hovered() {
        ui.painter().rect_filled(r, crate::ui::rad(4.0), th.hover);
    }
    let ir = Rect::from_min_size(pos2(r.left() + 4.0, r.center().y - 8.0), vec2(16.0, 16.0));
    icons.paint(ui.painter(), ir, if dir { IconKind::Dir } else { IconKind::File }, name, ext_buf(name).as_str(), false, path);
    let rw = right.as_ref().map_or(0.0, |s| ui.fonts(|f| f.layout_no_wrap(s.clone(), FontId::proportional(11.5), th.sub).size().x) + 10.0);
    let text = Rect::from_min_max(pos2(ir.right() + 8.0, r.top()), pos2(r.right() - rw, r.bottom()));
    ui.painter().with_clip_rect(text).text(pos2(text.left(), r.center().y), egui::Align2::LEFT_CENTER, name, FontId::proportional(12.5), if dir { th.text } else { th.sub });
    if let Some(s) = right {
        ui.painter().text(pos2(r.right() - 4.0, r.center().y), egui::Align2::RIGHT_CENTER, s, FontId::proportional(11.5), th.sub);
    }
    if tip != name {
        resp.on_hover_text(tip);
    }
}

// ───────────────────────────── Text ─────────────────────────────

pub(crate) const KEYWORDS: &[&str] = &[
    "fn", "let", "mut", "pub", "use", "mod", "struct", "enum", "impl", "trait", "match", "if", "else", "for", "while", "loop", "return", "break", "continue",
    "const", "static", "async", "await", "move", "where", "type", "self", "Self", "true", "false", "None", "Some", "Ok", "Err", "def", "class", "import", "from",
    "as", "in", "is", "not", "and", "or", "pass", "with", "yield", "lambda", "function", "var", "new", "this", "export", "default", "interface", "extends",
    "implements", "public", "private", "protected", "void", "int", "float", "double", "bool", "string", "null", "undefined", "package", "func", "go", "defer",
    "switch", "case", "try", "catch", "finally", "throw", "throws", "elif", "except", "raise", "nil", "end", "then", "local", "echo", "do", "done", "fi",
];

/// Sehr einfache, sprachübergreifende Hervorhebung: Kommentare, Zeichenketten, Zahlen, Schlüsselwörter,
/// Funktionsaufrufe und großgeschriebene Typen.
/// reiner Text: keine Farben (sonst würden Wörter, Zahlen und Anführungszeichen wie Code eingefärbt)
pub(crate) fn plain_text(ext: &str) -> bool {
    matches!(ext, "txt" | "text" | "log" | "nfo" | "out" | "me" | "")
}

pub(crate) fn highlight(line: &str, ext: &str, th: &Theme, font: &FontId) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let fmt = |c: Color32| egui::TextFormat::simple(font.clone(), c);
    if plain_text(ext) {
        job.append(line, 0.0, fmt(th.ed_text));
        return job;
    }
    let hash_comment = matches!(ext, "py" | "sh" | "bash" | "toml" | "yaml" | "yml" | "rb" | "ps1" | "conf" | "ini" | "env" | "gitignore" | "r");
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let rest: String = chars[i..].iter().collect();
        if rest.starts_with("//") || (hash_comment && c == '#') || rest.starts_with("--") && matches!(ext, "sql" | "lua") {
            job.append(&rest, 0.0, fmt(th.comment));
            break;
        }
        if c == '"' || c == '\'' || c == '`' {
            let mut j = i + 1;
            while j < chars.len() && chars[j] != c {
                if chars[j] == '\\' {
                    j += 1;
                }
                j += 1;
            }
            let end = (j + 1).min(chars.len());
            job.append(&chars[i..end].iter().collect::<String>(), 0.0, fmt(th.string));
            i = end;
            continue;
        }
        if c.is_ascii_digit() {
            let mut j = i;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '.' || chars[j] == '_') {
                j += 1;
            }
            job.append(&chars[i..j].iter().collect::<String>(), 0.0, fmt(th.number));
            i = j;
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let mut j = i;
            while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let w: String = chars[i..j].iter().collect();
            let col = if KEYWORDS.contains(&w.as_str()) {
                th.keyword
            } else if chars.get(j) == Some(&'(') {
                th.function
            } else if w.chars().next().is_some_and(|f| f.is_uppercase()) {
                th.ty
            } else {
                th.ed_text
            };
            job.append(&w, 0.0, fmt(col));
            i = j;
            continue;
        }
        let mut j = i;
        while j < chars.len() && !(chars[j].is_alphanumeric() || chars[j] == '_' || chars[j] == '"' || chars[j] == '\'' || chars[j] == '`' || chars[j] == '/' || chars[j] == '#' || chars[j] == '-') {
            j += 1;
        }
        let j = j.max(i + 1);
        job.append(&chars[i..j].iter().collect::<String>(), 0.0, fmt(th.ed_text));
        i = j;
    }
    job
}

fn markdown(ui: &mut egui::Ui, th: &Theme, text: &str) {
    ui.spacing_mut().item_spacing.y = 4.0;
    for (i, part) in text.split("```").enumerate() {
        if i % 2 == 1 {
            let code = part.split_once('\n').map_or(part, |(_, rest)| rest);
            egui::Frame::none().fill(th.ed_bg).rounding(Rounding::same(crate::ui::rad(6.0))).inner_margin(Margin::same(8.0)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(egui::RichText::new(code.trim_end()).monospace().size(12.0)).wrap());
            });
            continue;
        }
        for line in part.lines() {
            let t = line.trim_end();
            let (size, txt) = if let Some(h) = t.strip_prefix("# ") {
                (20.0, h)
            } else if let Some(h) = t.strip_prefix("## ") {
                (17.0, h)
            } else if let Some(h) = t.strip_prefix("### ") {
                (15.0, h)
            } else {
                (0.0, t)
            };
            if size > 0.0 {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(txt).size(size).strong());
            } else if let Some(b) = t.trim_start().strip_prefix("- ").or_else(|| t.trim_start().strip_prefix("* ")) {
                ui.horizontal_top(|ui| {
                    ui.label(egui::RichText::new("•").color(th.accent));
                    ui.add(egui::Label::new(b.replace("**", "")).wrap());
                });
            } else if t.starts_with("> ") {
                ui.label(egui::RichText::new(&t[2..]).italics().color(th.sub));
            } else if t.is_empty() {
                ui.add_space(4.0);
            } else {
                ui.add(egui::Label::new(t.replace("**", "")).wrap());
            }
        }
    }
}

/// Schachbrett hinter durchsichtigen Bildern – nur der sichtbare Teil (vergrößerte Bilder sind riesig)
fn checker(ui: &egui::Ui, r: Rect, th: &Theme) {
    let vis = r.intersect(ui.clip_rect());
    if !vis.is_positive() {
        return;
    }
    let cell = 8.0;
    let (c1, c2) = if th.dark { (Color32::from_gray(48), Color32::from_gray(60)) } else { (Color32::from_gray(235), Color32::from_gray(250)) };
    let p = ui.painter_at(vis);
    p.rect_filled(vis, 0.0, c1);
    let (cx0, cy0) = (((vis.left() - r.left()) / cell).floor() as i64, ((vis.top() - r.top()) / cell).floor() as i64);
    let mut cy = cy0;
    while r.top() + cy as f32 * cell < vis.bottom() {
        let mut cx = cx0;
        while r.left() + cx as f32 * cell < vis.right() {
            if (cx + cy) % 2 == 1 {
                p.rect_filled(Rect::from_min_size(pos2(r.left() + cx as f32 * cell, r.top() + cy as f32 * cell), vec2(cell, cell)), 0.0, c2);
            }
            cx += 1;
        }
        cy += 1;
    }
}
