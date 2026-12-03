//! Ordner analysieren: Wohin ist der Speicher? Ringdiagramm (Sunburst) oder Kacheln (Treemap) des gewählten
//! Ordners, daneben Inhalt, größte Dateien, Dateitypen, Dateialter, Duplikate und leere Ordner. Löschen geht
//! in den Papierkorb, die Ergebnisse lassen sich als CSV speichern. Gescannt wird parallel im Hintergrund.

use crate::themes::Theme;
use crate::ui::{self, Ic};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke};
use rayon::prelude::*;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

const NONE: usize = usize::MAX;
const DAY: i64 = 86_400;

// ───────────────────────────── Baum ─────────────────────────────

struct Node {
    name: String,
    size: u64,
    files: u64,
    dirs: u64,
    is_dir: bool,
    parent: usize,
    children: Vec<usize>,
    /// Änderungszeit (Unix-Sekunden; bei Ordnern die jüngste Datei darin)
    mtime: i64,
}

/// Rohbaum aus dem parallelen Scan, danach in ein Feld (`Tree`) übertragen
struct Raw {
    name: String,
    size: u64,
    mtime: i64,
    kids: Option<Vec<Raw>>,
}

struct Progress {
    files: AtomicU64,
    bytes: AtomicU64,
    cancel: AtomicBool,
    at: Mutex<String>,
}

fn scan_dir(dir: &Path, name: String, pr: &Progress) -> Raw {
    if pr.cancel.load(Relaxed) {
        return Raw { name, size: 0, mtime: 0, kids: Some(Vec::new()) };
    }
    if let Ok(mut a) = pr.at.try_lock() {
        *a = dir.display().to_string();
    }
    let entries: Vec<std::fs::DirEntry> = std::fs::read_dir(dir).map(|rd| rd.flatten().collect()).unwrap_or_default();
    let kids: Vec<Raw> = entries
        .par_iter()
        .filter_map(|e| {
            let ft = e.file_type().ok()?;
            // Verknüpfungen und Junctions nicht verfolgen (sonst doppelt gezählt oder endlos)
            if ft.is_symlink() {
                return None;
            }
            let n = e.file_name().to_string_lossy().into_owned();
            if ft.is_dir() {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if e.metadata().is_ok_and(|m| m.file_attributes() & 0x400 != 0) {
                        return None;
                    }
                }
                Some(scan_dir(&e.path(), n, pr))
            } else {
                let m = e.metadata().ok()?;
                let mt = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
                pr.files.fetch_add(1, Relaxed);
                pr.bytes.fetch_add(m.len(), Relaxed);
                Some(Raw { name: n, size: m.len(), mtime: mt, kids: None })
            }
        })
        .collect();
    let size = kids.iter().map(|k| k.size).sum();
    let mtime = kids.iter().map(|k| k.mtime).max().unwrap_or(0);
    Raw { name, size, mtime, kids: Some(kids) }
}

struct Tree {
    nodes: Vec<Node>,
}

impl Tree {
    fn from_raw(raw: Raw) -> Tree {
        let mut t = Tree { nodes: Vec::new() };
        t.push(raw, NONE);
        t
    }

    fn push(&mut self, r: Raw, parent: usize) -> usize {
        let i = self.nodes.len();
        let is_dir = r.kids.is_some();
        self.nodes.push(Node { name: r.name, size: r.size, files: u64::from(!is_dir), dirs: 0, is_dir, parent, children: Vec::new(), mtime: r.mtime });
        if let Some(mut kids) = r.kids {
            kids.sort_by_key(|k| std::cmp::Reverse(k.size));
            let mut ch = Vec::with_capacity(kids.len());
            let (mut files, mut dirs) = (0, 0);
            for k in kids {
                let c = self.push(k, i);
                files += self.nodes[c].files;
                dirs += self.nodes[c].dirs + u64::from(self.nodes[c].is_dir);
                ch.push(c);
            }
            let n = &mut self.nodes[i];
            n.children = ch;
            n.files = files;
            n.dirs = dirs;
        }
        i
    }

    fn path(&self, root: &Path, mut i: usize) -> PathBuf {
        let mut parts = Vec::new();
        while i != 0 && i != NONE {
            parts.push(self.nodes[i].name.as_str());
            i = self.nodes[i].parent;
        }
        let mut p = root.to_path_buf();
        for s in parts.iter().rev() {
            p.push(s);
        }
        p
    }

    fn is_under(&self, mut i: usize, anc: usize) -> bool {
        while i != NONE {
            if i == anc {
                return true;
            }
            i = self.nodes[i].parent;
        }
        false
    }

    /// Knoten entfernen (nach dem Löschen) und die Summen der Vorfahren anpassen
    fn remove(&mut self, i: usize) {
        let (size, files, dirs, is_dir) = { let n = &self.nodes[i]; (n.size, n.files, n.dirs, n.is_dir) };
        let p = self.nodes[i].parent;
        if p != NONE {
            self.nodes[p].children.retain(|c| *c != i);
        }
        let mut a = p;
        while a != NONE {
            let n = &mut self.nodes[a];
            n.size = n.size.saturating_sub(size);
            n.files = n.files.saturating_sub(files);
            n.dirs = n.dirs.saturating_sub(dirs + u64::from(is_dir));
            a = n.parent;
        }
        self.nodes[i].parent = NONE;
        self.nodes[i].size = 0;
    }
}

// ───────────────────────────── Auswertungen ─────────────────────────────

const CATS: [(&str, &[&str]); 8] = [
    ("Bilder", &["jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "bmp", "tif", "tiff", "raw", "cr2", "nef", "arw", "dng", "svg", "ico", "psd", "avif"]),
    ("Videos", &["mp4", "mov", "mkv", "avi", "webm", "m4v", "wmv", "3gp", "mts", "m2ts", "flv"]),
    ("Audio", &["mp3", "wav", "flac", "m4a", "aac", "ogg", "opus", "wma", "aiff"]),
    ("Dokumente", &["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "txt", "md", "rtf", "epub", "csv", "pages", "key", "numbers"]),
    ("Code", &["rs", "py", "js", "ts", "tsx", "jsx", "c", "cpp", "h", "hpp", "cs", "java", "kt", "go", "rb", "php", "html", "css", "json", "toml", "yaml", "yml", "xml", "sh", "ps1", "bat", "lua", "swift", "dart", "sql", "ipynb"]),
    ("Archive", &["zip", "rar", "7z", "tar", "gz", "tgz", "xz", "bz2", "zst", "iso", "dmg", "img", "cab"]),
    ("Programme", &["exe", "msi", "dll", "sys", "apk", "appx", "msix", "so", "dylib", "bin", "jar"]),
    ("Sonstige", &[]),
];

fn cat_of(name: &str) -> usize {
    let e = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    CATS.iter().position(|(_, ex)| ex.contains(&e.as_str())).unwrap_or(CATS.len() - 1)
}

const AGES: [&str; 5] = ["Letzte 30 Tage", "1 bis 6 Monate", "6 bis 12 Monate", "1 bis 3 Jahre", "Älter als 3 Jahre"];

fn age_of(now: i64, mtime: i64) -> usize {
    let d = (now - mtime) / DAY;
    match d {
        ..=30 => 0,
        31..=182 => 1,
        183..=365 => 2,
        366..=1095 => 3,
        _ => 4,
    }
}

/// Kennzahlen für den aktuellen Ordner (bei jedem Wechsel neu, schnell genug für Millionen Knoten)
#[derive(Default)]
struct Stats {
    of: usize,
    cats: [(u64, u64); 8],
    ages: [(u64, u64); 5],
    largest: Vec<usize>,
    empty: Vec<usize>,
    /// Kandidaten für Duplikate: gleiche Größe (ab 64 KB)
    same_size: Vec<(u64, Vec<usize>)>,
    /// Downloads mit alten Dateien (Bytes älter als 30 Tage)
    old_downloads: Option<(usize, u64)>,
}

fn stats(t: &Tree, of: usize, downloads: Option<usize>) -> Stats {
    let now = chrono::Utc::now().timestamp();
    let mut s = Stats { of, ..Default::default() };
    let mut largest: Vec<(u64, usize)> = Vec::new();
    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut old_dl = 0u64;
    let mut stack = vec![of];
    while let Some(i) = stack.pop() {
        let n = &t.nodes[i];
        if n.is_dir {
            if n.files == 0 && i != of {
                s.empty.push(i);
                continue;
            }
            stack.extend(n.children.iter().copied());
            continue;
        }
        let c = cat_of(&n.name);
        s.cats[c].0 += n.size;
        s.cats[c].1 += 1;
        let a = age_of(now, n.mtime);
        s.ages[a].0 += n.size;
        s.ages[a].1 += 1;
        largest.push((n.size, i));
        if largest.len() > 4000 {
            largest.select_nth_unstable_by_key(1000, |x| std::cmp::Reverse(x.0));
            largest.truncate(1000);
        }
        if n.size >= 64 * 1024 {
            by_size.entry(n.size).or_default().push(i);
        }
        if let Some(d) = downloads {
            if a > 0 && t.is_under(i, d) {
                old_dl += n.size;
            }
        }
    }
    largest.sort_by_key(|x| std::cmp::Reverse(x.0));
    largest.truncate(1000);
    s.largest = largest.into_iter().map(|x| x.1).collect();
    s.empty.sort_by(|a, b| t.nodes[*a].name.to_lowercase().cmp(&t.nodes[*b].name.to_lowercase()));
    s.same_size = by_size.into_iter().filter(|(_, v)| v.len() > 1).collect();
    s.same_size.sort_by_key(|(sz, v)| std::cmp::Reverse(sz * (v.len() as u64 - 1)));
    if let Some(d) = downloads.filter(|d| t.is_under(*d, of)) {
        if old_dl >= 100 << 20 {
            s.old_downloads = Some((d, old_dl));
        }
    }
    s
}

struct DupGroup {
    size: u64,
    files: Vec<usize>,
}

/// Duplikate prüfen: gleiche Größe → gleicher Anfang (64 KB) → gleiche SHA-256-Prüfsumme des Inhalts
fn find_dups(cands: Vec<(u64, Vec<(usize, PathBuf)>)>, done: &AtomicU64, cancel: &AtomicBool) -> Vec<DupGroup> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let hash = |p: &Path, limit: Option<u64>| -> Option<[u8; 32]> {
        let mut f = std::fs::File::open(p).ok()?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut left = limit.unwrap_or(u64::MAX);
        while left > 0 {
            if cancel.load(Relaxed) {
                return None;
            }
            let want = buf.len().min(left as usize);
            let n = f.read(&mut buf[..want]).ok()?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            left -= n as u64;
        }
        Some(h.finalize().into())
    };
    let mut out: Vec<DupGroup> = cands
        .into_par_iter()
        .flat_map_iter(|(size, files)| {
            let mut res = Vec::new();
            if cancel.load(Relaxed) {
                return res;
            }
            let mut head: HashMap<[u8; 32], Vec<(usize, PathBuf)>> = HashMap::new();
            for (i, p) in files {
                if let Some(h) = hash(&p, Some(64 * 1024)) {
                    head.entry(h).or_default().push((i, p));
                }
            }
            for (_, v) in head.into_iter().filter(|(_, v)| v.len() > 1) {
                let mut full: HashMap<[u8; 32], Vec<usize>> = HashMap::new();
                for (i, p) in v {
                    let h = if size <= 64 * 1024 { Some([0; 32]) } else { hash(&p, None) };
                    if let Some(h) = h {
                        full.entry(h).or_default().push(i);
                    }
                }
                res.extend(full.into_values().filter(|v| v.len() > 1).map(|files| DupGroup { size, files }));
            }
            done.fetch_add(1, Relaxed);
            res
        })
        .collect();
    out.sort_by_key(|g| std::cmp::Reverse(g.size * (g.files.len() as u64 - 1)));
    out
}

// ───────────────────────────── Ansicht ─────────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum View {
    Content,
    Largest,
    Types,
    Age,
    Dups,
    Empty,
}

#[derive(Clone, Copy, PartialEq)]
enum Chart {
    Rings,
    Tiles,
}

pub enum AnalyzeOut {
    /// Ordner in Foldex öffnen bzw. Datei im Ordner zeigen
    Reveal(PathBuf),
    OpenFile(PathBuf),
}

struct Scan {
    pr: Arc<Progress>,
    rx: mpsc::Receiver<Raw>,
    started: Instant,
}

struct Dups {
    rx: Option<mpsc::Receiver<Vec<DupGroup>>>,
    done: Arc<AtomicU64>,
    total: u64,
    cancel: Arc<AtomicBool>,
    groups: Vec<DupGroup>,
    of: usize,
}

pub struct Analyzer {
    pub root: PathBuf,
    scan: Option<Scan>,
    tree: Option<Tree>,
    took: Duration,
    cur: usize,
    stats: Stats,
    view: View,
    chart: Chart,
    hover: Option<usize>,
    dups: Option<Dups>,
    /// Löschen in den Papierkorb: bestätigen, dann im Hintergrund
    confirm: Option<Vec<usize>>,
    deleting: Option<mpsc::Receiver<(Vec<usize>, Result<(), String>)>>,
    note: Option<(String, Instant)>,
    downloads: Option<usize>,
    /// Wünsche aus der Liste (erst nach dem Zeichnen umgesetzt)
    pending_cur: Option<usize>,
    pending_confirm: Option<Vec<usize>>,
    /// Segment unter dem Zeiger im Diagramm (hebt die Zeile in der Liste hervor)
    chart_hover: Option<usize>,
}

impl Analyzer {
    pub fn new(root: PathBuf, ctx: &egui::Context) -> Analyzer {
        let mut a = Analyzer { root, scan: None, tree: None, took: Duration::ZERO, cur: 0, stats: Stats::default(), view: View::Content, chart: Chart::Rings, hover: None, dups: None, confirm: None, deleting: None, note: None, downloads: None, pending_cur: None, pending_confirm: None, chart_hover: None };
        a.rescan(ctx);
        // nur für Bildschirmfotos: FOLDEX_SHOT_ANALYZE=tiles|types|age|largest
        if std::env::var_os("FOLDEX_SHOT").is_some() {
            match std::env::var("FOLDEX_SHOT_ANALYZE").as_deref() {
                Ok("tiles") => a.chart = Chart::Tiles,
                Ok("types") => a.view = View::Types,
                Ok("age") => a.view = View::Age,
                Ok("largest") => a.view = View::Largest,
                _ => {}
            }
        }
        a
    }

    pub fn title(&self) -> String {
        let n = self.root.file_name().map_or_else(|| self.root.display().to_string(), |n| n.to_string_lossy().into_owned());
        format!("{}: {n}", crate::i18n::tr("Analyse"))
    }

    fn rescan(&mut self, ctx: &egui::Context) {
        let pr = Arc::new(Progress { files: AtomicU64::new(0), bytes: AtomicU64::new(0), cancel: AtomicBool::new(false), at: Mutex::new(String::new()) });
        let (tx, rx) = mpsc::channel();
        let (p2, root, c) = (pr.clone(), self.root.clone(), ctx.clone());
        std::thread::spawn(move || {
            let name = root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned());
            let raw = scan_dir(&root, name, &p2);
            let _ = tx.send(raw);
            c.request_repaint();
        });
        self.scan = Some(Scan { pr, rx, started: Instant::now() });
        self.dups = None;
    }

    /// Einen Ordner höher: innerhalb des Scans sofort, am oberen Ende wird der übergeordnete Ordner gescannt
    fn go_up(&mut self, ctx: &egui::Context) {
        if let Some(p) = self.tree.as_ref().map(|t| t.nodes[self.cur].parent).filter(|p| *p != NONE) {
            self.set_cur(p);
        } else if let Some(par) = self.root.parent().map(Path::to_path_buf) {
            self.change_root(par, ctx);
        }
    }

    fn can_go_up(&self) -> bool {
        self.tree.as_ref().is_some_and(|t| t.nodes[self.cur].parent != NONE) || self.root.parent().is_some()
    }

    /// Anderen Ordner analysieren (neuer Scan)
    fn change_root(&mut self, root: PathBuf, ctx: &egui::Context) {
        if let Some(s) = &self.scan {
            s.pr.cancel.store(true, Relaxed);
        }
        self.root = root;
        self.tree = None;
        self.cur = 0;
        self.stats = Stats::default();
        self.hover = None;
        self.chart_hover = None;
        self.confirm = None;
        self.downloads = None;
        self.rescan(ctx);
    }

    fn set_cur(&mut self, i: usize) {
        self.cur = i;
        self.hover = None;
        if let Some(t) = &self.tree {
            self.stats = stats(t, i, self.downloads);
        }
        if self.dups.as_ref().is_some_and(|d| d.of != i) {
            self.dups = None;
        }
    }

    fn note(&mut self, s: impl Into<String>) {
        self.note = Some((s.into(), Instant::now()));
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, th: &Theme) -> Option<AnalyzeOut> {
        let ctx = ui.ctx().clone();
        let mut out = None;
        let rect = ui.available_rect_before_wrap();
        ui.painter().rect_filled(rect, 0.0, th.bg);
        // Scan fertig?
        if let Some(s) = &self.scan {
            if let Ok(raw) = s.rx.try_recv() {
                self.took = s.started.elapsed();
                let t = Tree::from_raw(raw);
                let dl = dirs::download_dir().and_then(|d| {
                    let rel = d.strip_prefix(&self.root).ok()?;
                    let mut i = 0;
                    for c in rel.components() {
                        let n = c.as_os_str().to_string_lossy();
                        i = *t.nodes[i].children.iter().find(|k| t.nodes[**k].name == n)?;
                    }
                    Some(i)
                });
                self.downloads = dl;
                self.tree = Some(t);
                self.scan = None;
                self.set_cur(0);
            } else {
                ctx.request_repaint_after(Duration::from_millis(120));
            }
        }
        // Löschen fertig?
        if let Some(rx) = &self.deleting {
            if let Ok((ids, r)) = rx.try_recv() {
                self.deleting = None;
                match r {
                    Ok(()) => {
                        let freed: u64 = self.tree.as_ref().map_or(0, |t| ids.iter().map(|i| t.nodes[*i].size).sum());
                        if let Some(t) = &mut self.tree {
                            for i in &ids {
                                t.remove(*i);
                            }
                        }
                        if let Some(d) = &mut self.dups {
                            for g in &mut d.groups {
                                g.files.retain(|f| !ids.contains(f));
                            }
                            d.groups.retain(|g| g.files.len() > 1);
                        }
                        let c = self.cur;
                        let c = if self.tree.as_ref().is_some_and(|t| t.nodes[c].parent == NONE && c != 0) { 0 } else { c };
                        self.set_cur(c);
                        self.note(format!("{} {}", fmt_size(freed), crate::i18n::pick("in den Papierkorb verschoben", "moved to the Recycle Bin")));
                    }
                    Err(e) => self.note(e),
                }
            }
        }
        // Duplikate fertig?
        if let Some(d) = &mut self.dups {
            if let Some(Ok(g)) = d.rx.as_ref().map(|r| r.try_recv()) {
                d.groups = g;
                d.rx = None;
            } else if d.rx.is_some() {
                ctx.request_repaint_after(Duration::from_millis(150));
            }
        }
        let tight = rect.width() < 600.0;
        let inner = if tight { rect.shrink2(vec2(10.0, 8.0)) } else { rect.shrink2(vec2(18.0, 14.0)) };
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)));
        ui.set_clip_rect(rect.intersect(ui.clip_rect()));
        self.header(&mut ui, th, &ctx);
        ui.add_space(if tight { 8.0 } else { 12.0 });
        if self.tree.is_none() {
            self.scanning_ui(&mut ui, th);
            return None;
        }
        // Tasten: Rücktaste = nach oben, F5 = neu scannen, Entf = markiertes in den Papierkorb
        let (back, f5) = ctx.input(|i| (i.key_pressed(egui::Key::Backspace) || (i.modifiers.alt && i.key_pressed(egui::Key::ArrowUp)), i.key_pressed(egui::Key::F5)));
        if !ctx.wants_keyboard_input() {
            if back {
                self.go_up(&ctx);
            }
            if f5 {
                self.rescan(&ctx);
            }
        }
        self.views_ui(&mut ui, th);
        let body = ui.available_rect_before_wrap();
        let narrow = body.width() < 760.0;
        let side_w = if narrow { body.width() } else { (body.width() * 0.36).clamp(300.0, 440.0) };
        let (side, chart) = if narrow {
            // schmal (Handy): Diagramm oben, nie höher als breit, darunter die Liste
            let h = (body.height() * 0.42).min(body.width() * 0.9).max(200.0);
            (Rect::from_min_max(pos2(body.left(), body.top() + h + 10.0), body.max), Rect::from_min_size(body.min, vec2(body.width(), h)))
        } else {
            (Rect::from_min_size(body.min, vec2(side_w, body.height())), Rect::from_min_max(pos2(body.left() + side_w + 16.0, body.top()), body.max))
        };
        let mut su = ui.new_child(egui::UiBuilder::new().max_rect(side).layout(egui::Layout::top_down(egui::Align::Min)));
        su.set_clip_rect(side.intersect(rect));
        if let Some(o) = self.side_ui(&mut su, th) {
            out = Some(o);
        }
        if let Some(o) = self.chart_ui(&mut ui, th, chart) {
            out = Some(o);
        }
        self.confirm_ui(&ctx, th);
        if let Some((n, t)) = &self.note {
            if t.elapsed() < Duration::from_secs(4) {
                let g = ui.painter().layout_no_wrap(n.clone(), FontId::proportional(13.0), th.text);
                let r = Rect::from_center_size(pos2(rect.center().x, rect.bottom() - 34.0), g.size() + vec2(28.0, 16.0));
                ui.painter().rect(r, ui::rad(10.0), th.panel, Stroke::new(1.0, th.line));
                ui.painter().galley(r.center() - g.size() / 2.0, g, th.text);
                ctx.request_repaint_after(Duration::from_millis(500));
            } else {
                self.note = None;
            }
        }
        out
    }

    fn header(&mut self, ui: &mut egui::Ui, th: &Theme, ctx: &egui::Context) {
        let w = ui.available_width();
        let tight = w < 600.0;
        let h = if cfg!(target_os = "android") { 42.0 } else { 34.0 };
        // Zeile 1: nach oben · Pfad · Aktionen (wie die Adressleiste im Explorer)
        let (hr, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
        let mut row = ui.new_child(egui::UiBuilder::new().max_rect(hr).layout(egui::Layout::left_to_right(egui::Align::Center)));
        row.spacing_mut().item_spacing.x = 4.0;
        let up = self.can_go_up();
        if ui::tool_btn(&mut row, th, Ic::Up, "Übergeordneter Ordner (Alt+↑)", up, false).clicked() {
            self.go_up(ctx);
        }
        let mut right = ui.new_child(egui::UiBuilder::new().max_rect(hr).layout(egui::Layout::right_to_left(egui::Align::Center)));
        right.spacing_mut().item_spacing.x = 2.0;
        if self.scan.is_some() {
            if ui::tool_btn(&mut right, th, Ic::Close, "Scan abbrechen", true, false).clicked() {
                if let Some(s) = &self.scan {
                    s.pr.cancel.store(true, Relaxed);
                }
            }
        } else {
            if ui::tool_btn(&mut right, th, Ic::Refresh, "Neu scannen (F5)", true, false).clicked() {
                self.rescan(ctx);
            }
            if self.tree.is_some() && ui::tool_btn(&mut right, th, Ic::Download, "Als CSV speichern", true, false).clicked() {
                match self.export_csv() {
                    Ok(p) => self.note(format!("{}: {}", crate::i18n::pick("Gespeichert", "Saved"), p.display())),
                    Err(e) => self.note(e),
                }
            }
            if !cfg!(target_os = "android") && ui::tool_btn(&mut right, th, Ic::Open, "Anderen Ordner analysieren …", true, false).clicked() {
                if let Some(d) = rfd::FileDialog::new().set_directory(&self.root).pick_folder() {
                    self.change_root(d, ctx);
                }
            }
        }
        let left = row.min_rect().right() + 4.0;
        let rgt = right.min_rect().left() - 6.0;
        let bar = Rect::from_min_max(pos2(left, hr.top() + 1.0), pos2(rgt.max(left + 40.0), hr.bottom() - 1.0));
        self.path_bar(ui, th, bar, ctx);
        // Zeile 2: Größe groß, Rest ruhig daneben
        ui.add_space(if tight { 8.0 } else { 12.0 });
        let (sr, _) = ui.allocate_exact_size(vec2(w, if tight { 40.0 } else { 30.0 }), Sense::hover());
        match &self.tree {
            Some(t) => {
                let n = &t.nodes[self.cur];
                let big = fmt_size(n.size);
                let g = ui.painter().layout_no_wrap(big, FontId::proportional(if tight { 20.0 } else { 22.0 }), th.text);
                let gw = g.size().x;
                let mut parts = vec![
                    format!("{} {}", fmt_count(n.files), crate::i18n::pick("Dateien", "files")),
                    format!("{} {}", fmt_count(n.dirs), crate::i18n::pick("Ordner", "folders")),
                ];
                if let Ok(free) = fs4::available_space(&self.root) {
                    parts.push(format!("{} {}", fmt_size(free), crate::i18n::pick("frei", "free")));
                }
                parts.push(format!("{:.1} s", self.took.as_secs_f32()));
                let meta = parts.join("  ·  ");
                if tight {
                    // Handy: zwei Zeilen
                    ui.painter().galley(pos2(sr.left(), sr.top()), g, th.text);
                    ui::paint_text(ui, sr.left(), sr.bottom() - 7.0, &meta, 12.0, th.sub, sr.width(), false);
                } else {
                    ui.painter().galley(pos2(sr.left(), sr.center().y - 14.0), g, th.text);
                    ui::paint_text(ui, sr.left() + gw + 14.0, sr.center().y + 2.0, &meta, 12.5, th.sub, sr.width() - gw - 14.0, false);
                }
            }
            None => {
                ui::paint_text(ui, sr.left(), sr.center().y, crate::i18n::tr("Wird gescannt …"), 13.0, th.sub, sr.width(), false);
            }
        }
    }

    /// Pfad als Feld mit anklickbaren Teilen: Teile über dem gescannten Ordner scannen dort neu,
    /// Teile darunter springen sofort. Lange Namen enden mit „…“, bei Platzmangel fallen vorne Teile weg.
    fn path_bar(&mut self, ui: &mut egui::Ui, th: &Theme, bar: Rect, ctx: &egui::Context) {
        enum Seg {
            Path(PathBuf),
            Node(usize),
        }
        ui.painter().rect(bar, ui::rad(6.0), th.field, Stroke::new(1.0, th.line));
        let mut segs: Vec<(String, Seg)> = Vec::new();
        for a in self.root.ancestors().skip(1).collect::<Vec<_>>().into_iter().rev() {
            let name = a.file_name().map_or_else(|| a.display().to_string().trim_end_matches(['\\', '/']).to_string(), |n| n.to_string_lossy().into_owned());
            if !name.is_empty() {
                segs.push((name, Seg::Path(a.to_path_buf())));
            }
        }
        let root_name = self.root.file_name().map_or_else(|| self.root.display().to_string().trim_end_matches(['\\', '/']).to_string(), |n| n.to_string_lossy().into_owned());
        let mut chain = Vec::new();
        if let Some(t) = &self.tree {
            let mut i = self.cur;
            while i != NONE {
                chain.push(i);
                i = t.nodes[i].parent;
            }
            chain.reverse();
            for &n in &chain {
                segs.push((if n == 0 { root_name.clone() } else { t.nodes[n].name.clone() }, Seg::Node(n)));
            }
        } else {
            segs.push((root_name, Seg::Node(0)));
        }
        let font = FontId::proportional(13.0);
        let maxw = 170.0;
        let widths: Vec<f32> = segs.iter().map(|(n, _)| ui.painter().layout_no_wrap(n.clone(), font.clone(), th.text).size().x.min(maxw)).collect();
        let sep = 16.0;
        let avail = bar.width() - 20.0;
        // so viele Teile von hinten, wie hineinpassen (der letzte immer, notfalls gekürzt)
        let mut first = segs.len() - 1;
        let mut used = widths[first];
        while avail > 140.0 && first > 0 && used + sep + widths[first - 1] + 28.0 <= avail {
            first -= 1;
            used += sep + widths[first];
        }
        let mut x = bar.left() + 10.0;
        let cy = bar.center().y;
        if first > 0 && avail > 140.0 {
            ui.painter().text(pos2(x, cy), Align2::LEFT_CENTER, "…", font.clone(), th.sub);
            x += 14.0;
            ui::paint_chevron(ui.painter(), pos2(x + 3.0, cy), th.sub);
            x += 12.0;
        }
        let last = segs.len() - 1;
        let mut go: Option<&Seg> = None;
        for k in first..segs.len() {
            let w = if k == last { (bar.right() - 8.0 - x).max(20.0).min(widths[k].max(20.0)) } else { widths[k] };
            let r = Rect::from_min_size(pos2(x - 4.0, bar.top() + 3.0), vec2(w + 8.0, bar.height() - 6.0));
            let resp = ui.interact(r, ui.id().with(("an_seg", k)), Sense::click());
            if resp.hovered() && k != last {
                ui.painter().rect_filled(r, ui::rad(4.0), th.hover);
            }
            ui::paint_text(ui, x, cy, &segs[k].0, 13.0, if k == last { th.text } else { th.sub }, w + 1.0, false);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && k != last {
                go = Some(&segs[k].1);
            }
            x += w;
            if k != last {
                ui::paint_chevron(ui.painter(), pos2(x + sep / 2.0, cy), th.sub);
                x += sep;
            }
        }
        match go {
            Some(Seg::Node(n)) => {
                let n = *n;
                self.set_cur(n);
            }
            Some(Seg::Path(p)) => {
                let p = p.clone();
                self.change_root(p, ctx);
            }
            None => {}
        }
    }

    fn scanning_ui(&mut self, ui: &mut egui::Ui, th: &Theme) {
        let Some(s) = &self.scan else { return };
        let r = ui.available_rect_before_wrap();
        let c = r.center() - vec2(0.0, 30.0);
        // ruhig drehender Ring
        let t = s.started.elapsed().as_secs_f32();
        let p = ui.painter();
        p.circle_stroke(c, 70.0, Stroke::new(10.0, th.field));
        let a0 = t * 2.4;
        let pts: Vec<Pos2> = (0..=40).map(|k| {
            let a = a0 + k as f32 / 40.0 * 1.7;
            c + vec2(a.cos(), a.sin()) * 70.0
        }).collect();
        p.add(egui::Shape::line(pts, Stroke::new(10.0, th.accent)));
        p.text(c - vec2(0.0, 8.0), Align2::CENTER_CENTER, fmt_size(s.pr.bytes.load(Relaxed)), FontId::proportional(24.0), th.text);
        p.text(c + vec2(0.0, 18.0), Align2::CENTER_CENTER, format!("{} {}", fmt_count(s.pr.files.load(Relaxed)), crate::i18n::pick("Dateien", "files")), FontId::proportional(12.5), th.sub);
        let at = s.pr.at.lock().map(|a| a.clone()).unwrap_or_default();
        let g = ui.painter().layout(at, FontId::proportional(12.0), th.sub, r.width() - 80.0);
        ui.painter().galley(pos2(r.center().x - g.size().x / 2.0, c.y + 100.0), g, th.sub);
        ui.ctx().request_repaint();
    }

    /// Ansichten über die ganze Breite
    fn views_ui(&mut self, ui: &mut egui::Ui, th: &Theme) {
        // Ansichten als Reiter mit Unterstrich (auf schmalen Bildschirmen seitlich wischbar)
        let tab_h = if cfg!(target_os = "android") { 40.0 } else { 32.0 };
        egui::ScrollArea::horizontal().id_salt("an_views").scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (v, l) in [(View::Content, "Inhalt"), (View::Largest, "Größte Dateien"), (View::Types, "Dateitypen"), (View::Age, "Alter"), (View::Dups, "Duplikate"), (View::Empty, "Leere Ordner")] {
                    let on = self.view == v;
                    let label = crate::i18n::tr(l);
                    let tw = ui.painter().layout_no_wrap(label.to_string(), FontId::proportional(13.0), th.text).size().x;
                    let (r, resp) = ui.allocate_exact_size(vec2(tw + 20.0, tab_h), Sense::click());
                    if resp.hovered() && !on {
                        ui.painter().rect_filled(r.shrink2(vec2(0.0, 3.0)), ui::rad(6.0), th.hover);
                    }
                    ui.painter().text(r.center() - vec2(0.0, 1.0), Align2::CENTER_CENTER, label, FontId::proportional(13.0), if on { th.text } else { th.sub });
                    if on {
                        ui.painter().rect_filled(Rect::from_min_size(pos2(r.left() + 8.0, r.bottom() - 2.0), vec2(r.width() - 16.0, 2.0)), 1.0, th.accent);
                    }
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.view = v;
                    }
                }
            });
        });
        let lr = ui.available_rect_before_wrap();
        ui.painter().line_segment([pos2(lr.left(), lr.top()), pos2(lr.right(), lr.top())], Stroke::new(1.0, th.line));
        ui.add_space(8.0);
    }

    // ── linke Spalte: Ansichten ──

    fn side_ui(&mut self, ui: &mut egui::Ui, th: &Theme) -> Option<AnalyzeOut> {
        let mut out = None;

        if self.view == View::Dups {
            return self.dups_ui(ui, th);
        }
        if let Some((d, old)) = self.stats.old_downloads {
            let txt = format!("{}: {} {}", crate::i18n::pick("Downloads", "Downloads"), fmt_size(old), crate::i18n::pick("älter als 30 Tage", "older than 30 days"));
            let r = egui::Frame::none().fill(th.field).stroke(Stroke::new(1.0, th.line)).rounding(ui::rad(8.0)).inner_margin(egui::Margin::symmetric(10.0, 7.0)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(egui::RichText::new(txt).size(12.0).color(th.text)).truncate());
            });
            if r.response.interact(Sense::click()).on_hover_text(crate::i18n::tr("Downloads ansehen")).clicked() {
                self.set_cur(d);
                self.view = View::Largest;
            }
            ui.add_space(6.0);
        }
        let t = self.tree.as_ref()?;
        let total = t.nodes[self.cur].size.max(1);
        let rows: Vec<Row> = match self.view {
            View::Content => t.nodes[self.cur].children.iter().map(|&c| Row::node(t, c, total, color_for(t, self.cur, c, th))).collect(),
            View::Largest => self.stats.largest.iter().map(|&c| Row::file(t, &self.root, c, total, th)).collect(),
            View::Empty => self.stats.empty.iter().map(|&c| Row::file(t, &self.root, c, total, th)).collect(),
            View::Types => {
                let sum = self.stats.cats.iter().map(|c| c.0).sum::<u64>().max(1);
                let mut v: Vec<Row> = CATS.iter().enumerate().filter(|(i, _)| self.stats.cats[*i].1 > 0).map(|(i, (n, _))| Row::plain(crate::i18n::tr(n), self.stats.cats[i].0, sum, self.stats.cats[i].1, cat_color(i))).collect();
                v.sort_by_key(|r| std::cmp::Reverse(r.size));
                v
            }
            View::Age => {
                let sum = self.stats.ages.iter().map(|c| c.0).sum::<u64>().max(1);
                AGES.iter().enumerate().map(|(i, n)| Row::plain(crate::i18n::tr(n), self.stats.ages[i].0, sum, self.stats.ages[i].1, age_color(i, th))).collect()
            }
            View::Dups => Vec::new(),
        };
        if self.view == View::Empty && !rows.is_empty() {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("{} {}", rows.len(), crate::i18n::pick("leere Ordner", "empty folders"))).size(12.5).color(th.sub));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui::cmd_btn(ui, th, Some(Ic::Trash), "Alle in den Papierkorb", true, false).clicked() {
                        self.confirm = Some(self.stats.empty.clone());
                    }
                });
            });
            ui.add_space(4.0);
        }
        if rows.is_empty() {
            ui.add_space(20.0);
            ui.label(egui::RichText::new(crate::i18n::tr("Hier gibt es nichts zu zeigen.")).size(13.0).color(th.sub));
            return None;
        }
        let row_h = if cfg!(target_os = "android") { 48.0 } else { 40.0 };
        let mut hover = None;
        egui::ScrollArea::vertical().id_salt(("an_rows", self.view as u8)).auto_shrink([false, false]).show_rows(ui, row_h, rows.len(), |ui, range| {
            for r in &rows[range] {
                let (rr, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                let hot = resp.hovered() || (r.id.is_some() && r.id == self.hover);
                if hot {
                    ui.painter().rect_filled(rr, ui::rad(8.0), th.hover);
                }
                if resp.hovered() {
                    hover = r.id;
                }
                let p = ui.painter();
                p.rect_filled(Rect::from_center_size(pos2(rr.left() + 12.0, rr.top() + 15.0), vec2(8.0, 8.0)), 2.0, r.color);
                let right = fmt_size(r.size);
                let rw = p.layout_no_wrap(right.clone(), FontId::proportional(12.5), th.text).size().x;
                ui::paint_text(ui, rr.left() + 24.0, rr.top() + 15.0, &r.name, 13.0, th.text, rr.width() - 24.0 - rw - 18.0, false);
                p.text(pos2(rr.right() - 8.0, rr.top() + 15.0), Align2::RIGHT_CENTER, right, FontId::proportional(12.5), th.text);
                // zweite Zeile: Anteil als Balken, dahinter Anzahl bzw. Ort
                let bar = Rect::from_min_size(pos2(rr.left() + 24.0, rr.top() + 27.0), vec2((rr.width() - 32.0) * 0.42, 4.0));
                p.rect_filled(bar, 2.0, th.field);
                p.rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * r.frac.clamp(0.0, 1.0), 4.0)), 2.0, r.color);
                ui::paint_text(ui, bar.right() + 10.0, bar.center().y, &r.meta, 11.0, th.sub, rr.right() - bar.right() - 18.0, false);
                if let Some(id) = r.id {
                    let is_dir = t.nodes[id].is_dir;
                    let tap = cfg!(target_os = "android") && resp.clicked();
                    if resp.double_clicked() || tap || (resp.clicked() && is_dir && self.view == View::Content) {
                        if is_dir && self.view != View::Empty {
                            self.pending_cur = Some(id);
                        } else {
                            out = Some(if is_dir { AnalyzeOut::Reveal(t.path(&self.root, id)) } else { AnalyzeOut::OpenFile(t.path(&self.root, id)) });
                        }
                    }
                    let path = t.path(&self.root, id);
                    resp.context_menu(|ui| {
                        if ui::menu_entry(ui, Some(Ic::Open), if is_dir { "In Foldex öffnen" } else { "Öffnen" }, "", true, false) {
                            out = Some(if is_dir { AnalyzeOut::Reveal(path.clone()) } else { AnalyzeOut::OpenFile(path.clone()) });
                        }
                        if !is_dir && ui::menu_entry(ui, Some(Ic::Search), "Im Ordner zeigen", "", true, false) {
                            out = Some(AnalyzeOut::Reveal(path.parent().map_or_else(|| path.clone(), Path::to_path_buf)));
                        }
                        if ui::menu_entry(ui, Some(Ic::Copy), "Pfad kopieren", "", true, false) {
                            ui.ctx().copy_text(path.display().to_string());
                        }
                        ui.separator();
                        if ui::menu_entry(ui, Some(Ic::Trash), "In den Papierkorb", "Entf", true, false) {
                            self.pending_confirm = Some(vec![id]);
                        }
                    });
                    if resp.hovered() && ui.input(|i| i.key_pressed(egui::Key::Delete)) {
                        self.pending_confirm = Some(vec![id]);
                    }
                }
            }
        });
        if self.view == View::Content || self.view == View::Largest {
            self.hover = hover.or(self.chart_hover);
        }
        if let Some(c) = self.pending_cur.take() {
            self.set_cur(c);
        }
        if let Some(c) = self.pending_confirm.take() {
            self.confirm = Some(c);
        }
        out
    }

    fn dups_ui(&mut self, ui: &mut egui::Ui, th: &Theme) -> Option<AnalyzeOut> {
        let mut out = None;
        let t = self.tree.as_ref()?;
        let cands = self.stats.same_size.len();
        if self.dups.is_none() {
            ui.add_space(6.0);
            ui.label(egui::RichText::new(crate::i18n::tr("Findet Dateien mit genau gleichem Inhalt (ab 64 KB): erst nach Größe, dann per SHA-256-Prüfsumme.")).size(12.5).color(th.sub));
            ui.add_space(8.0);
            if ui::cmd_btn(ui, th, Some(Ic::Search), &format!("{} ({cands} {})", crate::i18n::tr("Duplikate suchen"), crate::i18n::pick("Gruppen gleicher Größe", "same-size groups")), cands > 0, false).clicked() {
                let list: Vec<(u64, Vec<(usize, PathBuf)>)> = self.stats.same_size.iter().map(|(s, v)| (*s, v.iter().map(|i| (*i, t.path(&self.root, *i))).collect())).collect();
                let (tx, rx) = mpsc::channel();
                let done = Arc::new(AtomicU64::new(0));
                let cancel = Arc::new(AtomicBool::new(false));
                let (d2, c2, ctx) = (done.clone(), cancel.clone(), ui.ctx().clone());
                let total = list.len() as u64;
                std::thread::spawn(move || {
                    let g = find_dups(list, &d2, &c2);
                    let _ = tx.send(g);
                    ctx.request_repaint();
                });
                self.dups = Some(Dups { rx: Some(rx), done, total, cancel, groups: Vec::new(), of: self.cur });
            }
            return None;
        }
        let d = self.dups.as_ref()?;
        if d.rx.is_some() {
            let k = d.done.load(Relaxed) as f32 / d.total.max(1) as f32;
            ui.add_space(6.0);
            ui.add(egui::ProgressBar::new(k).text(crate::i18n::tr("Inhalte werden verglichen …")));
            if ui.button(crate::i18n::tr("Abbrechen")).clicked() {
                d.cancel.store(true, Relaxed);
            }
            return None;
        }
        let waste: u64 = d.groups.iter().map(|g| g.size * (g.files.len() as u64 - 1)).sum();
        ui.label(egui::RichText::new(format!("{} {}  ·  {} {}", d.groups.len(), crate::i18n::pick("Gruppen", "groups"), fmt_size(waste), crate::i18n::pick("doppelt belegt", "wasted"))).size(13.0).strong().color(th.text));
        ui.add_space(4.0);
        // Ordner mit den meisten Duplikaten
        let mut by_dir: HashMap<usize, u64> = HashMap::new();
        for g in &d.groups {
            for f in g.files.iter().skip(1) {
                *by_dir.entry(t.nodes[*f].parent).or_default() += g.size;
            }
        }
        let mut top: Vec<(usize, u64)> = by_dir.into_iter().collect();
        top.sort_by_key(|x| std::cmp::Reverse(x.1));
        if !top.is_empty() {
            ui.label(egui::RichText::new(crate::i18n::tr("Ordner mit den meisten Duplikaten")).size(12.0).color(th.sub));
            for (dir, b) in top.iter().take(3) {
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(egui::RichText::new(t.nodes[*dir].name.clone()).size(12.5)).truncate());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(egui::RichText::new(fmt_size(*b)).size(12.0).color(th.sub)));
                });
            }
            ui.add_space(6.0);
        }
        let mut del = None;
        egui::ScrollArea::vertical().id_salt("an_dups").auto_shrink([false, false]).show(ui, |ui| {
            for (gi, g) in d.groups.iter().enumerate().take(500) {
                egui::Frame::none().fill(th.field).rounding(ui::rad(8.0)).inner_margin(egui::Margin::same(8.0)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(egui::RichText::new(format!("{} × {}", g.files.len(), fmt_size(g.size))).size(12.5).strong());
                    for (k, f) in g.files.iter().enumerate() {
                        let p = t.path(&self.root, *f);
                        ui.horizontal(|ui| {
                            let r = ui.add(egui::Label::new(egui::RichText::new(p.display().to_string()).size(11.5).color(if k == 0 { th.text } else { th.sub })).truncate().sense(Sense::click()));
                            if r.double_clicked() {
                                out = Some(AnalyzeOut::Reveal(p.parent().map_or_else(|| p.clone(), Path::to_path_buf)));
                            }
                        });
                    }
                    if ui.small_button(crate::i18n::tr("Kopien in den Papierkorb (erste behalten)")).clicked() {
                        del = Some(gi);
                    }
                });
                ui.add_space(6.0);
            }
        });
        if let Some(gi) = del {
            self.confirm = d.groups.get(gi).map(|g| g.files[1..].to_vec());
        }
        out
    }

    // ── rechts: Diagramm ──

    fn chart_ui(&mut self, ui: &mut egui::Ui, th: &Theme, r: Rect) -> Option<AnalyzeOut> {
        let t = self.tree.as_ref()?;
        // Umschalter Ringe / Kacheln oben rechts
        let sw_w = r.width().min(168.0);
        let sw = Rect::from_min_size(pos2(r.right() - sw_w, r.top()), vec2(sw_w, 28.0));
        ui.painter().rect(sw, ui::rad(7.0), th.field, Stroke::new(1.0, th.line));
        for (k, (c, l)) in [(Chart::Rings, "Ringe"), (Chart::Tiles, "Kacheln")].into_iter().enumerate() {
            let bw = (sw.width() - 4.0) / 2.0;
            let br = Rect::from_min_size(pos2(sw.left() + 2.0 + k as f32 * bw, sw.top() + 2.0), vec2(bw, 24.0));
            let resp = ui.interact(br, ui.id().with(("an_chart", k)), Sense::click());
            let on = self.chart == c;
            if on {
                ui.painter().rect(br, ui::rad(5.0), th.panel, Stroke::new(1.0, th.line));
            } else if resp.hovered() {
                ui.painter().rect_filled(br, ui::rad(5.0), th.hover);
            }
            ui.painter().text(br.center(), Align2::CENTER_CENTER, crate::i18n::tr(l), FontId::proportional(12.5), if on { th.text } else { th.sub });
            if resp.clicked() {
                self.chart = c;
            }
        }
        let area = Rect::from_min_max(pos2(r.left(), r.top() + 36.0), r.max);
        let mut go = None;
        let mut hov = None;
        match self.view {
            View::Types | View::Age => {
                let items: Vec<(String, u64, Color32)> = if self.view == View::Types {
                    CATS.iter().enumerate().filter(|(i, _)| self.stats.cats[*i].0 > 0).map(|(i, (n, _))| (crate::i18n::tr(n).to_string(), self.stats.cats[i].0, cat_color(i))).collect()
                } else {
                    AGES.iter().enumerate().map(|(i, n)| (crate::i18n::tr(n).to_string(), self.stats.ages[i].0, age_color(i, th))).collect()
                };
                donut(ui, th, area, &items, &fmt_size(t.nodes[self.cur].size), &t.nodes[self.cur].name);
            }
            _ => match self.chart {
                Chart::Rings => {
                    let (g, h) = sunburst(ui, th, area, t, self.cur, self.hover, &self.root);
                    go = g;
                    hov = h;
                }
                Chart::Tiles => {
                    let (g, h) = treemap(ui, th, area, t, self.cur, self.hover);
                    go = g;
                    hov = h;
                }
            },
        }
        let parent = t.nodes[self.cur].parent;
        let open = match go {
            Some(Go::Open(i)) => Some(t.path(&self.root, i)),
            _ => None,
        };
        self.chart_hover = hov;
        if hov.is_some() {
            self.hover = hov;
        }
        match go {
            Some(Go::Into(i)) => self.set_cur(i),
            Some(Go::Up) if parent != NONE => self.set_cur(parent),
            _ => {}
        }
        open.map(AnalyzeOut::OpenFile)
    }

    fn confirm_ui(&mut self, ctx: &egui::Context, th: &Theme) {
        let Some(ids) = self.confirm.clone() else { return };
        let Some(t) = &self.tree else { return };
        let size: u64 = ids.iter().map(|i| t.nodes[*i].size).sum();
        let first = ids.first().map(|i| t.nodes[*i].name.clone()).unwrap_or_default();
        let mut close = false;
        egui::Area::new(egui::Id::new("an_confirm")).order(egui::Order::Foreground).anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).fill(th.panel).rounding(ui::rad(14.0)).inner_margin(egui::Margin::same(18.0)).show(ui, |ui| {
                ui.set_width(380.0);
                ui.label(egui::RichText::new(crate::i18n::tr("In den Papierkorb verschieben?")).size(16.0).strong());
                ui.add_space(6.0);
                let what = if ids.len() == 1 { format!("„{first}“") } else { format!("{} {}", ids.len(), crate::i18n::pick("Elemente", "items")) };
                ui.label(egui::RichText::new(format!("{what}  ·  {}", fmt_size(size))).size(13.0).color(th.sub));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let del = egui::Button::new(egui::RichText::new(crate::i18n::tr("In den Papierkorb")).color(Color32::WHITE)).fill(th.danger).rounding(ui::rad(8.0));
                    if ui.add(del).clicked() {
                        let paths: Vec<PathBuf> = ids.iter().map(|i| t.path(&self.root, *i)).collect();
                        let (tx, rx) = mpsc::channel();
                        let (ids2, c) = (ids.clone(), ctx.clone());
                        std::thread::spawn(move || {
                            let r = crate::trashx::delete(&paths);
                            let _ = tx.send((ids2, r));
                            c.request_repaint();
                        });
                        self.deleting = Some(rx);
                        close = true;
                    }
                    if ui.button(crate::i18n::tr("Abbrechen")).clicked() {
                        close = true;
                    }
                });
            });
        });
        if close || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.confirm = None;
        }
    }

    fn export_csv(&self) -> Result<PathBuf, String> {
        let t = self.tree.as_ref().ok_or("Kein Ergebnis")?;
        let mut s = String::from("Pfad;Typ;Bytes;Dateien;Geändert\n");
        let mut stack = vec![self.cur];
        let mut n = 0;
        while let Some(i) = stack.pop() {
            let x = &t.nodes[i];
            if x.is_dir {
                stack.extend(x.children.iter().copied());
            }
            let when = chrono::DateTime::from_timestamp(x.mtime, 0).map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default();
            s.push_str(&format!("\"{}\";{};{};{};{}\n", t.path(&self.root, i).display().to_string().replace('"', "\"\""), if x.is_dir { "Ordner" } else { "Datei" }, x.size, x.files, when));
            n += 1;
            if n > 2_000_000 {
                break;
            }
        }
        let dir = dirs::download_dir().or_else(dirs::document_dir).unwrap_or_else(std::env::temp_dir);
        let name = format!("Foldex-Analyse-{}-{}.csv", t.nodes[self.cur].name.replace([':', '\\', '/'], "_"), chrono::Local::now().format("%Y-%m-%d_%H-%M"));
        let p = dir.join(name);
        std::fs::write(&p, s.as_bytes()).map_err(|e| e.to_string())?;
        Ok(p)
    }
}

struct Row {
    id: Option<usize>,
    name: String,
    size: u64,
    frac: f32,
    meta: String,
    color: Color32,
}

impl Row {
    fn node(t: &Tree, i: usize, total: u64, color: Color32) -> Row {
        let n = &t.nodes[i];
        let meta = if n.is_dir { format!("{}  ·  {} {}", fmt_pct(n.size as f64 / total as f64 * 100.0), fmt_count(n.files), crate::i18n::pick("Dateien", "files")) } else { fmt_pct(n.size as f64 / total as f64 * 100.0) };
        Row { id: Some(i), name: n.name.clone(), size: n.size, frac: n.size as f32 / total as f32, meta, color }
    }
    fn file(t: &Tree, root: &Path, i: usize, total: u64, th: &Theme) -> Row {
        let n = &t.nodes[i];
        let loc = t.path(root, n.parent).strip_prefix(root).map(|p| p.display().to_string()).unwrap_or_default();
        Row { id: Some(i), name: n.name.clone(), size: n.size, frac: n.size as f32 / total as f32, meta: if loc.is_empty() { "·".into() } else { loc }, color: if n.is_dir { th.sub } else { cat_color(cat_of(&n.name)) } }
    }
    fn plain(name: &str, size: u64, total: u64, count: u64, color: Color32) -> Row {
        Row { id: None, name: name.to_string(), size, frac: size as f32 / total as f32, meta: format!("{}  ·  {} {}", fmt_pct(size as f64 / total as f64 * 100.0), fmt_count(count), crate::i18n::pick("Dateien", "files")), color }
    }
}

// ───────────────────────────── Diagramme ─────────────────────────────

enum Go {
    Into(usize),
    Up,
    Open(usize),
}

// gedämpfte, gut unterscheidbare Töne (keine Neonfarben)
const PALETTE: [(u8, u8, u8); 8] = [(84, 132, 196), (86, 158, 146), (196, 150, 84), (150, 118, 186), (184, 104, 112), (120, 156, 98), (102, 146, 178), (164, 124, 96)];

fn palette(k: usize) -> Color32 {
    let (r, g, b) = PALETTE[k % PALETTE.len()];
    Color32::from_rgb(r, g, b)
}

fn shade(c: Color32, depth: usize, dark: bool) -> Color32 {
    // tiefere Ringe: zur Hintergrundfarbe hin
    let k = (depth as f32 * 0.16).min(0.6);
    let to = if dark { 20.0 } else { 245.0 };
    let m = |x: u8| (x as f32 + (to - x as f32) * k) as u8;
    Color32::from_rgb(m(c.r()), m(c.g()), m(c.b()))
}

fn cat_color(i: usize) -> Color32 {
    [palette(0), palette(4), palette(6), palette(1), palette(3), palette(5), palette(2), Color32::from_gray(140)][i.min(7)]
}

fn age_color(i: usize, th: &Theme) -> Color32 {
    let a = th.accent;
    let k = [0.0, 0.22, 0.42, 0.6, 0.75][i.min(4)];
    let to = if th.dark { 40.0 } else { 220.0 };
    let m = |x: u8| (x as f32 + (to - x as f32) * k) as u8;
    Color32::from_rgb(m(a.r()), m(a.g()), m(a.b()))
}

/// Farbe eines Eintrags: Farbe seines Zweigs unter `cur`, tiefer heller/dunkler
fn color_for(t: &Tree, cur: usize, i: usize, th: &Theme) -> Color32 {
    let mut depth = 0;
    let mut top = i;
    while t.nodes[top].parent != cur && t.nodes[top].parent != NONE {
        top = t.nodes[top].parent;
        depth += 1;
    }
    let k = t.nodes[cur].children.iter().position(|c| *c == top).unwrap_or(0);
    let base = if t.nodes[i].is_dir || depth > 0 { palette(k) } else { palette(k).gamma_multiply(0.85) };
    shade(base, depth, th.dark)
}

/// Ringsegment als Dreiecksnetz mit weicher Kante in Hintergrundfarbe (wirkt wie ein feiner Spalt)
fn sector(p: &egui::Painter, c: Pos2, r0: f32, r1: f32, a0: f32, a1: f32, fill: Color32, gap: Color32) {
    let n = (((a1 - a0) / 0.035).ceil() as usize).max(2);
    let mut mesh = egui::Mesh::default();
    for k in 0..=n {
        let a = a0 + (a1 - a0) * k as f32 / n as f32;
        let d = vec2(a.cos(), a.sin());
        mesh.colored_vertex(c + d * r0, fill);
        mesh.colored_vertex(c + d * r1, fill);
    }
    for k in 0..n as u32 {
        let b = k * 2;
        mesh.add_triangle(b, b + 1, b + 2);
        mesh.add_triangle(b + 1, b + 3, b + 2);
    }
    p.add(egui::Shape::mesh(mesh));
    let mut edge: Vec<Pos2> = (0..=n).map(|k| {
        let a = a0 + (a1 - a0) * k as f32 / n as f32;
        c + vec2(a.cos(), a.sin()) * r1
    }).collect();
    edge.extend((0..=n).rev().map(|k| {
        let a = a0 + (a1 - a0) * k as f32 / n as f32;
        c + vec2(a.cos(), a.sin()) * r0
    }));
    // sehr schmale Segmente ohne Kante (sonst nur noch Kante)
    let wpx = (a1 - a0) * r1;
    p.add(egui::Shape::closed_line(edge, Stroke::new(if wpx < 6.0 { 0.6 } else { 1.4 }, gap)));
}

fn sunburst(ui: &mut egui::Ui, th: &Theme, area: Rect, t: &Tree, cur: usize, hover: Option<usize>, _root: &Path) -> (Option<Go>, Option<usize>) {
    const DEPTH: usize = 4;
    let c = area.center();
    let rmax = (area.width().min(area.height()) / 2.0 - 12.0).max(60.0);
    let r_in = rmax * 0.34;
    let ring = (rmax - r_in) / DEPTH as f32;
    let total = t.nodes[cur].size.max(1) as f32;
    let p = ui.painter_at(area);
    // sanfter Lichthof hinter dem Diagramm
    p.circle_filled(c, rmax + 6.0, th.field.gamma_multiply(0.5));
    let mut segs: Vec<(usize, f32, f32, usize)> = Vec::new();
    let tau = std::f32::consts::TAU;
    // Breitensuche über die Ringe
    let mut level: Vec<(usize, f32, f32)> = vec![(cur, -tau / 4.0, -tau / 4.0 + tau)];
    for depth in 0..DEPTH {
        let mut next = Vec::new();
        for (n, a0, a1) in level {
            let span = a1 - a0;
            let size = t.nodes[n].size.max(1) as f32;
            let mut a = a0;
            for &ch in &t.nodes[n].children {
                let w = span * t.nodes[ch].size as f32 / size;
                // zu schmale Stücke weglassen (wirken nur als Rauschen)
                if w < 0.012 {
                    break;
                }
                segs.push((depth, a, a + w, ch));
                if t.nodes[ch].is_dir {
                    next.push((ch, a, a + w));
                }
                a += w;
            }
        }
        level = next;
    }
    let _ = total;
    // Zeiger: welches Segment?
    let ptr = ui.input(|i| i.pointer.hover_pos()).filter(|h| area.contains(*h));
    let mut hit = None;
    let mut center_hit = false;
    if let Some(h) = ptr {
        let d = h - c;
        let dist = d.length();
        if dist < r_in {
            center_hit = true;
        } else if dist < rmax {
            let depth = ((dist - r_in) / ring) as usize;
            let mut ang = d.y.atan2(d.x);
            while ang < -tau / 4.0 {
                ang += tau;
            }
            hit = segs.iter().find(|s| s.0 == depth && ang >= s.1 && ang < s.2).map(|s| s.3);
        }
    }
    let hl = hit.or(hover);
    for &(depth, a0, a1, n) in &segs {
        let mut col = color_for(t, cur, n, th);
        if let Some(h) = hl {
            if !(t.is_under(n, h) || t.is_under(h, n)) {
                col = col.gamma_multiply(0.35);
            }
        }
        let r0 = r_in + depth as f32 * ring + 1.0;
        let grow = if Some(n) == hl { 4.0 } else { 0.0 };
        sector(&p, c, r0, r0 + ring - 1.0 + grow, a0, a1, col, th.bg);
    }
    // Mitte: Größe und Name; Klick geht nach oben
    p.circle_filled(c, r_in - 2.0, if center_hit && t.nodes[cur].parent != NONE { th.hover } else { th.panel });
    let (big, small) = match hl {
        Some(h) => (fmt_size(t.nodes[h].size), t.nodes[h].name.clone()),
        None => (fmt_size(t.nodes[cur].size), t.nodes[cur].name.clone()),
    };
    let fs = (r_in * 0.36).clamp(16.0, 46.0);
    p.text(c - vec2(0.0, fs * 0.25), Align2::CENTER_CENTER, big, FontId::proportional(fs), th.text);
    // Name in der Mitte: eine Zeile, zu lang → „…“ (kein Umbruch Wort für Wort)
    let g = ui.fonts(|f| {
        let mut job = egui::text::LayoutJob::simple_singleline(small, FontId::proportional(12.5), th.sub);
        job.wrap = egui::text::TextWrapping::truncate_at_width(r_in * 1.6);
        f.layout_job(job)
    });
    p.galley(pos2(c.x - g.size().x / 2.0, c.y + fs * 0.45), g, th.sub);
    if center_hit && t.nodes[cur].parent != NONE {
        egui::show_tooltip_at_pointer(ui.ctx(), ui.layer_id(), ui.id().with("an_up"), |ui| {
            ui.label(crate::i18n::tr("Eine Ebene nach oben"));
        });
    }
    if let Some(h) = hit {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        let pct = t.nodes[h].size as f64 / t.nodes[cur].size.max(1) as f64 * 100.0;
        node_tip(ui, "an_tip", &t.nodes[h].name, &format!("{}  ·  {}", fmt_size(t.nodes[h].size), fmt_pct(pct)));
    }
    let resp = ui.interact(area, ui.id().with("an_sun"), Sense::click());
    let go = if resp.clicked() {
        if center_hit {
            Some(Go::Up)
        } else {
            hit.map(|h| if t.nodes[h].is_dir { Go::Into(h) } else { Go::Open(h) })
        }
    } else {
        None
    };
    (go, hit)
}

/// Kacheln (squarified treemap): zwei Ebenen, große Ordner zeigen ihren Inhalt
fn treemap(ui: &mut egui::Ui, th: &Theme, area: Rect, t: &Tree, cur: usize, hover: Option<usize>) -> (Option<Go>, Option<usize>) {
    let p = ui.painter_at(area);
    let mut tiles: Vec<(Rect, usize, usize)> = Vec::new();
    let kids: Vec<usize> = t.nodes[cur].children.iter().copied().filter(|c| t.nodes[*c].size > 0).take(400).collect();
    for (r, n) in squarify(&kids.iter().map(|c| t.nodes[*c].size as f64).collect::<Vec<_>>(), area).into_iter().zip(kids.iter()) {
        tiles.push((r, *n, 0));
        if t.nodes[*n].is_dir && r.width() > 110.0 && r.height() > 70.0 {
            let inner = Rect::from_min_max(pos2(r.left() + 3.0, r.top() + 22.0), pos2(r.right() - 3.0, r.bottom() - 3.0));
            let sub: Vec<usize> = t.nodes[*n].children.iter().copied().filter(|c| t.nodes[*c].size > 0).take(200).collect();
            for (sr, sn) in squarify(&sub.iter().map(|c| t.nodes[*c].size as f64).collect::<Vec<_>>(), inner).into_iter().zip(sub.iter()) {
                tiles.push((sr, *sn, 1));
            }
        }
    }
    let ptr = ui.input(|i| i.pointer.hover_pos()).filter(|h| area.contains(*h));
    let hit = ptr.and_then(|h| tiles.iter().rev().find(|x| x.0.contains(h)).map(|x| x.1));
    let hl = hit.or(hover);
    for (r, n, lvl) in &tiles {
        let mut col = color_for(t, cur, *n, th);
        if let Some(h) = hl {
            if !(t.is_under(*n, h) || t.is_under(h, *n)) {
                col = col.gamma_multiply(0.45);
            }
        }
        let rr = r.shrink(1.0);
        p.rect_filled(rr, ui::rad(if *lvl == 0 { 6.0 } else { 3.0 }), col);
        if Some(*n) == hl {
            p.rect_stroke(rr, ui::rad(6.0), Stroke::new(2.0, th.text));
        }
        if rr.width() > 60.0 && rr.height() > 20.0 {
            let ink = if (col.r() as u32 + col.g() as u32 + col.b() as u32) > 420 { Color32::from_gray(20) } else { Color32::WHITE };
            let top = *lvl == 0 && t.nodes[*n].is_dir && rr.height() > 70.0;
            let y = if top { rr.top() + 11.0 } else { rr.center().y };
            ui::paint_text(ui, rr.left() + 7.0, y, &format!("{}  {}", t.nodes[*n].name, fmt_size(t.nodes[*n].size)), 11.5, ink, rr.width() - 12.0, false);
        }
    }
    if let Some(h) = hit {
        node_tip(ui, "an_ttip", &t.nodes[h].name, &fmt_size(t.nodes[h].size));
    }
    let resp = ui.interact(area, ui.id().with("an_tree"), Sense::click());
    let go = if resp.clicked() {
        hit.map(|h| {
            // Klick auf eine innere Kachel öffnet deren Ordner (bzw. den äußeren)
            if t.nodes[h].is_dir {
                Go::Into(h)
            } else if t.nodes[h].parent != cur {
                Go::Into(t.nodes[h].parent)
            } else {
                Go::Open(h)
            }
        })
    } else {
        None
    };
    (go, hit)
}

/// Squarified-Treemap-Aufteilung (Bruls, Huizing, van Wijk); `sizes` absteigend sortiert
fn squarify(sizes: &[f64], r: Rect) -> Vec<Rect> {
    let total: f64 = sizes.iter().sum();
    if total <= 0.0 || r.width() < 1.0 || r.height() < 1.0 {
        return vec![Rect::NOTHING; sizes.len()];
    }
    let scale = (r.width() as f64 * r.height() as f64) / total;
    let areas: Vec<f64> = sizes.iter().map(|s| s * scale).collect();
    let mut out = Vec::with_capacity(sizes.len());
    let mut rest = r;
    let mut i = 0;
    while i < areas.len() {
        let short = rest.width().min(rest.height()) as f64;
        let worst = |row: &[f64]| {
            let s: f64 = row.iter().sum();
            let (mx, mn) = row.iter().fold((0f64, f64::MAX), |a, &x| (a.0.max(x), a.1.min(x)));
            ((short * short * mx) / (s * s)).max((s * s) / (short * short * mn))
        };
        let mut j = i + 1;
        while j < areas.len() && worst(&areas[i..=j]) <= worst(&areas[i..j]) {
            j += 1;
        }
        let row = &areas[i..j];
        let s: f64 = row.iter().sum();
        if rest.width() >= rest.height() {
            let w = (s / rest.height() as f64) as f32;
            let mut y = rest.top();
            for a in row {
                let h = (*a / w as f64) as f32;
                out.push(Rect::from_min_size(pos2(rest.left(), y), vec2(w, h)));
                y += h;
            }
            rest = Rect::from_min_max(pos2(rest.left() + w, rest.top()), rest.max);
        } else {
            let h = (s / rest.width() as f64) as f32;
            let mut x = rest.left();
            for a in row {
                let w = (*a / h as f64) as f32;
                out.push(Rect::from_min_size(pos2(x, rest.top()), vec2(w, h)));
                x += w;
            }
            rest = Rect::from_min_max(pos2(rest.left(), rest.top() + h), rest.max);
        }
        i = j;
    }
    out
}

/// Ring mit wenigen Anteilen (Dateitypen, Alter) und Legende
fn donut(ui: &mut egui::Ui, th: &Theme, area: Rect, items: &[(String, u64, Color32)], big: &str, small: &str) {
    let p = ui.painter_at(area);
    let c = area.center();
    let r1 = (area.width().min(area.height()) / 2.0 - 16.0).max(60.0);
    let r0 = r1 * 0.62;
    let total = items.iter().map(|i| i.1).sum::<u64>().max(1) as f32;
    let tau = std::f32::consts::TAU;
    let mut a = -tau / 4.0;
    let ptr = ui.input(|i| i.pointer.hover_pos());
    let mut hit = None;
    for (k, (_, s, col)) in items.iter().enumerate() {
        let w = tau * *s as f32 / total;
        if let Some(h) = ptr {
            let d = h - c;
            let mut ang = d.y.atan2(d.x);
            while ang < -tau / 4.0 {
                ang += tau;
            }
            if d.length() > r0 && d.length() < r1 && ang >= a && ang < a + w {
                hit = Some(k);
            }
        }
        sector(&p, c, r0, r1 + if hit == Some(k) { 5.0 } else { 0.0 }, a, a + w, *col, th.bg);
        a += w;
    }
    let (b, s) = match hit {
        Some(k) => (fmt_size(items[k].1), format!("{}  ·  {}", items[k].0, fmt_pct((items[k].1 as f32 / total * 100.0) as f64))),
        None => (big.to_string(), small.to_string()),
    };
    let fs = (r0 * 0.3).clamp(16.0, 40.0);
    p.text(c - vec2(0.0, fs * 0.25), Align2::CENTER_CENTER, b, FontId::proportional(fs), th.text);
    p.text(c + vec2(0.0, fs * 0.55), Align2::CENTER_CENTER, s, FontId::proportional(12.5), th.sub);
}

pub fn fmt_size(b: u64) -> String {
    crate::fsops::human(b)
}

fn fmt_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(if crate::i18n::english() { ',' } else { '.' });
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squarify_fills_area() {
        let r = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0));
        let v = squarify(&[50.0, 30.0, 10.0, 5.0, 5.0], r);
        let area: f32 = v.iter().map(|x| x.area()).sum();
        assert!((area - 120000.0).abs() < 50.0, "{area}");
        assert!(v.iter().all(|x| r.expand(0.5).contains_rect(*x)));
    }

    #[test]
    fn tree_sums_and_remove() {
        let raw = Raw { name: "r".into(), size: 30, mtime: 0, kids: Some(vec![
            Raw { name: "a".into(), size: 20, mtime: 0, kids: Some(vec![Raw { name: "x.jpg".into(), size: 20, mtime: 0, kids: None }]) },
            Raw { name: "b.txt".into(), size: 10, mtime: 0, kids: None },
        ]) };
        let mut t = Tree::from_raw(raw);
        assert_eq!(t.nodes[0].files, 2);
        assert_eq!(t.nodes[0].dirs, 1);
        let a = t.nodes[0].children[0];
        assert_eq!(t.nodes[a].name, "a");
        t.remove(a);
        assert_eq!(t.nodes[0].size, 10);
        assert_eq!(t.nodes[0].files, 1);
        assert_eq!(t.path(Path::new("/r"), t.nodes[0].children[0]), PathBuf::from("/r/b.txt"));
    }
}

/// Prozent mit Dezimalkomma im Deutschen
fn fmt_pct(v: f64) -> String {
    let s = format!("{v:.1} %");
    if crate::i18n::english() { s } else { s.replace('.', ",") }
}

/// Tooltip über einem Segment: Name (zu lang → „…“) und eine Detailzeile, ohne Zeilenumbrüche –
/// auch am Bildschirmrand, wo egui den Tooltip sonst schmal quetscht
fn node_tip(ui: &egui::Ui, id: &str, name: &str, detail: &str) {
    let Some(ptr) = ui.ctx().pointer_hover_pos().or_else(|| ui.ctx().pointer_latest_pos()) else { return };
    let scr = ui.ctx().screen_rect();
    let max_w = (scr.width() - 24.0).clamp(120.0, 360.0);
    // Breite schätzen: rechts vom Finger, wenn Platz ist, sonst links davon
    let font = egui::TextStyle::Body.resolve(ui.style());
    let need = ui.fonts(|f| {
        let a = f.layout_no_wrap(name.to_string(), font.clone(), egui::Color32::WHITE).size().x;
        let b = f.layout_no_wrap(detail.to_string(), font.clone(), egui::Color32::WHITE).size().x;
        a.max(b)
    }).min(max_w) + 20.0;
    let right = ptr.x + 16.0 + need <= scr.right() - 6.0;
    let (pos, pivot) = if right { (ptr + vec2(16.0, 16.0), Align2::LEFT_TOP) } else { (pos2(ptr.x - 12.0, ptr.y + 16.0), Align2::RIGHT_TOP) };
    egui::Area::new(ui.id().with(id))
        .order(egui::Order::Tooltip)
        .fixed_pos(pos)
        .pivot(pivot)
        .interactable(false)
        .constrain(true)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_max_width(max_w);
                ui.add(egui::Label::new(egui::RichText::new(name).strong()).truncate());
                ui.add(egui::Label::new(detail).extend());
            });
        });
}
