//! Videoeditor im großen Preview (Vorschau als eigener Tab) – bewusst einfach und schnell: Bereich in der
//! Zeitleiste (mit Vorschaubildern) markieren, zuschneiden (Auswahl behalten) oder herausschneiden; Ton stumm
//! oder lauter/leiser, Geschwindigkeit, Drehen, Auflösung, Format (MP4, MKV, MOV, WebM). Dazu Texte mit kleinen
//! Animationen, Ein-/Ausblenden und weitere Clips anhängen (werden auf die Größe des ersten Videos gebracht).
//!
//! Nicht zerstörend: Bearbeitet wird eine Liste der behaltenen Abschnitte; die Wiedergabe springt über
//! herausgeschnittene Stellen. Beim Speichern rechnet ffmpeg alles in einem Durchgang. Ist nur ein Stück
//! herausgeschnitten und sonst nichts geändert, geht es ohne Neukodierung (sekundenschnell, Schnitt an
//! Schlüsselbildern).

use crate::edicons::{self, E};
use crate::media::{self, Player};
use crate::themes::Theme;
use eframe::egui::{self, pos2, vec2, Color32, FontId, Key, Rect, Stroke, TextureHandle};
use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicU32, Ordering},
    sync::mpsc::{self, Receiver},
    sync::Arc,
    time::Duration,
};

/// Qualitätsstufen beim Neu-Kodieren
const QUALITY: [&str; 3] = ["Kleine Datei", "Gute Qualität", "Beste Qualität"];
const FORMATS: &[(&str, &str)] =
 &[("mp4", "MP4 (H.264)"), ("mkv", "MKV (H.264)"), ("mov", "MOV (H.264)"), ("webm", "WebM (VP9)")];
const HEIGHTS: &[(u32, &str)] = &[(0, "Original"), (2160, "2160p"), (1440, "1440p"), (1080, "1080p"), (720, "720p"), (480, "480p"), (360, "360p")];
/// Vorschaubilder der Zeitleiste
const THUMBS: usize = 24;

/// Bearbeitungsstand (für Rückgängig)
#[derive(Clone, PartialEq, Debug)]
struct State {
    /// behaltene Abschnitte der Datei (Sekunden), in Abspielreihenfolge
    segs: Vec<(f64, f64)>,
    mute: bool,
    gain_db: f32,
    speed: f32,
    /// Drehung im Uhrzeigersinn: 0, 90, 180, 270
    rotate: u32,
    /// Höhe des Ergebnisses (0 = wie die Datei)
    height: u32,
    /// eingeblendete Texte (Zeiten im bearbeiteten Ablauf des ersten Videos)
    texts: Vec<TextItem>,
    /// Bild und Ton am Anfang ein-, am Ende ausblenden
    fade_in: bool,
    fade_out: bool,
    /// angehängte Videos (ganz, nach dem ersten)
    clips: Vec<Clip>,
    /// spiegeln: waagerecht, senkrecht
    flip_h: bool,
    flip_v: bool,
    /// Farbfilter (Index in `FILTERS`)
    filter: u8,
    /// Helligkeit, Kontrast, Sättigung: −1 … 1 (0 = unverändert)
    bright: f32,
    contrast: f32,
    sat: f32,
    /// Seitenverhältnis zuschneiden (Index in `CROPS`)
    crop: u8,
    /// Lautheit angleichen (EBU R128)
    loudnorm: bool,
    /// Schärfen 0 … 1
    sharpen: f32,
    /// Weichzeichnen 0 … 1
    blur: f32,
    vignette: bool,
    denoise: bool,
    /// Verwackeln ausgleichen
    deshake: bool,
    /// rückwärts abspielen (Bild und Ton)
    reverse: bool,
    /// Ton als Mono
    mono: bool,
    /// Bass anheben (dB, 0 = aus)
    bass: f32,
    /// Bildrate des Ergebnisses (0 = wie das Video)
    fps: u32,
    /// Qualität: 0 kleine Datei, 1 gut, 2 beste
    quality: u8,
}

/// Text im Video
#[derive(Clone, PartialEq, Debug)]
struct TextItem {
    text: String,
    start: f64,
    end: f64,
    /// 0 oben, 1 Mitte, 2 unten
    pos: u8,
    /// 0 klein, 1 mittel, 2 groß, 3 riesig
    size: u8,
    /// Schriftfarbe
    color: [u8; 3],
    /// 0 Kontur, 1 Box, 2 Schatten, 3 schlicht
    style: u8,
    /// Farbe der Box (Stil 1)
    bg: [u8; 3],
    /// Schrift (Index in `VFONTS`)
    font: u8,
    /// 0 keine, 1 einblenden, 2 hochgleiten, 3 von links
    anim: u8,
}

const TEXT_POS: [&str; 3] = ["Oben", "Mitte", "Unten"];
const TEXT_SIZE: [&str; 4] = ["Klein", "Mittel", "Groß", "Riesig"];
const TEXT_STYLE: [&str; 4] = ["Kontur", "Box", "Schatten", "Schlicht"];
const TEXT_ANIM: [&str; 4] = ["Keine", "Sanft einblenden", "Hochgleiten", "Von links"];
/// Text-Themes: (Name, Schriftfarbe, Stil, Boxfarbe, Schrift, Größe)
const TEXT_THEMES: &[(&str, [u8; 3], u8, [u8; 3], u8, u8)] = &[
    ("Standard", [255, 255, 255], 0, [0, 0, 0], 0, 1),
    ("Untertitel", [255, 255, 255], 1, [0, 0, 0], 0, 0),
    ("Kino", [255, 214, 10], 0, [0, 0, 0], 0, 1),
    ("Titel", [255, 255, 255], 2, [0, 0, 0], 1, 3),
    ("Neon", [0, 240, 255], 2, [0, 0, 0], 0, 2),
    ("Notiz", [24, 24, 24], 1, [255, 255, 255], 0, 1),
    ("Warnung", [255, 255, 255], 1, [220, 38, 38], 1, 1),
    ("Retro", [255, 120, 200], 0, [0, 0, 0], 2, 2),
];
/// Schriften für Videotexte: (Name, Datei); "" = Standardschrift. Fehlt eine Datei, gilt die Standardschrift.
#[cfg(target_os = "android")]
const VFONTS: &[(&str, &str)] = &[
    ("Standard", ""),
    ("Serif", "/system/fonts/NotoSerif-Bold.ttf"),
    ("Mono", "/system/fonts/DroidSansMono.ttf"),
    ("Handschrift", "/system/fonts/ComingSoon.ttf"),
    ("Schreibmaschine", "/system/fonts/CutiveMono.ttf"),
];
#[cfg(not(target_os = "android"))]
const VFONTS: &[(&str, &str)] = &[
    ("Standard", ""),
    ("Fett", r"C:\Windows\Fonts\segoeuib.ttf"),
    ("Mono", r"C:\Windows\Fonts\consola.ttf"),
    ("Impact", r"C:\Windows\Fonts\impact.ttf"),
    ("Georgia", r"C:\Windows\Fonts\georgia.ttf"),
    ("Comic", r"C:\Windows\Fonts\comic.ttf"),
    ("Arial Black", r"C:\Windows\Fonts\ariblk.ttf"),
];
/// Farbfilter: (Name, ffmpeg-Filter, Vorschau-Tönung)
const FILTERS: &[(&str, &str, [u8; 3])] = &[
    ("Kein Filter", "", [255, 255, 255]),
    ("Schwarzweiß", "hue=s=0", [235, 235, 235]),
    ("Sepia", "colorchannelmixer=.393:.769:.189:0:.349:.686:.168:0:.272:.534:.131", [255, 226, 186]),
    ("Warm", "colorbalance=rs=.12:gs=.03:bs=-.12", [255, 236, 214]),
    ("Kalt", "colorbalance=rs=-.1:bs=.12", [214, 232, 255]),
    ("Lebendig", "eq=saturation=1.45:contrast=1.08", [255, 255, 255]),
    ("Verblasst", "eq=saturation=0.7:contrast=0.85:brightness=0.04", [240, 240, 240]),
];
/// Seitenverhältnis zuschneiden: (Name, Breite/Höhe; 0 = Original)
const CROPS: &[(&str, f64)] = &[("Original", 0.0), ("16:9", 16.0 / 9.0), ("9:16 (Hochformat)", 9.0 / 16.0), ("1:1 (Quadrat)", 1.0), ("4:3", 4.0 / 3.0), ("4:5", 0.8)];
/// Dauer der Text- und Ein-/Ausblend-Animationen (Sekunden)
const ANIM: f64 = 0.4;
const FADE: f64 = 0.6;

impl TextItem {
    fn new(text: String, start: f64, end: f64) -> TextItem {
        TextItem { text, start, end, pos: 2, size: 1, color: [255, 255, 255], style: 0, bg: [0, 0, 0], font: 0, anim: 1 }
    }
    fn rgba(&self) -> [u8; 4] {
        [self.color[0], self.color[1], self.color[2], 255]
    }
    /// Schriftgröße im Verhältnis zur Bildhöhe
    fn rel(&self) -> f32 {
        [0.05, 0.075, 0.11, 0.16][self.size.min(3) as usize]
    }
    fn apply_theme(&mut self, k: usize) {
        if let Some(&(_, c, s, bg, f, z)) = TEXT_THEMES.get(k) {
            self.color = c;
            self.style = s;
            self.bg = bg;
            self.font = f;
            self.size = z;
        }
    }
    /// Schlüssel für das zwischengespeicherte Vorschaubild
    fn key(&self, px: u32) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (&self.text, self.color, self.style, self.bg, self.font, px).hash(&mut h);
        h.finish()
    }
}

/// angehängtes Video
#[derive(Clone, PartialEq, Debug)]
struct Clip {
    path: PathBuf,
    dur: f64,
    has_audio: bool,
}

impl State {
    fn total(&self) -> f64 {
        self.segs.iter().map(|s| s.1 - s.0).sum()
    }
    fn to_src(&self, t: f64) -> f64 {
        let mut acc = 0.0;
        for s in &self.segs {
            let len = s.1 - s.0;
            if t <= acc + len {
                return s.0 + (t - acc).max(0.0);
            }
            acc += len;
        }
        self.segs.last().map_or(0.0, |s| s.1)
    }
    fn to_edit(&self, src: f64) -> Option<f64> {
        let mut acc = 0.0;
        for s in &self.segs {
            if src >= s.0 - 1e-6 && src <= s.1 + 1e-6 {
                return Some(acc + (src - s.0).clamp(0.0, s.1 - s.0));
            }
            acc += s.1 - s.0;
        }
        None
    }
    fn delete(&mut self, a: f64, b: f64) {
        let mut out = Vec::new();
        let mut acc = 0.0;
        for &(s0, s1) in &self.segs {
            let (e0, e1) = (acc, acc + (s1 - s0));
            if a > e0 {
                out.push((s0, s0 + (a.min(e1) - e0)));
            }
            if b < e1 {
                out.push((s0 + (b.max(e0) - e0), s1));
            }
            acc = e1;
        }
        self.segs = out.into_iter().filter(|s| s.1 - s.0 > 1e-3).collect();
    }
    fn keep(&mut self, a: f64, b: f64) {
        let total = self.total();
        self.delete(b, total);
        self.delete(0.0, a);
    }
    /// ohne Neukodierung möglich: ein Abschnitt, sonst nichts geändert
    fn copyable(&self) -> bool {
        self.segs.len() == 1 && !self.mute && self.gain_db == 0.0 && self.speed == 1.0 && self.rotate == 0 && self.height == 0 && !self.extras() && !self.look()
    }
    /// Bild- oder Tonänderungen ohne eigenen Graph (Spiegeln, Filter, Farbe, Zuschnitt, Lautheit)
    fn look(&self) -> bool {
        self.flip_h
            || self.flip_v
            || self.filter != 0
            || self.bright != 0.0
            || self.contrast != 0.0
            || self.sat != 0.0
            || self.crop != 0
            || self.loudnorm
            || self.sharpen > 0.0
            || self.blur > 0.0
            || self.vignette
            || self.denoise
            || self.deshake
            || self.reverse
            || self.mono
            || self.bass > 0.0
            || self.fps != 0
    }
    /// Startzustand: ganzes Video, nichts geändert
    fn whole(len: f64) -> State {
        State {
            segs: vec![(0.0, len)],
            mute: false,
            gain_db: 0.0,
            speed: 1.0,
            rotate: 0,
            height: 0,
            texts: Vec::new(),
            fade_in: false,
            fade_out: false,
            clips: Vec::new(),
            flip_h: false,
            flip_v: false,
            filter: 0,
            bright: 0.0,
            contrast: 0.0,
            sat: 0.0,
            crop: 0,
            loudnorm: false,
            sharpen: 0.0,
            blur: 0.0,
            vignette: false,
            denoise: false,
            deshake: false,
            reverse: false,
            mono: false,
            bass: 0.0,
            fps: 0,
            quality: 1,
        }
    }
    /// Texte, Blenden oder angehängte Clips: eigener Filter-Graph
    fn extras(&self) -> bool {
        !self.texts.is_empty() || self.fade_in || self.fade_out || !self.clips.is_empty()
    }
}

pub enum VideoOut {
    Close,
    /// Datei überschrieben – Vorschau neu laden
    Saved(PathBuf),
}

struct Job {
    rx: Receiver<Result<PathBuf, String>>,
    /// Fortschritt in Promille
    prog: Arc<AtomicU32>,
    overwrite: bool,
}

pub struct VideoEditor {
    path: PathBuf,
    info: media::Info,
    player: Player,
    thumbs: Vec<Option<TextureHandle>>,
    thumbs_rx: Option<Receiver<(usize, egui::ColorImage)>>,
    st: State,
    undo: Vec<State>,
    redo: Vec<State>,
    sel: Option<(f64, f64)>,
    drag_from: Option<f64>,
    play_to: Option<f64>,
    cursor: f64,
    format: String,
    /// ohne Neukodierung speichern, wenn möglich
    fast: bool,
    fx_session: bool,
    job: Option<Job>,
    msg: Option<(bool, String)>,
    pub modified: bool,
    /// sichtbarer Ausschnitt der Zeitleiste (Anfang, Länge) – zwei Finger zoomen
    view: (f64, f64),
    /// Schrift für die Texte
    font: Option<ab_glyph::FontVec>,
    /// weitere Schriften (Index in `VFONTS`), bei Bedarf geladen
    fonts: std::collections::HashMap<u8, Option<ab_glyph::FontVec>>,
    /// Vorschaubilder der Texte (gleiches Aussehen wie beim Speichern)
    text_tex: std::collections::HashMap<u64, TextureHandle>,
    /// Text, dessen Stil-Einstellungen offen sind
    text_open: Option<usize>,
    /// Höhe des Videos (Trennlinie zur Werkzeugleiste verschoben); None = automatisch
    video_h: Option<f32>,
}

impl VideoEditor {
    /// `poster`: Standbild der Vorschau (bis das erste Bild dekodiert ist)
    pub fn open(path: &Path, info: &media::Info, ctx: &egui::Context, volume: f32, poster: Option<TextureHandle>) -> Result<VideoEditor, String> {
        if crate::convert::ffmpeg().is_none() {
            return Err("Der Videoeditor braucht ffmpeg.".into());
        }
        if info.duration <= 0.0 {
            return Err("Die Länge des Videos ist unbekannt.".into());
        }
        let ext = crate::convert::ext_of(path);
        let format = if FORMATS.iter().any(|f| f.0 == ext) { ext } else { "mp4".into() };
        let mut player = Player::new(path.to_path_buf(), info.clone(), ctx, volume);
        // im Editor kein Vollbild/Bild-in-Bild (der Doppelklick ins Bild bleibt ohne Wirkung)
        player.pip = true;
        player.poster = poster;
        Ok(VideoEditor {
            path: path.to_path_buf(),
            info: info.clone(),
            player,
            thumbs: vec![None; THUMBS],
            thumbs_rx: Some(thumbnails(path, info.duration, ctx)),
            st: State::whole(info.duration),
            undo: Vec::new(),
            redo: Vec::new(),
            sel: None,
            drag_from: None,
            play_to: None,
            cursor: 0.0,
            format,
            fast: true,
            fx_session: false,
            job: None,
            msg: None,
            modified: false, view: (0.0, f64::MAX), font: crate::imgedit::load_font(),
            fonts: std::collections::HashMap::new(),
            text_tex: std::collections::HashMap::new(),
            text_open: None,
            video_h: None,
        })
    }

    /// Schrift `i` laden (einmal); fehlt sie, bleibt es bei der Standardschrift
    fn ensure_font(&mut self, i: u8) {
        if i == 0 || self.fonts.contains_key(&i) {
            return;
        }
        let f = VFONTS.get(i as usize).filter(|f| !f.1.is_empty()).and_then(|f| std::fs::read(f.1).ok()).and_then(|b| ab_glyph::FontVec::try_from_vec(b).ok());
        self.fonts.insert(i, f);
    }

    fn font_ref(&self, i: u8) -> Option<&ab_glyph::FontVec> {
        self.fonts.get(&i).and_then(Option::as_ref).or(self.font.as_ref())
    }

    /// Aktuelles Bild als PNG neben dem Video speichern
    fn snapshot(&mut self) {
        let Some(ff) = crate::convert::ffmpeg() else {
            self.msg = Some((true, "ffmpeg ist nicht installiert".into()));
            return;
        };
        let t = self.st.to_src(self.pos());
        let dir = self.path.parent().map(Path::to_path_buf).unwrap_or_default();
        let stem = self.path.file_stem().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let stamp = hms(t).replace(':', "-");
        let mut k = 1;
        let mut dst = dir.join(format!("{stem} {stamp}.png"));
        while dst.exists() {
            k += 1;
            dst = dir.join(format!("{stem} {stamp} ({k}).png"));
        }
        let mut vf: Vec<&str> = Vec::new();
        if self.st.flip_h {
            vf.push("hflip");
        }
        if self.st.flip_v {
            vf.push("vflip");
        }
        let mut args: Vec<String> = vec!["-hide_banner".into(), "-loglevel".into(), "error".into(), "-y".into(), "-ss".into(), format!("{t:.3}"), "-i".into(), self.path.to_string_lossy().into_owned(), "-frames:v".into(), "1".into()];
        if !vf.is_empty() {
            args.extend(["-vf".into(), vf.join(",")]);
        }
        args.push(dst.to_string_lossy().into_owned());
        let ok = crate::convert::quiet(&ff).args(&args).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
        self.msg = Some(if ok { (false, format!("Standbild gespeichert: {}", dst.display())) } else { (true, "Standbild ließ sich nicht speichern".into()) });
    }

    /// Nur für Bildschirmfotos: ein Stück herausschneiden, Auswahl setzen
    pub fn dev_demo(&mut self) {
        let t = self.st.total();
        self.edit(|s| s.delete(t * 0.55, t * 0.7));
        self.sel = Some((t * 0.15, t * 0.35));
        self.show_at(t * 0.2);
    }

    pub fn tick(&mut self, ctx: &egui::Context) {
        if self.player.last_frame + 1 < ctx.cumulative_pass_nr() {
            self.player.pause();
        }
    }

    fn edit(&mut self, f: impl FnOnce(&mut State)) {
        let before = self.st.clone();
        f(&mut self.st);
        if self.st != before {
            self.undo.push(before);
            self.redo.clear();
            self.modified = true;
            self.sel = None;
            self.cursor = self.cursor.min(self.st.total());
        }
    }

    fn undo(&mut self) {
        if let Some(s) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.st, s));
            self.modified = true;
            self.sel = None;
            self.cursor = self.cursor.min(self.st.total());
        }
    }

    fn redo(&mut self) {
        if let Some(s) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.st, s));
            self.modified = true;
            self.sel = None;
            self.cursor = self.cursor.min(self.st.total());
        }
    }

    fn pos(&self) -> f64 {
        if self.player.is_paused() {
            self.cursor
        } else {
            self.st.to_edit(self.player.pos()).unwrap_or(self.cursor)
        }
    }

    fn play_from(&mut self, t: f64, until: Option<f64>) {
        self.cursor = t;
        self.play_to = until;
        self.player.seek(self.st.to_src(t));
        if self.player.is_paused() {
            self.player.toggle();
        }
    }

    fn toggle(&mut self) {
        if self.player.is_paused() {
            let total = self.st.total();
            let t = if self.cursor >= total - 0.05 { 0.0 } else { self.cursor };
            let until = self.sel.filter(|s| t >= s.0 - 1e-3 && t < s.1).map(|s| s.1);
            self.play_from(t, until);
        } else {
            self.cursor = self.pos();
            self.player.pause();
        }
    }

    /// angehalten an eine Stelle: Standbild dort zeigen
    fn show_at(&mut self, t: f64) {
        self.cursor = t;
        self.player.seek(self.st.to_src(t));
    }

    /// Wiedergabe über herausgeschnittene Stellen springen lassen, am Ende/Auswahlende anhalten
    fn follow(&mut self, ctx: &egui::Context) {
        if self.player.is_paused() {
            return;
        }
        let src = self.player.pos();
        match self.st.to_edit(src) {
            Some(t) => {
                self.cursor = t;
                if self.play_to.is_some_and(|e| t >= e) || t >= self.st.total() - 0.02 {
                    self.player.pause();
                    self.cursor = self.play_to.take().unwrap_or(self.st.total()).min(self.st.total());
                }
            }
            None => match self.st.segs.iter().find(|s| s.0 > src) {
                Some(s) => self.player.seek(s.0),
                None => {
                    self.player.pause();
                    self.cursor = self.st.total();
                }
            },
        }
        ctx.request_repaint_after(Duration::from_millis(30));
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, th: &Theme, rect: Rect) -> Option<VideoOut> {
        let ctx = ui.ctx().clone();
        self.player.last_frame = ctx.cumulative_pass_nr();
        self.follow(&ctx);
        if let Some(rx) = &self.thumbs_rx {
            loop {
                match rx.try_recv() {
                    Ok((i, img)) => self.thumbs[i] = Some(ctx.load_texture(format!("vthumb{i}"), img, egui::TextureOptions::LINEAR)),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.thumbs_rx = None;
                        break;
                    }
                }
            }
        }
        let mut out = None;
        if let Some(j) = &self.job {
            if let Ok(r) = j.rx.try_recv() {
                let overwrite = j.overwrite;
                self.job = None;
                match r {
                    Ok(p) if overwrite => {
                        self.modified = false;
                        out = Some(VideoOut::Saved(p));
                    }
                    Ok(p) => {
                        self.modified = false;
                        self.msg = Some((false, format!("Gespeichert: {}", p.display())));
                    }
                    Err(e) => self.msg = Some((true, e)),
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
        }
        ui.painter().rect_filled(rect, 0.0, th.panel);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(14.0)));
        let ui = &mut child;
        // Kopfzeile – auf dem Handy steht der (gekürzte) Name in einer eigenen Zeile, damit nichts über den Rand ragt
        let phone_head = rect.width() < 600.0;
        let name = self.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        if phone_head {
            ui.horizontal(|ui| {
                let w = ui.available_width() - if self.modified { 22.0 } else { 0.0 };
                crate::ui::name_label(ui, egui::RichText::new(&name).size(15.0).strong(), w);
                if self.modified {
                    ui.label(egui::RichText::new("●").color(th.accent)).on_hover_text(crate::i18n::tr("Ungespeicherte Änderungen"));
                }
            });
        }
        ui.horizontal(|ui| {
            if !phone_head {
                let w = (ui.available_width() - 470.0).max(90.0);
                crate::ui::name_label(ui, egui::RichText::new(&name).size(15.0).strong(), w);
                if self.modified {
                    ui.label(egui::RichText::new("●").color(th.accent)).on_hover_text(crate::i18n::tr("Ungespeicherte Änderungen"));
                }
            }
            ui.label(egui::RichText::new(format!("{}  ›  {}", hms(self.info.duration), hms(self.st.total() / self.st.speed as f64 + self.st.clips.iter().map(|c| c.dur).sum::<f64>()))).color(th.sub)).on_hover_text(crate::i18n::tr("Länge vorher → nachher"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if edicons::btn(ui, th, E::Close, if self.modified { "Schließen – ungespeicherte Änderungen gehen verloren" } else { "Schließen" }, true).clicked() {
                    self.player.pause();
                    out = Some(VideoOut::Close);
                }
                let busy = self.job.is_some();
                if edicons::labeled(ui, th, E::SaveAs, if cfg!(target_os = "android") { "Als Kopie" } else { "Speichern unter" }, "Als neue Datei", !busy, false).clicked() {
                    let stem = self.path.file_stem().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    // Android: kein Speichern-Dialog – neue Datei neben dem Original
                    if cfg!(target_os = "android") {
                        let dir = self.path.parent().map(Path::to_path_buf).unwrap_or_default();
                        let mut k = 1;
                        let mut dst = dir.join(format!("{stem} ({}).{}", crate::i18n::pick("bearbeitet", "edited"), self.format));
                        while dst.exists() {
                            k += 1;
                            dst = dir.join(format!("{stem} ({} {k}).{}", crate::i18n::pick("bearbeitet", "edited"), self.format));
                        }
                        self.export(dst, false);
                    } else if let Some(p) = rfd::FileDialog::new()
                        .set_directory(self.path.parent().unwrap_or(Path::new(".")))
                        .set_file_name(format!("{stem} (bearbeitet).{}", self.format))
                        .add_filter("Video", &FORMATS.iter().map(|f| f.0).collect::<Vec<_>>())
                        .save_file()
                    {
                        self.export(p, false);
                    }
                }
                let same = crate::convert::ext_of(&self.path) == self.format;
                if edicons::labeled(ui, th, E::Save, "Speichern", if same { "Datei überschreiben (Strg+S)" } else { "Anderes Format: „Speichern unter“" }, self.modified && same && !busy, true).clicked() {
                    self.export(self.path.clone(), true);
                }
                if let Some(j) = &self.job {
                    let f = j.prog.load(Ordering::Relaxed) as f32 / 1000.0;
                    ui.add(egui::ProgressBar::new(f).desired_width(160.0).show_percentage());
                }
            });
        });
        ui.add_space(8.0);
        // Video – Höhe lässt sich an der Trennlinie darunter ziehen (Doppelklick = automatisch)
        let phone = rect.width() < 600.0;
        let avail_h = ui.available_height();
        let auto_h = if phone { (avail_h * 0.34).max(140.0) } else { (avail_h * 0.58).max(160.0) };
        let video_h = self.video_h.unwrap_or(auto_h).clamp(100.0, (avail_h - 160.0).max(100.0));
        // feste Breite (Fensterbreite), damit das Video auch dann mittig sitzt, wenn eine Zeile darüber zu breit wurde
        let inner = rect.shrink(14.0);
        let vr = Rect::from_min_size(pos2(inner.left(), ui.cursor().top()), vec2(inner.width(), video_h));
        ui.allocate_rect(vr, egui::Sense::hover());
        let a = self.player.aspect();
        let (w, h) = if vr.width() / vr.height() > a { (vr.height() * a, vr.height()) } else { (vr.width(), vr.width() / a) };
        let vbox = Rect::from_center_size(vr.center(), vec2(w, h));
        ui.painter().rect_filled(vr, crate::ui::rad(8.0), Color32::BLACK);
        let was = self.player.is_paused();
        // Vorschau: Spiegeln und Farbe ungefähr wie beim Speichern
        self.player.flip = (self.st.flip_h, self.st.flip_v);
        let tc = FILTERS.get(self.st.filter as usize).map_or([255; 3], |f| f.2);
        let lum = (1.0 + self.st.bright.min(0.0) * 0.6).clamp(0.3, 1.0);
        self.player.tint = Color32::from_rgb((tc[0] as f32 * lum) as u8, (tc[1] as f32 * lum) as u8, (tc[2] as f32 * lum) as u8);
        self.player.video(ui, vbox);
        // Zuschnitt auf ein Seitenverhältnis: Bereich außerhalb abdunkeln
        if let Some(&(_, ar)) = CROPS.get(self.st.crop as usize).filter(|c| c.1 > 0.0) {
            let ar = ar as f32;
            let keep = if vbox.width() / vbox.height() > ar { Rect::from_center_size(vbox.center(), vec2(vbox.height() * ar, vbox.height())) } else { Rect::from_center_size(vbox.center(), vec2(vbox.width(), vbox.width() / ar)) };
            let dim = Color32::from_black_alpha(170);
            let pnt = ui.painter();
            pnt.rect_filled(Rect::from_min_max(vbox.min, pos2(keep.left(), vbox.bottom())), 0.0, dim);
            pnt.rect_filled(Rect::from_min_max(pos2(keep.right(), vbox.top()), vbox.max), 0.0, dim);
            pnt.rect_filled(Rect::from_min_max(pos2(keep.left(), vbox.top()), pos2(keep.right(), keep.top())), 0.0, dim);
            pnt.rect_filled(Rect::from_min_max(pos2(keep.left(), keep.bottom()), pos2(keep.right(), vbox.bottom())), 0.0, dim);
            pnt.rect_stroke(keep, 0.0, Stroke::new(1.0, Color32::from_white_alpha(140)));
        }
        self.paint_texts(ui, vbox);
        // Klick ins Bild hat Abspielen/Pause umgeschaltet: Stelle im bearbeiteten Stück mitführen
        if was && !self.player.is_paused() {
            let t = self.cursor;
            self.play_from(t, None);
        } else if !was && self.player.is_paused() {
            self.cursor = self.st.to_edit(self.player.pos()).unwrap_or(self.cursor);
        }
        // Trennlinie: Video größer/kleiner ziehen
        let (sr, sresp) = ui.allocate_exact_size(vec2(ui.available_width(), if phone { 18.0 } else { 12.0 }), egui::Sense::click_and_drag());
        let hot = sresp.hovered() || sresp.dragged();
        let grip = Rect::from_center_size(sr.center(), vec2(if phone { 56.0 } else { 44.0 }, if hot { 5.0 } else { 4.0 }));
        ui.painter().rect_filled(grip, 3.0, if hot { th.accent } else { th.line });
        if sresp.dragged() {
            self.video_h = Some((video_h + sresp.drag_delta().y).clamp(100.0, (avail_h - 160.0).max(100.0)));
        }
        if sresp.double_clicked() {
            self.video_h = None;
        }
        let sresp = sresp.on_hover_text(crate::i18n::tr("Ziehen: Video größer oder kleiner · Doppelklick: automatisch"));
        if hot {
            sresp.ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical);
        }
        // Zeitleiste
        let (tr, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 74.0), egui::Sense::click_and_drag());
        self.timeline(ui, th, tr, &resp);
        ui.add_space(8.0);
        // Transport und Bearbeiten (bricht auf dem Handy um)
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let playing = !self.player.is_paused();
            let (r, pr) = ui.allocate_exact_size(vec2(40.0, 40.0), egui::Sense::click());
            ui.painter().circle_filled(r.center(), 20.0, if pr.hovered() { th.accent.gamma_multiply(0.85) } else { th.accent });
            edicons::draw(ui.painter(), Rect::from_center_size(r.center() + vec2(if playing { 0.0 } else { 1.5 }, 0.0), vec2(16.0, 16.0)), if playing { E::Pause } else { E::Play }, Color32::WHITE);
            if pr.on_hover_text(if playing { "Pause (Leertaste)" } else { "Abspielen (Leertaste) – mit Auswahl nur die Auswahl" }).clicked() {
                self.toggle();
            }
            if edicons::btn(ui, th, E::ToStart, "Zum Anfang (Pos1)", true).clicked() {
                if playing {
                    self.play_from(0.0, None);
                } else {
                    self.show_at(0.0);
                }
            }
            egui::Frame::none().fill(th.field).rounding(crate::ui::rad(6.0)).inner_margin(egui::Margin::symmetric(10.0, 6.0)).show(ui, |ui| {
                ui.label(egui::RichText::new(format!("{}  /  {}", hms_ms(self.pos()), hms_ms(self.st.total()))).monospace().size(13.0));
            });
            vsep(ui, th);
            let has = self.sel.is_some_and(|s| s.1 - s.0 > 0.04);
            if edicons::labeled(ui, th, E::Keep, "Zuschneiden", "Nur die Auswahl behalten", has, false).clicked() {
                if let Some((a, b)) = self.sel {
                    self.edit(|s| s.keep(a, b));
                }
            }
            if edicons::labeled(ui, th, E::Cut, "Ausschneiden", "Auswahl entfernen (Entf)", has, false).clicked() {
                if let Some((a, b)) = self.sel {
                    self.edit(|s| s.delete(a, b));
                }
            }
            if edicons::btn(ui, th, E::SelectAll, "Alles auswählen (Strg+A)", true).clicked() {
                self.sel = Some((0.0, self.st.total()));
            }
            vsep(ui, th);
            if edicons::btn(ui, th, E::Undo, "Rückgängig (Strg+Z)", !self.undo.is_empty()).clicked() {
                self.undo();
            }
            if edicons::btn(ui, th, E::Redo, "Wiederholen (Strg+Y)", !self.redo.is_empty()).clicked() {
                self.redo();
            }
            vsep(ui, th);
            // Drehen
            if edicons::btn(ui, th, E::RotL, "Nach links drehen", true).clicked() {
                let r = (self.st.rotate + 270) % 360;
                self.edit(|s| s.rotate = r);
            }
            if edicons::btn(ui, th, E::RotR, "Nach rechts drehen", true).clicked() {
                let r = (self.st.rotate + 90) % 360;
                self.edit(|s| s.rotate = r);
            }
            if self.st.rotate != 0 {
                ui.label(egui::RichText::new(format!("{}°", self.st.rotate)).color(th.accent)).on_hover_text(crate::i18n::tr("Wird beim Speichern angewendet"));
            }
            vsep(ui, th);
            if crate::ui::cmd_btn(ui, th, Some(crate::ui::Ic::Pictures), "Standbild", true, false).on_hover_text(crate::i18n::tr("Aktuelles Bild als PNG neben dem Video speichern")).clicked() {
                self.snapshot();
            }
        });
        ui.add_space(8.0);
        // Ton, Geschwindigkeit, Ausgabe; darunter Texte, Blenden, Clips – scrollbar, damit es aufs Handy passt
        let mut st = self.st.clone();
        let rest = ui.available_height().max(60.0);
        let mut add_clip: Option<PathBuf> = None;
        egui::ScrollArea::vertical().id_salt("vid_rest").max_height(rest).auto_shrink([false, true]).show(ui, |ui| {
        let section = |ui: &mut egui::Ui, t: &str| {
            ui.add_space(2.0);
            ui.label(egui::RichText::new(crate::i18n::tr(t)).size(12.0).strong().color(th.sub));
        };
        section(ui, "Ton, Tempo und Ausgabe");
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.add_enabled_ui(self.info.has_audio, |ui| {
                ui.checkbox(&mut st.mute, crate::i18n::tr("Stumm"));
                ui.add_enabled(!st.mute, egui::Slider::new(&mut st.gain_db, -30.0..=20.0).suffix(" dB").text(crate::i18n::tr("Lautstärke")));
                ui.add_enabled(!st.mute, egui::Checkbox::new(&mut st.loudnorm, crate::i18n::tr("Lautheit angleichen"))).on_hover_text(crate::i18n::tr("Leise und laute Stellen auf eine gleichmäßige Lautstärke bringen (wie bei Streaming-Diensten)"));
                ui.add_enabled(!st.mute, egui::Checkbox::new(&mut st.mono, crate::i18n::tr("Mono")));
                ui.add_enabled(!st.mute, egui::Slider::new(&mut st.bass, 0.0..=12.0).suffix(" dB").fixed_decimals(0).text(crate::i18n::tr("Bass")));
            });
            ui.add(egui::Slider::new(&mut st.speed, 0.25..=4.0).logarithmic(true).suffix("×").fixed_decimals(2).text(crate::i18n::tr("Tempo")));
            egui::ComboBox::from_id_salt("vid_h").icon(edicons::combo_icon).selected_text(HEIGHTS.iter().find(|h| h.0 == st.height).map_or("", |h| h.1)).show_ui(ui, |ui| {
                for (hh, n) in HEIGHTS.iter().filter(|h| h.0 == 0 || h.0 <= self.info.height.max(self.info.width)) {
                    ui.selectable_value(&mut st.height, *hh, *n);
                }
            });
            egui::ComboBox::from_id_salt("vid_fmt").icon(edicons::combo_icon).selected_text(FORMATS.iter().find(|f| f.0 == self.format).map_or("", |f| f.1)).show_ui(ui, |ui| {
                for (e, n) in FORMATS.iter().filter(|f| crate::convert::target_encodable(f.0)) {
                    ui.selectable_value(&mut self.format, e.to_string(), *n);
                }
            });
            egui::ComboBox::from_id_salt("vid_fps").icon(edicons::combo_icon).selected_text(if st.fps == 0 { crate::i18n::tr("Bildrate: Original").to_string() } else { format!("{} fps", st.fps) }).show_ui(ui, |ui| {
                ui.selectable_value(&mut st.fps, 0, crate::i18n::tr("Bildrate: Original"));
                for f in [24, 25, 30, 50, 60] {
                    ui.selectable_value(&mut st.fps, f, format!("{f} fps"));
                }
            });
            egui::ComboBox::from_id_salt("vid_q").icon(edicons::combo_icon).selected_text(crate::i18n::tr(QUALITY[st.quality.min(2) as usize])).show_ui(ui, |ui| {
                for (i, q) in QUALITY.iter().enumerate() {
                    ui.selectable_value(&mut st.quality, i as u8, crate::i18n::tr(q));
                }
            }).response.on_hover_text(crate::i18n::tr("Qualität beim Neu-Kodieren: kleinere Datei oder bessere Bildqualität"));
            let copy = st.copyable() && FORMATS.iter().any(|f| f.0 == crate::convert::ext_of(&self.path)) && self.format == crate::convert::ext_of(&self.path);
            ui.add_enabled(copy, egui::Checkbox::new(&mut self.fast, "Schnell"))
                .on_hover_text(crate::i18n::tr("Ohne Neukodierung – in Sekunden fertig. Geschnitten wird am Schlüsselbild vor dem Anfang: Je nach Video beginnt das Ergebnis etwas (bis einige Sekunden) früher. Nur bei einem Abschnitt ohne weitere Änderungen."));
        });
        ui.add_space(8.0);
        // Bild: Spiegeln, Zuschnitt, Filter, Farbe
        section(ui, "Bild");
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            edicons::toggle(ui, th, E::FlipH, "Spiegeln", "Waagerecht spiegeln", &mut st.flip_h);
            edicons::toggle(ui, th, E::FlipV, "Kopfüber", "Senkrecht spiegeln", &mut st.flip_v);
            egui::ComboBox::from_id_salt("vid_crop").icon(edicons::combo_icon).selected_text(crate::i18n::tr(CROPS.get(st.crop as usize).map_or("Original", |c| c.0))).show_ui(ui, |ui| {
                for (i, (n, _)) in CROPS.iter().enumerate() {
                    ui.selectable_value(&mut st.crop, i as u8, crate::i18n::tr(n));
                }
            }).response.on_hover_text(crate::i18n::tr("Seitenverhältnis: auf die Mitte zuschneiden"));
            egui::ComboBox::from_id_salt("vid_filter").icon(edicons::combo_icon).selected_text(crate::i18n::tr(FILTERS.get(st.filter as usize).map_or("Kein Filter", |f| f.0))).show_ui(ui, |ui| {
                for (i, (n, _, _)) in FILTERS.iter().enumerate() {
                    ui.selectable_value(&mut st.filter, i as u8, crate::i18n::tr(n));
                }
            });
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            ui.add(egui::Slider::new(&mut st.bright, -1.0..=1.0).fixed_decimals(2).text(crate::i18n::tr("Helligkeit")));
            ui.add(egui::Slider::new(&mut st.contrast, -1.0..=1.0).fixed_decimals(2).text(crate::i18n::tr("Kontrast")));
            ui.add(egui::Slider::new(&mut st.sat, -1.0..=1.0).fixed_decimals(2).text(crate::i18n::tr("Sättigung")));
            if (st.bright != 0.0 || st.contrast != 0.0 || st.sat != 0.0) && ui.small_button(crate::i18n::tr("Zurücksetzen")).clicked() {
                st.bright = 0.0;
                st.contrast = 0.0;
                st.sat = 0.0;
            }
        });
        ui.add_space(6.0);
        // Effekte
        section(ui, "Effekte");
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            edicons::toggle(ui, th, E::Focus, "Vignette", "Ränder abdunkeln", &mut st.vignette);
            edicons::toggle(ui, th, E::Wand, "Entrauschen", "Bildrauschen verringern (z. B. bei Aufnahmen im Dunkeln)", &mut st.denoise);
            edicons::toggle(ui, th, E::Move, "Stabilisieren", "Verwackeln ausgleichen", &mut st.deshake);
            edicons::toggle(ui, th, E::Undo, "Rückwärts", "Video rückwärts abspielen (für kurze Clips gedacht, braucht viel Arbeitsspeicher)", &mut st.reverse);
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            ui.add(egui::Slider::new(&mut st.sharpen, 0.0..=1.0).fixed_decimals(2).text(crate::i18n::tr("Schärfen")));
            ui.add(egui::Slider::new(&mut st.blur, 0.0..=1.0).fixed_decimals(2).text(crate::i18n::tr("Weichzeichnen")));
        });
        ui.add_space(8.0);
        // Texte, Blenden, Clips
        section(ui, "Text, Übergänge und Clips");
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if edicons::labeled(ui, th, E::Text, "Text", "Text einfügen – an der Auswahl bzw. für 3 Sekunden ab der Abspielstelle", true, false).clicked() {
                let (a, b) = self.sel.filter(|s| s.1 - s.0 > 0.2).unwrap_or((self.cursor, (self.cursor + 3.0).min(st.total())));
                st.texts.push(TextItem::new(crate::i18n::tr("Dein Text").into(), a, b.max(a + 0.5)));
            }
            let resp = crate::ui::cmd_btn(ui, th, Some(crate::ui::Ic::Plus), "Clip anhängen", true, true);
            let pid = ui.id().with("vid_clip");
            if resp.clicked() {
                ui.memory_mut(|m| m.toggle_popup(pid));
            }
            egui::popup_below_widget(ui, pid, &resp, egui::PopupCloseBehavior::CloseOnClick, |ui| {
                ui.set_min_width(260.0);
                let list = sibling_videos(&self.path);
                if list.is_empty() {
                    ui.label(crate::i18n::tr("Keine weiteren Videos in diesem Ordner"));
                }
                for v in list {
                    let n = v.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    if crate::ui::menu_entry(ui, Some(crate::ui::Ic::Video), &n, "", true, false) {
                        add_clip = Some(v);
                    }
                }
            });
            ui.checkbox(&mut st.fade_in, crate::i18n::tr("Am Anfang einblenden"));
            ui.checkbox(&mut st.fade_out, crate::i18n::tr("Am Ende ausblenden"));
        });
        // angehängte Clips
        let mut drop_clip: Option<usize> = None;
        for (k, c) in st.clips.iter().enumerate() {
            ui.horizontal(|ui| {
                let w = ui.available_width() - 40.0;
                crate::ui::name_label(ui, egui::RichText::new(format!("+ {}  ·  {}", c.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), hms(c.dur))).color(th.sub), w);
                if edicons::btn(ui, th, E::Close, "Clip entfernen", true).clicked() {
                    drop_clip = Some(k);
                }
            });
        }
        if let Some(k) = drop_clip {
            st.clips.remove(k);
        }
        // Texte: je Text eine kleine Karte – Text und Zeitraum; Aussehen hinter dem Einstellungsknopf
        let total = st.total();
        let mut drop_text: Option<usize> = None;
        let mut open = self.text_open;
        for (k, t) in st.texts.iter_mut().enumerate() {
            egui::Frame::none().fill(th.field).rounding(crate::ui::rad(8.0)).inner_margin(egui::Margin::same(8.0)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let is_open = open == Some(k);
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut t.text).desired_width((ui.available_width() - 84.0).max(80.0)));
                    if crate::ui::tool_btn(ui, th, crate::ui::Ic::Gear, "Aussehen: Theme, Farbe, Schrift, Position, Animation", true, is_open).clicked() {
                        open = if is_open { None } else { Some(k) };
                    }
                    if edicons::btn(ui, th, E::Trash, "Text entfernen", true).clicked() {
                        drop_text = Some(k);
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(format!("{} – {}", hms_ms(t.start), hms_ms(t.end))).monospace().color(th.sub));
                    if ui.small_button(crate::i18n::tr("Auswahl übernehmen")).on_hover_text(crate::i18n::tr("Zeitraum = markierter Bereich der Zeitleiste")).clicked() {
                        if let Some((a, b)) = self.sel.filter(|s| s.1 - s.0 > 0.1) {
                            t.start = a;
                            t.end = b;
                        }
                    }
                });
                if is_open {
                    ui.add_space(4.0);
                    ui.separator();
                    // Themes: ein Klick setzt Farbe, Stil, Schrift und Größe
                    ui.label(egui::RichText::new(crate::i18n::tr("Theme")).size(12.0).color(th.sub));
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        for (i, (name, c, s, bg, _, _)) in TEXT_THEMES.iter().enumerate() {
                            let on = t.color == *c && t.style == *s && (*s != 1 || t.bg == *bg);
                            let fill = if *s == 1 { Color32::from_rgb(bg[0], bg[1], bg[2]) } else { Color32::from_gray(40) };
                            let b = egui::Button::new(egui::RichText::new(crate::i18n::tr(name)).size(12.5).strong().color(Color32::from_rgb(c[0], c[1], c[2])))
                                .fill(fill)
                                .stroke(Stroke::new(if on { 2.0 } else { 1.0 }, if on { th.accent } else { th.line }))
                                .rounding(crate::ui::rad(8.0))
                                .min_size(vec2(0.0, 30.0));
                            if ui.add(b).clicked() {
                                t.apply_theme(i);
                            }
                        }
                    });
                    ui.add_space(4.0);
                    egui::Grid::new(("vt_grid", k)).num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                        ui.label(crate::i18n::tr("Farbe"));
                        ui.horizontal(|ui| {
                            ui.color_edit_button_srgb(&mut t.color);
                            for c in [[255, 255, 255], [255, 214, 10], [0, 240, 255], [255, 80, 80], [120, 230, 120], [24, 24, 24]] {
                                let (r, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), egui::Sense::click());
                                ui.painter().circle_filled(r.center(), 9.0, Color32::from_rgb(c[0], c[1], c[2]));
                                ui.painter().circle_stroke(r.center(), 9.0, Stroke::new(if t.color == c { 2.0 } else { 1.0 }, if t.color == c { th.accent } else { th.line }));
                                if resp.clicked() {
                                    t.color = c;
                                }
                            }
                        });
                        ui.end_row();
                        ui.label(crate::i18n::tr("Stil"));
                        ui.horizontal(|ui| {
                            for (i, n) in TEXT_STYLE.iter().enumerate() {
                                ui.selectable_value(&mut t.style, i as u8, crate::i18n::tr(n));
                            }
                            if t.style == 1 {
                                ui.color_edit_button_srgb(&mut t.bg).on_hover_text(crate::i18n::tr("Farbe der Box"));
                            }
                        });
                        ui.end_row();
                        ui.label(crate::i18n::tr("Schrift"));
                        egui::ComboBox::from_id_salt(("vt_font", k)).icon(edicons::combo_icon).selected_text(VFONTS.get(t.font as usize).map_or("Standard", |f| f.0)).show_ui(ui, |ui| {
                            for (i, (n, _)) in VFONTS.iter().enumerate() {
                                ui.selectable_value(&mut t.font, i as u8, *n);
                            }
                        });
                        ui.end_row();
                        for (label, id, opts, v) in [("Position", "p", &TEXT_POS[..], &mut t.pos), ("Größe", "s", &TEXT_SIZE[..], &mut t.size), ("Animation", "a", &TEXT_ANIM[..], &mut t.anim)] {
                            ui.label(crate::i18n::tr(label));
                            egui::ComboBox::from_id_salt(("vt", k, id)).icon(edicons::combo_icon).selected_text(crate::i18n::tr(opts[(*v as usize).min(opts.len() - 1)])).show_ui(ui, |ui| {
                                for (i, o) in opts.iter().enumerate() {
                                    ui.selectable_value(v, i as u8, crate::i18n::tr(o));
                                }
                            });
                            ui.end_row();
                        }
                    });
                }
            });
            t.end = t.end.min(total).max(t.start + 0.1);
            ui.add_space(4.0);
        }
        self.text_open = open;
        if let Some(k) = drop_text {
            st.texts.remove(k);
            self.text_open = None;
        }
        });
        if let Some(pth) = add_clip {
            let inf = media::probe(&pth);
            if inf.has_video && inf.duration > 0.0 {
                st.clips.push(Clip { path: pth, dur: inf.duration, has_audio: inf.has_audio });
            } else {
                self.msg = Some((true, crate::i18n::tr("Das Video lässt sich nicht lesen").into()));
            }
        }
        if st != self.st {
            if !self.fx_session {
                self.undo.push(self.st.clone());
                self.redo.clear();
                self.fx_session = true;
            }
            self.st = st;
            self.modified = true;
        }
        if !ui.input(|i| i.pointer.any_down()) {
            self.fx_session = false;
        }
        if let Some((err, m)) = &self.msg {
            ui.add_space(6.0);
            ui.label(egui::RichText::new(m).color(if *err { th.danger } else { th.accent }));
        }
        self.keys(ui);
        out
    }

    fn keys(&mut self, ui: &egui::Ui) {
        if ui.ctx().wants_keyboard_input() {
            return;
        }
        let (cmd, shift) = ui.input(|i| (i.modifiers.command, i.modifiers.shift));
        let pressed = |k: Key| ui.input(|i| i.key_pressed(k));
        if pressed(Key::Space) {
            self.toggle();
        } else if cmd && pressed(Key::Z) {
            if shift {
                self.redo();
            } else {
                self.undo();
            }
        } else if cmd && pressed(Key::Y) {
            self.redo();
        } else if cmd && pressed(Key::A) {
            self.sel = Some((0.0, self.st.total()));
        } else if cmd && pressed(Key::S) {
            if self.modified && crate::convert::ext_of(&self.path) == self.format && self.job.is_none() {
                self.export(self.path.clone(), true);
            }
        } else if pressed(Key::Delete) {
            if let Some((a, b)) = self.sel.filter(|s| s.1 - s.0 > 0.04) {
                self.edit(|s| s.delete(a, b));
            }
        } else if pressed(Key::Home) {
            self.show_at(0.0);
        } else if pressed(Key::Escape) {
            self.sel = None;
        } else if pressed(Key::ArrowLeft) || pressed(Key::ArrowRight) {
            // ein Bild bzw. mit Umschalt eine Sekunde weiter
            let step = if shift { 1.0 } else { 1.0 / self.info.fps.max(1.0) };
            let t = (self.pos() + if pressed(Key::ArrowRight) { step } else { -step }).clamp(0.0, self.st.total());
            self.player.pause();
            self.show_at(t);
        }
    }

    /// Zeitleiste: Vorschaubilder im bearbeiteten Ablauf, Schnittstellen, Auswahl, Abspielstelle
    fn timeline(&mut self, ui: &egui::Ui, th: &Theme, r: Rect, resp: &egui::Response) {
        let p = ui.painter_at(r);
        p.rect_filled(r, crate::ui::rad(8.0), th.field);
        let strip = r.shrink2(vec2(8.0, 18.0)).translate(vec2(0.0, 6.0));
        let total = self.st.total().max(0.001);
        // zwei Finger: Ausschnitt zoomen und verschieben
        let (mut v0, mut vl) = (self.view.0.clamp(0.0, total), self.view.1.clamp(0.05, total));
        if let Some(mt) = ui.input(|i| i.multi_touch()).filter(|m| r.contains(m.start_pos)) {
            let at = v0 + ((mt.start_pos.x - strip.left()) / strip.width()) as f64 * vl;
            let nl = (vl / mt.zoom_delta.max(0.01) as f64).clamp(0.05, total);
            let frac = (at - v0) / vl;
            v0 = (at - frac * nl - (mt.translation_delta.x as f64 / strip.width() as f64) * nl).clamp(0.0, (total - nl).max(0.0));
            vl = nl;
            self.drag_from = None;
        }
        self.view = (v0, vl);
        let to_x = |t: f64| strip.left() + ((t - v0) / vl) as f32 * strip.width();
        let to_t = |x: f32| (v0 + ((x - strip.left()) / strip.width()) as f64 * vl).clamp(0.0, total);
        // Zeitmarken
        let step = [0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1200.0].into_iter().find(|s| vl / s <= 10.0).unwrap_or(1800.0);
        let mut t = (v0 / step).floor() * step;
        while t <= v0 + vl {
            let x = to_x(t);
            p.line_segment([pos2(x, r.top() + 12.0), pos2(x, r.top() + 16.0)], Stroke::new(1.0, th.sub));
            p.text(pos2(x + 2.0, r.top() + 2.0), egui::Align2::LEFT_TOP, hms(t), FontId::proportional(10.0), th.sub);
            t += step;
        }
        // Vorschaubilder: je Feld das zur Stelle passende Bild der Datei
        let cells = ((strip.width() / (strip.height() * 16.0 / 9.0)).ceil() as usize).max(1);
        let cw = strip.width() / cells as f32;
        for i in 0..cells {
            let cell = Rect::from_min_size(pos2(strip.left() + i as f32 * cw, strip.top()), vec2(cw, strip.height()));
            let src = self.st.to_src(to_t(cell.center().x));
            let k = ((src / self.info.duration.max(0.001)) * THUMBS as f64).floor().clamp(0.0, (THUMBS - 1) as f64) as usize;
            match &self.thumbs[k] {
                Some(t) => {
                    let s = t.size_vec2();
                    // mittig zuschneiden, damit das Feld gefüllt ist
                    let ka = (cell.width() / cell.height()) / (s.x / s.y);
                    let uv = if ka < 1.0 { Rect::from_min_max(pos2(0.5 - ka / 2.0, 0.0), pos2(0.5 + ka / 2.0, 1.0)) } else { Rect::from_min_max(pos2(0.0, 0.5 - 0.5 / ka), pos2(1.0, 0.5 + 0.5 / ka)) };
                    p.image(t.id(), cell.shrink(0.5), uv, Color32::WHITE);
                }
                None => {
                    p.rect_filled(cell.shrink(0.5), 0.0, th.bg);
                }
            }
        }
        p.rect_stroke(strip, crate::ui::rad(4.0), Stroke::new(1.0, th.line));
        // Texte als schmale Balken unter den Bildern
        for t in &self.st.texts {
            let tr = Rect::from_min_max(pos2(to_x(t.start), strip.bottom() + 2.0), pos2(to_x(t.end), strip.bottom() + 6.0));
            p.rect_filled(tr, 2.0, Color32::from_rgb(255, 214, 10));
        }
        // Schnittstellen
        let mut acc = 0.0;
        for s in &self.st.segs[..self.st.segs.len().saturating_sub(1)] {
            acc += s.1 - s.0;
            let x = to_x(acc);
            p.line_segment([pos2(x, strip.top() - 4.0), pos2(x, strip.bottom() + 4.0)], Stroke::new(2.0, th.danger));
        }
        // Auswahl
        if let Some((a, b)) = self.sel {
            let sr = Rect::from_min_max(pos2(to_x(a), strip.top()), pos2(to_x(b), strip.bottom()));
            p.rect_filled(sr, 0.0, th.accent.gamma_multiply(0.3));
            p.rect_stroke(sr, 0.0, Stroke::new(2.0, th.accent));
            p.text(sr.center_bottom() + vec2(0.0, 1.0), egui::Align2::CENTER_TOP, hms_ms(b - a), FontId::proportional(10.5), th.text);
        }
        // Abspielstelle
        let px = to_x(self.pos());
        p.line_segment([pos2(px, r.top() + 10.0), pos2(px, r.bottom() - 2.0)], Stroke::new(2.0, Color32::WHITE));
        p.add(egui::Shape::convex_polygon(vec![pos2(px - 5.0, r.top() + 8.0), pos2(px + 5.0, r.top() + 8.0), pos2(px, r.top() + 14.0)], Color32::WHITE, Stroke::NONE));
        // Eingaben: ziehen = auswählen, Klick = Stelle
        if let Some(h) = resp.hover_pos() {
            p.line_segment([pos2(h.x, strip.top()), pos2(h.x, strip.bottom())], Stroke::new(1.0, Color32::from_white_alpha(120)));
            egui::show_tooltip_at_pointer(ui.ctx(), ui.layer_id(), ui.id().with("vid_tip"), |ui| {
                ui.label(hms_ms(to_t(h.x)));
            });
        }
        if resp.drag_started() {
            self.drag_from = resp.interact_pointer_pos().map(|p| to_t(p.x));
        }
        if resp.dragged() {
            if let (Some(a), Some(p)) = (self.drag_from, resp.interact_pointer_pos()) {
                let b = to_t(p.x);
                self.sel = Some((a.min(b), a.max(b)));
            }
        }
        if resp.drag_stopped() {
            self.drag_from = None;
            if self.sel.is_some_and(|s| s.1 - s.0 < 0.04) {
                self.sel = None;
            }
        }
        if resp.clicked() {
            if let Some(pt) = resp.interact_pointer_pos() {
                let t = to_t(pt.x);
                self.sel = None;
                if self.player.is_paused() {
                    self.show_at(t);
                } else {
                    self.play_from(t, None);
                }
            }
        }
    }

    /// Größe des Ergebnisses (gerade Zahlen): Drehen und gewählte Höhe berücksichtigt
    fn out_size(&self) -> (u32, u32) {
        let (mut w, mut h) = (self.info.width.max(2), self.info.height.max(2));
        if self.st.rotate == 90 || self.st.rotate == 270 {
            std::mem::swap(&mut w, &mut h);
        }
        if let Some(&(_, ar)) = CROPS.get(self.st.crop as usize).filter(|c| c.1 > 0.0) {
            if w as f64 / h as f64 > ar {
                w = ((h as f64 * ar) / 2.0).floor() as u32 * 2;
            } else {
                h = ((w as f64 / ar) / 2.0).floor() as u32 * 2;
            }
        }
        if self.st.height > 0 && self.st.height < h {
            w = ((w as f64 * self.st.height as f64 / h as f64) / 2.0).round() as u32 * 2;
            h = self.st.height;
        }
        (w / 2 * 2, h / 2 * 2)
    }

    /// Vorschau der Texte über dem Video (mit Animation, an der Abspielstelle). Die Texte werden genauso
    /// gezeichnet wie beim Speichern (gleiche Schrift, Box, Kontur, Schatten) und als Textur zwischengespeichert.
    fn paint_texts(&mut self, ui: &egui::Ui, vbox: Rect) {
        let now = self.pos();
        let p = ui.painter_at(vbox);
        let ppp = ui.ctx().pixels_per_point();
        if self.text_tex.len() > 48 {
            self.text_tex.clear();
        }
        let fonts: Vec<u8> = self.st.texts.iter().map(|t| t.font).collect();
        for f in fonts {
            self.ensure_font(f);
        }
        for t in &self.st.texts {
            if now < t.start || now > t.end || t.text.trim().is_empty() {
                continue;
            }
            let k = (((now - t.start).min(t.end - now)) / ANIM).clamp(0.0, 1.0) as f32;
            let (alpha, dy, dx) = match t.anim {
                1 => (k, 0.0, 0.0),
                2 => (k, (1.0 - k) * vbox.height() * 0.06, 0.0),
                3 => (k, 0.0, -(1.0 - k) * vbox.width() * 0.3),
                _ => (1.0, 0.0, 0.0),
            };
            let px = (vbox.height() * t.rel() * ppp).max(8.0).round() as u32;
            let key = t.key(px);
            if !self.text_tex.contains_key(&key) {
                let Some(font) = self.fonts.get(&t.font).and_then(Option::as_ref).or(self.font.as_ref()) else { continue };
                let img = text_image(font, &t.text, px as f32, t.rgba(), t.style, t.bg);
                let ci = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
                self.text_tex.insert(key, ui.ctx().load_texture(format!("vtext{key}"), ci, egui::TextureOptions::LINEAR));
            }
            let Some(tex) = self.text_tex.get(&key) else { continue };
            let size = tex.size_vec2() / ppp;
            let x = vbox.center().x - size.x / 2.0 + dx;
            let y = match t.pos {
                0 => vbox.top() + vbox.height() * 0.06,
                1 => vbox.center().y - size.y / 2.0,
                _ => vbox.top() + vbox.height() * 0.9 - size.y,
            } + dy;
            let r = Rect::from_min_size(pos2(x, y), size);
            p.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::from_white_alpha((255.0 * alpha) as u8));
        }
    }


    /// Mit ffmpeg speichern. Schnell (ohne Neukodierung), wenn möglich und gewünscht; sonst neu kodieren.
    /// `overwrite`: erst in eine temporäre Datei, dann ersetzen.
    fn export(&mut self, dst: PathBuf, overwrite: bool) {
        let Some(ff) = crate::convert::ffmpeg() else {
            self.msg = Some((true, "ffmpeg ist nicht installiert".into()));
            return;
        };
        self.player.pause();
        let ext = crate::convert::ext_of(&dst);
        let same_container = ext == crate::convert::ext_of(&self.path);
        let tmp = if overwrite { dst.with_extension(format!("foldex-tmp.{ext}")) } else { dst.clone() };
        let src = self.path.clone();
        let q = self.st.quality.min(2) as usize;
        let mut args: Vec<String> = vec!["-hide_banner".into(), "-loglevel".into(), "error".into(), "-y".into(), "-nostats".into(), "-progress".into(), "pipe:1".into()];
        let out_len = self.st.total() / self.st.speed as f64 + self.st.clips.iter().map(|c| c.dur).sum::<f64>();
        let mut text_pngs: Vec<PathBuf> = Vec::new();
        if self.st.extras() {
            let audio_main = self.info.has_audio && !self.st.mute;
            let audio_out = !self.st.mute && (self.info.has_audio || self.st.clips.iter().any(|c| c.has_audio));
            let (w, h) = self.out_size();
            let main_len = self.st.total() / self.st.speed as f64;
            let out_total = main_len + self.st.clips.iter().map(|c| c.dur).sum::<f64>();
            // Texte als Bilder (eigene Schrift – ffmpeg braucht so keine Schrift-Bibliothek)
            let tmpdir = std::env::temp_dir().join(format!("foldex_vtext_{}", std::process::id()));
            let _ = std::fs::create_dir_all(&tmpdir);
            let fonts: Vec<u8> = self.st.texts.iter().map(|t| t.font).collect();
            for f in fonts {
                self.ensure_font(f);
            }
            for (k, t) in self.st.texts.iter().enumerate() {
                let Some(font) = self.font_ref(t.font) else { break };
                let img = text_image(font, &t.text, (h as f32 * t.rel()).max(12.0), t.rgba(), t.style, t.bg);
                let f = tmpdir.join(format!("t{k}.png"));
                if img.save(&f).is_ok() {
                    text_pngs.push(f);
                }
            }
            args.extend(["-i".into(), src.to_string_lossy().into_owned()]);
            for c in &self.st.clips {
                args.extend(["-i".into(), c.path.to_string_lossy().into_owned()]);
            }
            for f in &text_pngs {
                args.extend(["-loop".into(), "1".into(), "-t".into(), format!("{out_total:.3}"), "-i".into(), f.to_string_lossy().into_owned()]);
            }
            let g = extra_graph(&self.st, audio_main, audio_out, (w, h), self.info.fps, text_pngs.len());
            args.extend(["-filter_complex".into(), g, "-map".into(), "[vout]".into()]);
            if audio_out {
                args.extend(["-map".into(), "[aout]".into()]);
            }
            let audio = audio_out;
            match ext.as_str() {
                "webm" => {
                    args.extend(["-c:v".to_string(), "libvpx-vp9".into(), "-deadline".into(), "realtime".into(), "-cpu-used".into(), "8".into(), "-row-mt".into(), "1".into(), "-b:v".into(), "0".into(), "-crf".into(), ["38", "32", "26"][q].into()]);
                    if audio {
                        args.extend(["-c:a", "libopus", "-b:a", "128k"].map(String::from));
                    }
                }
                _ => {
                    args.extend(["-c:v".to_string(), "libx264".into(), "-preset".into(), if q == 2 { "medium" } else { "veryfast" }.into(), "-crf".into(), ["26", "20", "16"][q].into(), "-pix_fmt".into(), "yuv420p".into()]);
                    if audio {
                        args.extend(["-c:a", "aac", "-b:a", "160k"].map(String::from));
                    }
                    if ext == "mp4" || ext == "mov" {
                        args.extend(["-movflags", "+faststart"].map(String::from));
                    }
                }
            }
        } else if self.fast && self.st.copyable() && same_container {
            let (a, b) = self.st.segs[0];
            args.extend(["-ss".into(), format!("{a:.3}"), "-to".into(), format!("{b:.3}"), "-i".into(), src.to_string_lossy().into_owned()]);
            args.extend(["-map".into(), "0".into(), "-c".into(), "copy".into(), "-avoid_negative_ts".into(), "make_zero".into()]);
        } else {
            let audio = self.info.has_audio && !self.st.mute;
            args.extend(["-i".into(), src.to_string_lossy().into_owned(), "-filter_complex".into(), filter_graph(&self.st, audio), "-map".into(), "[vout]".into()]);
            if audio {
                args.extend(["-map".into(), "[aout]".into()]);
            }
            match ext.as_str() {
                "webm" => {
                    args.extend(["-c:v".to_string(), "libvpx-vp9".into(), "-deadline".into(), "realtime".into(), "-cpu-used".into(), "8".into(), "-row-mt".into(), "1".into(), "-b:v".into(), "0".into(), "-crf".into(), ["38", "32", "26"][q].into()]);
                    if audio {
                        args.extend(["-c:a", "libopus", "-b:a", "128k"].map(String::from));
                    }
                }
                _ => {
                    args.extend(["-c:v".to_string(), "libx264".into(), "-preset".into(), if q == 2 { "medium" } else { "veryfast" }.into(), "-crf".into(), ["26", "20", "16"][q].into(), "-pix_fmt".into(), "yuv420p".into()]);
                    if audio {
                        args.extend(["-c:a", "aac", "-b:a", "160k"].map(String::from));
                    }
                    if ext == "mp4" || ext == "mov" {
                        args.extend(["-movflags", "+faststart"].map(String::from));
                    }
                }
            }
        }
        args.push(tmp.to_string_lossy().into_owned());
        // fehlende Encoder ersetzen (Android: H.264 über die Hardware)
        let args = crate::convert::adapt_encoders_str(args);
        let prog = Arc::new(AtomicU32::new(0));
        let (tx, rx) = mpsc::channel();
        let (p2, final_dst) = (prog.clone(), dst.clone());
        std::thread::spawn(move || {
            // Hardware-Encoder (Android) abgelehnt: einmal mit dem eingebauten MPEG-4-Encoder wiederholen
            let fallback = crate::convert::mediacodec_fallback(&args);
            let run = |args: &[String]| -> Result<PathBuf, String> {
                let mut child = crate::convert::quiet(&ff).args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("ffmpeg startet nicht: {e}"))?;
                // Fortschritt: „out_time_us=…“ im Verhältnis zur Länge
                if let Some(out) = child.stdout.take() {
                    for line in BufReader::new(out).lines().map_while(Result::ok) {
                        if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.trim().parse::<f64>().ok()) {
                            let f = (us / 1e6 / out_len.max(0.001)).clamp(0.0, 1.0);
                            p2.store((f * 1000.0) as u32, Ordering::Relaxed);
                        }
                    }
                }
                let o = child.wait_with_output().map_err(|e| e.to_string())?;
                if !o.status.success() {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(format!("Speichern fehlgeschlagen: {}", String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("ffmpeg-Fehler")));
                }
                if overwrite {
                    std::fs::rename(&tmp, &final_dst).map_err(|e| {
                        let _ = std::fs::remove_file(&tmp);
                        format!("Datei lässt sich nicht ersetzen: {e}")
                    })?;
                }
                Ok(final_dst.clone())
            };
            let r = match (run(&args), fallback) {
                (Err(_), Some(again)) => {
                    p2.store(0, Ordering::Relaxed);
                    run(&again)
                }
                (r, _) => r,
            };
            for f in &text_pngs {
                let _ = std::fs::remove_file(f);
            }
            let _ = tx.send(r);
        });
        self.job = Some(Job { rx, prog, overwrite });
        self.msg = None;
    }
}

/// ffmpeg-Filter: Abschnitte schneiden und verbinden, dann Tempo, Drehen, Größe, Lautstärke
fn filter_graph(st: &State, audio: bool) -> String {
    let mut f = String::new();
    for (i, (a, b)) in st.segs.iter().enumerate() {
        f.push_str(&format!("[0:v]trim=start={a:.4}:end={b:.4},setpts=PTS-STARTPTS[v{i}];"));
        if audio {
            f.push_str(&format!("[0:a]atrim=start={a:.4}:end={b:.4},asetpts=PTS-STARTPTS[a{i}];"));
        }
    }
    for i in 0..st.segs.len() {
        f.push_str(&format!("[v{i}]"));
        if audio {
            f.push_str(&format!("[a{i}]"));
        }
    }
    f.push_str(&format!("concat=n={}:v=1:a={}", st.segs.len().max(1), u8::from(audio)));
    f.push_str(if audio { "[cv][ca];" } else { "[cv];" });
    let mut v: Vec<String> = Vec::new();
    if st.reverse {
        v.push("reverse".into());
    }
    if st.deshake {
        v.push("deshake".into());
    }
    if (st.speed - 1.0).abs() > 0.001 {
        v.push(format!("setpts=PTS/{:.4}", st.speed));
    }
    match st.rotate {
        90 => v.push("transpose=1".into()),
        180 => v.push("transpose=1,transpose=1".into()),
        270 => v.push("transpose=2".into()),
        _ => {}
    }
    if st.flip_h {
        v.push("hflip".into());
    }
    if st.flip_v {
        v.push("vflip".into());
    }
    if let Some(&(_, ar)) = CROPS.get(st.crop as usize).filter(|c| c.1 > 0.0) {
        v.push(format!("crop=w='trunc(min(iw,ih*{ar:.5})/2)*2':h='trunc(min(ih,iw/{ar:.5})/2)*2'"));
    }
    if let Some(f) = FILTERS.get(st.filter as usize).filter(|f| !f.1.is_empty()) {
        v.push(f.1.to_string());
    }
    if st.bright != 0.0 || st.contrast != 0.0 || st.sat != 0.0 {
        v.push(format!("eq=brightness={:.3}:contrast={:.3}:saturation={:.3}", st.bright * 0.3, 1.0 + st.contrast * 0.6, (1.0 + st.sat).max(0.0)));
    }
    if st.denoise {
        v.push("hqdn3d".into());
    }
    if st.sharpen > 0.0 {
        v.push(format!("unsharp=5:5:{:.2}:5:5:0", st.sharpen * 1.5));
    }
    if st.blur > 0.0 {
        v.push(format!("boxblur={:.0}:1", 1.0 + st.blur * 9.0));
    }
    if st.vignette {
        v.push("vignette=PI/5".into());
    }
    if st.fps > 0 {
        v.push(format!("fps={}", st.fps));
    }
    if st.height > 0 {
        v.push(format!("scale=-2:{}", st.height));
    }
    if v.is_empty() {
        v.push("null".into());
    }
    f.push_str(&format!("[cv]{}[vout]", v.join(",")));
    if audio {
        let mut a: Vec<String> = Vec::new();
        if st.reverse {
            a.push("areverse".into());
        }
        if (st.speed - 1.0).abs() > 0.001 {
            a.push(media::atempo(st.speed));
        }
        if st.gain_db != 0.0 {
            a.push(format!("volume={:.2}dB", st.gain_db));
        }
        if st.bass > 0.0 {
            a.push(format!("bass=g={:.1}", st.bass));
        }
        if st.mono {
            a.push("aformat=channel_layouts=mono".into());
        }
        if st.loudnorm {
            a.push("loudnorm=I=-16:TP=-1.5:LRA=11".into());
        }
        if a.is_empty() {
            a.push("anull".into());
        }
        f.push_str(&format!(";[ca]{}[aout]", a.join(",")));
    }
    f
}

/// Graph mit Extras: erstes Video (wie `filter_graph`), angehängte Clips (auf gleiche Größe gebracht),
/// Ein-/Ausblenden, Texte (Bild-Eingänge nach den Clips) mit Animation
fn extra_graph(st: &State, audio_main: bool, audio_out: bool, (w, h): (u32, u32), fps: f64, n_texts: usize) -> String {
    let fps = if fps > 1.0 && fps < 121.0 { fps } else { 30.0 };
    let main_len = st.total() / st.speed as f64;
    let mut f = filter_graph(st, audio_main).replace("[vout]", "[m0]").replace("[aout]", "[ma0]");
    f.push_str(&format!(";[m0]scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1,fps={fps:.3},format=yuv420p[mv]"));
    if audio_out {
        if audio_main {
            f.push_str(";[ma0]aresample=48000,aformat=channel_layouts=stereo[ma]");
        } else {
            f.push_str(&format!(";anullsrc=r=48000:cl=stereo,atrim=duration={main_len:.3}[ma]"));
        }
    }
    for (k, c) in st.clips.iter().enumerate() {
        let i = k + 1;
        f.push_str(&format!(";[{i}:v]scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1,fps={fps:.3},format=yuv420p[cv{i}]"));
        if audio_out {
            if c.has_audio {
                f.push_str(&format!(";[{i}:a]aresample=48000,aformat=channel_layouts=stereo[ca{i}]"));
            } else {
                f.push_str(&format!(";anullsrc=r=48000:cl=stereo,atrim=duration={:.3}[ca{i}]", c.dur));
            }
        }
    }
    let total = main_len + st.clips.iter().map(|c| c.dur).sum::<f64>();
    let mut base = "mv".to_string();
    let mut abase = "ma".to_string();
    if !st.clips.is_empty() {
        f.push(';');
        f.push_str(&format!("[mv]{}", if audio_out { "[ma]" } else { "" }));
        for k in 1..=st.clips.len() {
            f.push_str(&format!("[cv{k}]{}", if audio_out { format!("[ca{k}]") } else { String::new() }));
        }
        f.push_str(&format!("concat=n={}:v=1:a={}[jv]{}", st.clips.len() + 1, u8::from(audio_out), if audio_out { "[ja]" } else { "" }));
        base = "jv".into();
        abase = "ja".into();
    }
    // Ein-/Ausblenden
    let mut vf: Vec<String> = Vec::new();
    let mut af: Vec<String> = Vec::new();
    if st.fade_in {
        vf.push(format!("fade=t=in:st=0:d={FADE}"));
        af.push(format!("afade=t=in:st=0:d={FADE}"));
    }
    if st.fade_out {
        let s0 = (total - FADE).max(0.0);
        vf.push(format!("fade=t=out:st={s0:.3}:d={FADE}"));
        af.push(format!("afade=t=out:st={s0:.3}:d={FADE}"));
    }
    if !vf.is_empty() {
        f.push_str(&format!(";[{base}]{}[fv]", vf.join(",")));
        base = "fv".into();
    }
    // Texte: Zeiten nach dem Tempo des ersten Videos
    let first_text = st.clips.len() + 1;
    for (k, t) in st.texts.iter().enumerate().take(n_texts) {
        let (s0, s1) = (t.start / st.speed as f64, t.end / st.speed as f64);
        let input = first_text + k;
        let mut tf = vec!["format=rgba".to_string()];
        if t.anim != 0 {
            tf.push(format!("fade=t=in:st={s0:.3}:d={ANIM}:alpha=1"));
            tf.push(format!("fade=t=out:st={:.3}:d={ANIM}:alpha=1", (s1 - ANIM).max(s0)));
        }
        f.push_str(&format!(";[{input}:v]{}[t{k}]", tf.join(",")));
        let y = match t.pos {
            0 => "H*0.06".to_string(),
            1 => "(H-h)/2".to_string(),
            _ => "H*0.9-h".to_string(),
        };
        let (x, y) = match t.anim {
            2 => ("(W-w)/2".to_string(), format!("{y}+H*0.06*max(0,1-(t-{s0:.3})/{ANIM})")),
            3 => (format!("(W-w)/2-W*0.3*max(0,1-(t-{s0:.3})/{ANIM})"), y),
            _ => ("(W-w)/2".to_string(), y),
        };
        f.push_str(&format!(";[{base}][t{k}]overlay=x='{x}':y='{y}':enable='between(t,{s0:.3},{s1:.3})':shortest=0[o{k}]"));
        base = format!("o{k}");
    }
    f.push_str(&format!(";[{base}]null[vout]"));
    if audio_out {
        let a = if af.is_empty() { "anull".to_string() } else { af.join(",") };
        f.push_str(&format!(";[{abase}]{a}[aout]"));
    }
    f
}

/// Text als Bild. Stil 0: Kontur (gut lesbar auf jedem Hintergrund), 1: farbige Box mit runden Ecken,
/// 2: weicher Schatten, 3: schlicht
fn text_image(font: &ab_glyph::FontVec, text: &str, px: f32, c: [u8; 4], style: u8, bg: [u8; 3]) -> image::RgbaImage {
    use ab_glyph::{Font, ScaleFont};
    let sf = font.as_scaled(px);
    let lines: Vec<&str> = text.lines().collect();
    let w = lines.iter().map(|l| l.chars().map(|ch| sf.h_advance(sf.glyph_id(ch))).sum::<f32>()).fold(0.0, f32::max);
    let lh = sf.height() + sf.line_gap();
    let pad = if style == 1 { (px * 0.35).ceil() + 2.0 } else { (px * 0.15).ceil() + 2.0 };
    let (iw, ih) = ((w + pad * 2.0).ceil().max(4.0) as u32, (lh * lines.len().max(1) as f32 + pad * 2.0).ceil().max(4.0) as u32);
    let mut img = image::RgbaImage::new(iw, ih);
    let dark = c[0] < 60 && c[1] < 60 && c[2] < 60;
    match style {
        1 => {
            // Box mit abgerundeten Ecken
            let r = (px * 0.3).max(2.0);
            let (fw, fh) = (iw as f32, ih as f32);
            for (x, y, p) in img.enumerate_pixels_mut() {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let cx = fx.clamp(r, fw - r);
                let cy = fy.clamp(r, fh - r);
                let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
                let a = (r - d + 0.5).clamp(0.0, 1.0);
                if a > 0.0 {
                    *p = image::Rgba([bg[0], bg[1], bg[2], (220.0 * a) as u8]);
                }
            }
        }
        2 => {
            // weicher Schatten nach rechts unten
            let o = (px * 0.07).max(1.5);
            let sh = if dark { [255, 255, 255, 70] } else { [0, 0, 0, 70] };
            for d in [vec2(o, o), vec2(o * 1.4, o * 1.4), vec2(o * 0.6, o * 1.2), vec2(o * 1.2, o * 0.6), vec2(o * 1.8, o * 1.8)] {
                crate::imgedit::draw_text(&mut img, font, text, pos2(pad, pad) + d, px, sh);
            }
        }
        3 => {}
        _ => {
            let outline = if dark { [255, 255, 255, 200] } else { [0, 0, 0, 200] };
            let o = (px * 0.06).max(1.0);
            for d in [vec2(o, 0.0), vec2(-o, 0.0), vec2(0.0, o), vec2(0.0, -o), vec2(o, o), vec2(-o, -o), vec2(o, -o), vec2(-o, o)] {
                crate::imgedit::draw_text(&mut img, font, text, pos2(pad, pad) + d, px, outline);
            }
        }
    }
    crate::imgedit::draw_text(&mut img, font, text, pos2(pad, pad), px, c);
    img
}

/// andere Videos im selben Ordner (zum Anhängen), neueste zuerst
fn sibling_videos(p: &Path) -> Vec<PathBuf> {
    let Some(dir) = p.parent() else { return Vec::new() };
    let mut v: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|f| f != p && f.is_file() && crate::convert::class_of(f) == crate::convert::Class::Video)
        .map(|f| (std::fs::metadata(&f).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), f))
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.into_iter().take(40).map(|x| x.1).collect()
}

/// Vorschaubilder gleichmäßig über das Video (im Hintergrund, eines nach dem anderen)
fn thumbnails(path: &Path, duration: f64, ctx: &egui::Context) -> Receiver<(usize, egui::ColorImage)> {
    let (tx, rx) = mpsc::channel();
    let (p, c) = (path.to_path_buf(), ctx.clone());
    std::thread::spawn(move || {
        let Some(ff) = crate::convert::ffmpeg() else { return };
        for i in 0..THUMBS {
            let t = duration * (i as f64 + 0.5) / THUMBS as f64;
            let out = crate::convert::quiet(&ff)
                .args(["-v", "error", "-ss", &format!("{t:.3}"), "-i"])
                .arg(&p)
                .args(["-frames:v", "1", "-vf", "scale=160:-2", "-f", "image2pipe", "-vcodec", "png", "-"])
                .stdin(Stdio::null())
                .output();
            let Some(img) = out.ok().filter(|o| o.status.success()).and_then(|o| image::load_from_memory(&o.stdout).ok()) else { continue };
            let rgba = img.to_rgba8();
            let ci = egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw());
            if tx.send((i, ci)).is_err() {
                return;
            }
            c.request_repaint();
        }
    });
    rx
}

fn vsep(ui: &mut egui::Ui, th: &Theme) {
    ui.add_space(6.0);
    let (r, _) = ui.allocate_exact_size(vec2(1.0, 24.0), egui::Sense::hover());
    ui.painter().rect_filled(r, 0.0, th.line);
    ui.add_space(6.0);
}

fn hms(s: f64) -> String {
    let s = s.max(0.0).round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn hms_ms(s: f64) -> String {
    let s = s.max(0.0);
    let m = (s / 60.0) as u64;
    format!("{m}:{:05.2}", s - m as f64 * 60.0).replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(len: f64) -> State {
        State::whole(len)
    }

    #[test]
    fn cut_and_copyable() {
        let mut s = st(12.0);
        assert!(s.copyable());
        s.keep(2.0, 9.0);
        assert_eq!(s.segs, vec![(2.0, 9.0)]);
        assert!(s.copyable());
        s.delete(3.0, 4.0);
        assert_eq!(s.segs, vec![(2.0, 5.0), (6.0, 9.0)]);
        assert!(!s.copyable());
        assert!((s.to_src(3.5) - 6.5).abs() < 1e-9);
    }

    #[test]
    fn graph() {
        let mut s = st(10.0);
        s.delete(2.0, 4.0);
        s.rotate = 90;
        s.speed = 2.0;
        let g = filter_graph(&s, true);
        assert!(g.contains("[v0][a0][v1][a1]concat=n=2:v=1:a=1[cv][ca];"), "{g}");
        assert!(g.contains("[cv]setpts=PTS/2.0000,transpose=1[vout]"), "{g}");
        assert!(g.contains("[ca]atempo=2.0000[aout]"), "{g}");
        let g = filter_graph(&st(5.0), false);
        assert!(g.ends_with("concat=n=1:v=1:a=0[cv];[cv]null[vout]"), "{g}");
    }

    /// Graph mit angehängtem Clip, Text und Blenden; FOLDEX_GRAPH_OUT=<Datei> schreibt ihn zum Ausprobieren
    #[test]
    fn graph_extras() {
        let mut s = st(6.0);
        s.fade_in = true;
        s.fade_out = true;
        s.clips.push(Clip { path: PathBuf::from("b.mp4"), dur: 4.0, has_audio: false });
        let mut t = TextItem::new("Hallo".into(), 1.0, 4.0);
        t.anim = 2;
        s.texts.push(t);

        let g = extra_graph(&s, true, true, (1280, 720), 30.0, 1);
        assert!(g.contains("concat=n=2:v=1:a=1[jv][ja]"), "{g}");
        assert!(g.contains("overlay="), "{g}");
        assert!(g.ends_with("[aout]"), "{g}");
        if let Ok(f) = std::env::var("FOLDEX_GRAPH_OUT") {
            let _ = std::fs::write(f, &g);
        }
    }
}
