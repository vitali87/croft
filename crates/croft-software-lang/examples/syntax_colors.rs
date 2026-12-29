//! An extension program (#3095) that colors code with croft's own grammars: the
//! program of extensions/languages.

use croft_software_lang::ext_proto::{FileSource, HighlightText, Highlights, serve};
use croft_software_lang::highlight::{LangKind, capture_names};

/// The last text it colored, with its language and tree: the next one is mostly
/// the same text after an edit.
#[derive(Default)]
pub struct Colors(Option<(LangKind, String, tree_sitter::Tree)>);

impl FileSource for Colors {
    fn highlight(&mut self, ask: &HighlightText) -> Result<Highlights, String> {
        let (language, text) = (ask.language.as_str(), &ask.text);
        let grammar = match language {
            "arduino" | "cuda" => LangKind::Cpp,
            "cake" => LangKind::CSharp,
            "hiveql" => LangKind::Sql,
            _ => return Err(format!("no grammar for {language}")),
        };
        let before = self.0.as_ref().filter(|(of, ..)| *of == grammar);
        let before = before.map(|(_, text, tree)| (tree, text.as_str()));
        let (spans, tree) = capture_names(grammar, text, ask.within, before)
            .ok_or_else(|| format!("the {language} code could not be read"))?;
        self.0 = Some((grammar, text.clone(), tree));
        Ok(Highlights { spans })
    }
}

fn main() -> std::io::Result<()> {
    serve(
        std::io::stdin().lock(),
        std::io::stdout().lock(),
        &mut Colors::default(),
    )
}
