//! An extension program (#3095) that shows Word and OpenDocument texts, with
//! croft's own readers: the program of extensions/documents.

use std::path::Path;

use croft_software_formats::docx;
use croft_software_formats::ext_proto::{Document, FileSource, serve};

pub struct Text;

impl FileSource for Text {
    fn document(&mut self, path: &Path) -> Result<Document, String> {
        // For a better reason than "not a document" when it can't be read.
        std::fs::File::open(path).map_err(|e| e.to_string())?;
        // No folder for pictures: an answer has no place for them yet.
        docx::to_markdown_lazy(path, &mut || None)
            .map(|(markdown, _)| Document { markdown })
            .ok_or_else(|| {
                String::from("this is not a Word or OpenDocument text, or it is too large")
            })
    }
}

fn main() -> std::io::Result<()> {
    serve(std::io::stdin().lock(), std::io::stdout(), &mut Text)
}
