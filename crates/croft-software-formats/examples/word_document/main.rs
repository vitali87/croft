//! An extension program (#3095) that shows Word and OpenDocument texts, the
//! program of extensions/documents.

mod docx;
mod word97;

use std::path::Path;

use croft_software_formats::ext_proto::{Document, FileSource, serve};

struct Text;

impl FileSource for Text {
    fn document(&mut self, path: &Path, pictures: Option<&Path>) -> Result<Document, String> {
        // For a better reason than "not a document" when it can't be read.
        std::fs::File::open(path).map_err(|e| e.to_string())?;
        docx::to_markdown_lazy(path, &mut || pictures.map(Path::to_path_buf))
            .map(|(markdown, _)| Document { markdown })
            .ok_or_else(|| {
                String::from("this is not a Word or OpenDocument text, or it is too large")
            })
    }
}

fn main() -> std::io::Result<()> {
    serve(std::io::stdin().lock(), std::io::stdout(), &mut Text)
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn zip_file(path: &Path, members: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for (name, text) in members {
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file(*name, options).unwrap();
            zip.write_all(text).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn a_word_template_is_a_document() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("letter.dotx");
        let w = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        let xml = format!(
            "<w:document xmlns:w=\"{w}\"><w:body><w:p><w:r><w:t>Dear reader</w:t></w:r></w:p>\
             </w:body></w:document>"
        );
        zip_file(&path, &[("word/document.xml", xml.as_bytes())]);
        let read = Text.document(&path, None).unwrap();
        assert_eq!(read.markdown.trim(), "Dear reader");

        let template = tmp.path().join("report.dot");
        std::fs::write(&template, include_bytes!("word97/testdata/report.doc")).unwrap();
        assert!(Text.document(&template, None).is_ok());

        std::fs::write(&path, "a text").unwrap();
        let why = Text.document(&path, None).unwrap_err();
        assert!(why.starts_with("this is not a Word"), "{why}");
    }

    #[test]
    fn a_word_file_has_its_pictures() {
        let tmp = tempfile::tempdir().unwrap();
        let (path, folder) = (tmp.path().join("logo.docm"), tmp.path().join("pictures"));
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(2, 1)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let rels = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
        let xml = format!(
            "<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
             xmlns:r=\"{rels}\" xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\">\
             <w:body><w:p><w:r><w:drawing><a:blip r:embed=\"r1\"/></w:drawing></w:r></w:p></w:body>\
             </w:document>"
        );
        let parts = format!(
            "<Relationships><Relationship Id=\"r1\" Type=\"{rels}/image\" Target=\"media/a.png\"/>\
             </Relationships>"
        );
        let members: [(&str, &[u8]); 3] = [
            ("word/document.xml", xml.as_bytes()),
            ("word/_rels/document.xml.rels", parts.as_bytes()),
            ("word/media/a.png", png.get_ref()),
        ];
        zip_file(&path, &members);
        std::fs::create_dir(&folder).unwrap();
        let markdown = Text.document(&path, Some(&folder)).unwrap().markdown;
        let mut pictures = std::fs::read_dir(&folder).unwrap();
        let picture = pictures.next().expect("a picture").unwrap().path();
        assert!(markdown.contains(picture.to_str().unwrap()), "{markdown}");
    }
}
