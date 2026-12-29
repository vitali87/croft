//! An extension program (#3095) that reads code with croft's own grammars: the
//! program of extensions/languages.

use croft_software_lang::ext_proto::{
    Around, FileSource, HighlightText, Highlights, Outline, OutlineText, PartsAround, serve,
};
use croft_software_lang::highlight::{
    LangKind, capture_names, nodes_around, parse_tree_incremental,
};
use croft_software_lang::outline_syntax::outline_of;
use tree_sitter::Tree;

/// The last text it read, with its language and tree: the next one is mostly
/// the same text after an edit.
#[derive(Default)]
pub struct Colors(Option<(LangKind, String, Tree)>);

fn grammar(language: &str) -> Result<LangKind, String> {
    match language {
        "arduino" | "cuda" => Ok(LangKind::Cpp),
        "cake" => Ok(LangKind::CSharp),
        "hiveql" => Ok(LangKind::Sql),
        _ => Err(format!("no grammar for {language}")),
    }
}

fn unread(language: &str) -> String {
    format!("the {language} code could not be read")
}

impl Colors {
    /// The last text and its tree, if it was in this language.
    fn last(&self, grammar: LangKind) -> Option<(&Tree, &str)> {
        let last = self.0.as_ref().filter(|(of, ..)| *of == grammar);
        last.map(|(_, text, tree)| (tree, text.as_str()))
    }

    fn read(&mut self, language: &str, text: &str) -> Result<(LangKind, &Tree), String> {
        let grammar = grammar(language)?;
        let last = self.last(grammar);
        if last.is_none_or(|(_, last)| last != text) {
            let last = last.map(|(tree, text)| (tree, text.as_bytes()));
            let tree = parse_tree_incremental(grammar, text.as_bytes(), last, None);
            let tree = tree.ok_or_else(|| unread(language))?;
            self.0 = Some((grammar, text.to_string(), tree));
        }
        let (_, _, tree) = self.0.as_ref().ok_or_else(|| unread(language))?;
        Ok((grammar, tree))
    }
}

impl FileSource for Colors {
    fn highlight(&mut self, ask: &HighlightText) -> Result<Highlights, String> {
        let grammar = grammar(&ask.language)?;
        let last = self.last(grammar);
        let (spans, tree) = capture_names(grammar, &ask.text, ask.within, last)
            .ok_or_else(|| unread(&ask.language))?;
        self.0 = Some((grammar, ask.text.clone(), tree));
        Ok(Highlights { spans })
    }

    fn outline(&mut self, ask: &OutlineText) -> Result<Outline, String> {
        let (grammar, tree) = self.read(&ask.language, &ask.text)?;
        Ok(outline_of(grammar, tree, &ask.text))
    }

    fn parts_around(&mut self, ask: &PartsAround) -> Result<Around, String> {
        let (_, tree) = self.read(&ask.language, &ask.text)?;
        let ranges = ask.selections.iter().map(|&s| nodes_around(tree, s));
        Ok(Around {
            ranges: ranges.collect(),
        })
    }
}

fn main() -> std::io::Result<()> {
    serve(
        std::io::stdin().lock(),
        std::io::stdout().lock(),
        &mut Colors::default(),
    )
}
