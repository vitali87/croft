//! The computer's fonts. Looking them all up takes a while, so it is done on
//! a thread, and until then text is drawn with the files its font came from
//! the last time: the same font, so nothing moves when the rest is there.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use cosmic_text::FontSystem;
use cosmic_text::fontdb::{Database, Source};

/// The icons croft and many a shell prompt show, for a font that lacks them.
const SYMBOLS: &[u8] = include_bytes!("../assets/SymbolsNerdFontMono-Regular.ttf");
pub const SYMBOLS_FAMILY: &str = "Symbols Nerd Font Mono";

/// The fonts looked for, best first, when none is asked for: with the icons
/// croft shows, then each system's own.
const PREFERRED: [&str; 10] = [
    "JetBrainsMono Nerd Font Mono",
    "JetBrainsMono Nerd Font",
    "JetBrains Mono",
    "SF Mono",
    "Menlo",
    "Ubuntu Mono",
    "DejaVu Sans Mono",
    "Noto Sans Mono",
    "Liberation Mono",
    "FreeMono",
];

pub struct Fonts {
    pub system: FontSystem,
    /// The font of the text; empty for whatever the system has.
    pub family: String,
    /// Only the font of the text is there yet, and none for the characters it
    /// lacks.
    pub partial: bool,
}

impl Fonts {
    /// Every font of the computer, and the icons.
    pub fn all(wanted: Option<&str>) -> Self {
        let mut system = FontSystem::new();
        system.db_mut().load_font_source(symbols());
        let family = wanted
            .into_iter()
            .chain(PREFERRED)
            .find(|name| faces(system.db(), name).next().is_some())
            .unwrap_or_default()
            .to_string();
        if !family.is_empty() {
            system.db_mut().set_monospace_family(family.clone());
        }
        Self::opened(system, family, false)
    }

    /// The font the text had the last time, if the settings still name the
    /// same one and its files are still there.
    pub fn of_last_time(wanted: Option<&str>) -> Option<Self> {
        Self::remembered(&note()?, wanted)
    }

    fn remembered(note: &Path, wanted: Option<&str>) -> Option<Self> {
        let note: Note = serde_json::from_str(&std::fs::read_to_string(note).ok()?).ok()?;
        if note.wanted.as_deref() != wanted {
            return None;
        }
        let mut db = Database::new();
        for file in &note.files {
            db.load_font_file(file).ok()?;
        }
        faces(&db, &note.family).next()?;
        db.load_font_source(symbols());
        db.set_monospace_family(note.family.clone());
        let system = FontSystem::new_with_locale_and_db("en-US".to_string(), db);
        Some(Self::opened(system, note.family, true))
    }

    /// With the files of the text's font open, which would else be opened by
    /// the first text drawn, on the window's thread.
    fn opened(mut system: FontSystem, family: String, partial: bool) -> Self {
        let ids: Vec<_> = faces(system.db(), &family)
            .map(|face| (face.id, face.weight))
            .collect();
        for (id, weight) in ids {
            system.get_font(id, weight);
        }
        Self {
            system,
            family,
            partial,
        }
    }

    /// Note the files of the text's font for [`Self::of_last_time`].
    pub fn remember(&self, wanted: Option<&str>) {
        if let Some(note) = note() {
            let _ = self.write_note(&note, wanted);
        }
    }

    fn write_note(&self, path: &Path, wanted: Option<&str>) -> std::io::Result<()> {
        let mut files: Vec<PathBuf> = faces(self.system.db(), &self.family)
            .filter_map(|face| match &face.source {
                Source::File(path) | Source::SharedFile(path, _) => Some(path.clone()),
                Source::Binary(_) => None,
            })
            .collect();
        files.sort();
        files.dedup();
        let note = Note {
            wanted: wanted.map(str::to_string),
            family: self.family.clone(),
            files,
        };
        let text = serde_json::to_string(&note)?;
        if std::fs::read_to_string(path).is_ok_and(|old| old == text) {
            return Ok(());
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, text)
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Note {
    /// The font the settings named.
    wanted: Option<String>,
    family: String,
    files: Vec<PathBuf>,
}

/// Where the note is, in croft's cache folder, as `paths::croft_cache_dir`
/// there has it.
fn note() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|dir| !dir.is_empty())?;
    Some(PathBuf::from(home).join(".cache/croft/window-font.json"))
}

/// The icons as they are in the program, without a copy.
fn symbols() -> Source {
    Source::Binary(Arc::new(SYMBOLS))
}

fn faces<'a>(
    db: &'a Database,
    family: &'a str,
) -> impl Iterator<Item = &'a cosmic_text::fontdb::FaceInfo> {
    db.faces().filter(move |face| {
        let mut names = face.families.iter();
        names.any(|(name, _)| name.eq_ignore_ascii_case(family))
    })
}

impl std::fmt::Debug for Fonts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Fonts({:?})", self.family)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::Painter;

    #[test]
    fn the_font_of_the_last_time_is_there_at_once_and_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let note = dir.path().join("croft/window-font.json");
        assert!(Fonts::remembered(&note, None).is_none());

        let all = Fonts::all(None);
        assert!(!all.family.is_empty(), "no font of the list is installed");
        all.write_note(&note, None).unwrap();
        let last = Fonts::remembered(&note, None).unwrap();
        assert!(last.partial);
        // Its files are open already.
        let db = last.system.db();
        let mut opened = faces(db, &last.family);
        assert!(opened.all(|face| matches!(face.source, Source::SharedFile(..))));
        drop(opened);
        assert_eq!(last.family, all.family);
        assert!(last.system.db().len() < all.system.db().len());
        let cell = |fonts| {
            let painter = Painter::new(fonts, 13.0, 2.0);
            (painter.cell_w, painter.cell_h)
        };
        assert_eq!(cell(last), cell(all));

        // Another font was set since.
        assert!(Fonts::remembered(&note, Some("Menlo")).is_none());
        // The font was removed since.
        let text = std::fs::read_to_string(&note).unwrap();
        std::fs::write(&note, text.replace("/", "/gone/")).unwrap();
        assert!(Fonts::remembered(&note, None).is_none());
    }
}
