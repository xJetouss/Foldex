//! Sprache der Oberfläche: Englisch (Standard) oder Deutsch.
//!
//! Die Texte im Code sind Deutsch. `tr()` liefert in Englisch die Übersetzung aus `i18n_en.tsv`
//! (eine Zeile je Text: Deutsch, Tab, Englisch); fehlt eine, bleibt der deutsche Text stehen.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        OnceLock,
    },
};

static ENGLISH: AtomicBool = AtomicBool::new(true);

/// Sprache festlegen: `"de"` = Deutsch, alles andere = Englisch.
pub fn set_lang(lang: &str) {
    ENGLISH.store(lang != "de", Relaxed);
}

pub fn english() -> bool {
    ENGLISH.load(Relaxed)
}

fn table() -> &'static HashMap<&'static str, &'static str> {
    static T: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    T.get_or_init(|| {
        include_str!("i18n_en.tsv")
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .filter(|(de, en)| !de.is_empty() && !en.is_empty())
            .collect()
    })
}

/// Text in der gewählten Sprache (Deutsch bleibt unverändert).
pub fn tr(s: &str) -> &str {
    if !english() {
        return s;
    }
    table().get(s).copied().unwrap_or(s)
}

/// Wie `tr`, für zusammengesetzte Texte: Deutsch oder Englisch je nach Sprache.
pub fn pick<'a>(de: &'a str, en: &'a str) -> &'a str {
    if english() {
        en
    } else {
        de
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_and_switch() {
        // jede Zeile hat genau einen Tab, nichts doppelt widersprüchlich
        let mut seen: HashMap<&str, &str> = HashMap::new();
        for l in include_str!("i18n_en.tsv").lines().filter(|l| !l.is_empty()) {
            let (de, en) = l.split_once('\t').unwrap_or_else(|| panic!("Zeile ohne Tab: {l}"));
            assert!(!en.contains('\t'), "{l}");
            if let Some(old) = seen.insert(de, en) {
                assert_eq!(old, en, "widersprüchliche Übersetzung für „{de}“");
            }
        }
        set_lang("en");
        assert_eq!(tr("Einstellungen"), "Settings");
        assert_eq!(tr("unbekannter Text"), "unbekannter Text");
        set_lang("de");
        assert_eq!(tr("Einstellungen"), "Einstellungen");
        set_lang("en");
    }
}
