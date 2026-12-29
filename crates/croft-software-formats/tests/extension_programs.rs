//! The programs of the extensions in extensions/ (#3095), asked as croft asks
//! them.

use std::io::Write as _;
use std::path::Path;

use croft_software_formats::ext_proto::{FileSource, serve};
use serde_json::{Value, json};

#[allow(dead_code)]
#[path = "../examples/archive_tree.rs"]
mod archive_tree;
#[allow(dead_code)]
#[path = "../examples/spreadsheet_tables.rs"]
mod spreadsheet_tables;
#[allow(dead_code)]
#[path = "../examples/word_document.rs"]
mod word_document;

/// The program's answer to one request.
fn ask(source: &mut impl FileSource, method: &str, params: Value) -> Value {
    let request = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let mut said = Vec::new();
    serve(format!("{request}\n").as_bytes(), &mut said, source).unwrap();
    serde_json::from_slice(&said).unwrap()
}

fn zip_file(path: &Path, members: &[(&str, &str)]) {
    let members: Vec<_> = members.iter().map(|(n, t)| (*n, t.as_bytes())).collect();
    zip_bytes(path, &members);
}

fn zip_bytes(path: &Path, members: &[(&str, &[u8])]) {
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, text) in members {
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(*name, options).unwrap();
        zip.write_all(text).unwrap();
    }
    zip.finish().unwrap();
}

/// A workbook with one sheet of `rows`, each with its cells' XML.
fn workbook(path: &Path, rows: impl Iterator<Item = String>) {
    let rows: String = rows
        .enumerate()
        .map(|(i, cells)| format!("<row r=\"{}\">{cells}</row>", i + 1))
        .collect();
    let main = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    let doc = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    let package = "http://schemas.openxmlformats.org/package/2006/relationships";
    let sheet = format!("<worksheet xmlns=\"{main}\"><sheetData>{rows}</sheetData></worksheet>");
    let book = format!(
        "<workbook xmlns=\"{main}\" xmlns:r=\"{doc}\"><sheets>\
         <sheet name=\"Stock\" sheetId=\"1\" r:id=\"r1\"/></sheets></workbook>"
    );
    let book_parts = format!(
        "<Relationships xmlns=\"{package}\"><Relationship Id=\"r1\" \
         Type=\"{doc}/worksheet\" Target=\"worksheets/sheet1.xml\"/><Relationship Id=\"r2\" \
         Type=\"{doc}/styles\" Target=\"styles.xml\"/></Relationships>"
    );
    // The cells of style 1 are percentages.
    let styles = format!(
        "<styleSheet xmlns=\"{main}\"><cellXfs><xf numFmtId=\"0\"/><xf numFmtId=\"9\"/></cellXfs>\
         </styleSheet>"
    );
    let parts = format!(
        "<Relationships xmlns=\"{package}\"><Relationship Id=\"r1\" \
         Type=\"{doc}/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>"
    );
    zip_file(
        path,
        &[
            ("_rels/.rels", &parts),
            ("xl/workbook.xml", &book),
            ("xl/_rels/workbook.xml.rels", &book_parts),
            ("xl/worksheets/sheet1.xml", &sheet),
            ("xl/styles.xml", &styles),
            ("xl/vbaProject.bin", "the macros"),
        ],
    );
}

#[test]
fn a_workbook_is_tables_a_page_at_a_time() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("stock.xlsm");
    let row = |i: usize| match i {
        0 => String::from(
            "<c r=\"A1\" t=\"inlineStr\"><is><t>item</t></is></c>\
             <c r=\"B1\" t=\"inlineStr\"><is><t>count</t></is></c>",
        ),
        // The last one has no count.
        1201 => String::from("<c r=\"A1202\" t=\"inlineStr\"><is><t>nail</t></is></c>"),
        i => format!(
            "<c r=\"A{0}\" t=\"inlineStr\"><is><t>bolt</t></is></c><c r=\"B{0}\"><v>{i}</v></c>",
            i + 1
        ),
    };
    workbook(&path, (0..1202).map(row));
    let mut program = spreadsheet_tables::Spreadsheets::default();
    let got = ask(&mut program, "tables/open", json!({ "path": path }));
    let table = &got["result"]["tables"][0];
    assert_eq!(table["name"], "Stock", "{got}");
    assert_eq!(table["first"]["columns"], json!(["item", "count"]));
    assert_eq!(table["first"]["rows"][0], json!(["bolt", "1"]));
    assert_eq!(table["first"]["rows"].as_array().unwrap().len(), 500);
    assert_eq!(table["first"]["more"], true);

    let of = |page: usize| json!({ "path": path, "table": "Stock", "page": page });
    let last = ask(&mut program, "tables/last_page", of(0));
    assert_eq!(last["result"]["page"], 2);
    let got = ask(&mut program, "tables/page", of(2));
    let rows = got["result"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 201);
    // An empty cell, not a missing value.
    assert_eq!(rows[200], json!(["nail", ""]));
    assert_eq!(got["result"]["more"], false);
    let past = ask(&mut program, "tables/page", of(usize::MAX));
    assert_eq!(past["result"]["rows"], json!([]));

    // A file that was written anew is read anew.
    let number = |i: usize| format!("<c r=\"A{0}\"><v>{i}</v></c>", i + 1);
    workbook(&path, (0..3).map(number));
    let got = ask(&mut program, "tables/page", of(0));
    assert_eq!(got["result"]["columns"], json!(["0"]));
    assert_eq!(got["result"]["rows"], json!([["1"], ["2"]]));

    let gone = json!({ "path": path, "table": "Gone", "page": 0 });
    let got = ask(&mut program, "tables/page", gone);
    assert_eq!(got["error"]["message"], "there is no sheet Gone any more");
}

#[test]
fn a_workbook_is_saved_with_its_edited_cells() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("stock.xlsm");
    let row = |i: usize| match i {
        0 => String::from("<c r=\"A1\"><v>7</v></c><c r=\"B1\"><v>8</v></c>"),
        1 => String::from("<c r=\"A2\" s=\"1\"><v>0.21</v></c><c r=\"B2\"><v>3</v></c>"),
        600 => String::from("<c r=\"A601\"><v>4</v></c><c r=\"B601\"><f>B2+1</f><v>4</v></c>"),
        i => format!("<c r=\"A{0}\"><v>{i}</v></c>", i + 1),
    };
    workbook(&path, (0..601).map(row));
    let mut program = spreadsheet_tables::Spreadsheets::default();
    let got = ask(&mut program, "tables/open", json!({ "path": path }));
    let table = &got["result"]["tables"][0];
    assert_eq!(table["editable"], true, "{got}");
    assert_eq!(table["first"]["rows"][0], json!(["21%", "3"]));
    assert_eq!(table["first"]["stored"], json!([[0, 0, "0.21"]]));

    let to = tmp.path().join("new");
    let cell = |row: usize, column: usize, value: &str| json!({ "table": "Stock", "row": row, "column": column, "value": value });
    let before = std::fs::read(&path).unwrap();
    let mut save = |cells: Value, confirmed: bool| {
        let params = json!({ "path": path, "cells": cells, "to": to, "confirmed": confirmed });
        ask(&mut program, "tables/save", params)
    };
    // One of them replaces a formula, which is lost with it.
    let cells = json!([cell(0, 0, "0.5"), cell(599, 1, "9")]);
    let got = save(cells.clone(), false);
    let why = got["result"]["confirm"].as_str().unwrap();
    assert_eq!(why, "This replaces the formula in Stock!B601.");
    let gone = save(json!([cell(600, 0, "1")]), false);
    let why = gone["error"]["message"].as_str().unwrap();
    assert_eq!(why, "Stock has no row 601, column 1 any more");
    assert_eq!(save(cells, true)["result"], json!({}));
    assert_eq!(std::fs::read(&path).unwrap(), before, "croft replaces it");

    let saved = tmp.path().join("saved.xlsm");
    std::fs::rename(&to, &saved).unwrap();
    let of = |page: usize| json!({ "path": saved, "table": "Stock", "page": page });
    let got = ask(&mut program, "tables/page", of(0));
    assert_eq!(got["result"]["rows"][0], json!(["50%", "3"]));
    let got = ask(&mut program, "tables/page", of(1));
    assert_eq!(got["result"]["rows"][99], json!(["4", "9"]));
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&saved).unwrap()).unwrap();
    let mut macros = String::new();
    let mut member = zip.by_name("xl/vbaProject.bin").unwrap();
    std::io::Read::read_to_string(&mut member, &mut macros).unwrap();
    assert_eq!(macros, "the macros");

    let old = json!({ "path": tmp.path().join("a.xlt"), "cells": [], "to": to });
    let got = ask(&mut program, "tables/save", old);
    let why = got["error"]["message"].as_str().unwrap();
    assert_eq!(why, "this kind of spreadsheet is read-only");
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
    zip_file(&path, &[("word/document.xml", &xml)]);
    let program = &mut word_document::Text;
    let got = ask(program, "documents/open", json!({ "path": path }));
    let text = got["result"]["markdown"].as_str().unwrap();
    assert_eq!(text.trim(), "Dear reader");

    let old = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/word97/testdata/report.doc");
    let template = tmp.path().join("report.dot");
    std::fs::copy(old, &template).unwrap();
    let got = ask(program, "documents/open", json!({ "path": template }));
    assert!(got["result"]["markdown"].is_string(), "{got}");

    std::fs::write(&path, "a text").unwrap();
    let got = ask(program, "documents/open", json!({ "path": path }));
    let why = got["error"]["message"].as_str().unwrap();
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
    zip_bytes(&path, &members);
    std::fs::create_dir(&folder).unwrap();
    let params = json!({ "path": path, "pictures": folder });
    let got = ask(&mut word_document::Text, "documents/open", params);
    let mut pictures = std::fs::read_dir(&folder).unwrap();
    let picture = pictures.next().expect("a picture").unwrap().path();
    let markdown = got["result"]["markdown"].as_str().unwrap();
    assert!(markdown.contains(picture.to_str().unwrap()), "{markdown}");
}

#[test]
fn an_archive_is_a_tree_its_files_come_out_of() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("comic.cbz");
    zip_file(&path, &[("pages/1.txt", "one"), ("info.txt", "a comic")]);
    let program = &mut archive_tree::Archive;
    let got = ask(program, "trees/open", json!({ "path": path }));
    let nodes = got["result"]["nodes"].as_array().unwrap();
    let ids: Vec<_> = nodes.iter().map(|node| &node["id"]).collect();
    assert_eq!(ids, ["pages/", "pages/1.txt", "info.txt"]);

    let to = tmp.path().join("out");
    let params = json!({ "path": path, "node": "pages/1.txt", "to": to });
    assert_eq!(ask(program, "trees/save", params)["result"], json!({}));
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "one");

    // A virtual machine's archive is a tar.
    let machine = tmp.path().join("machine.ova");
    let mut tar = tar::Builder::new(std::fs::File::create(&machine).unwrap());
    let mut header = tar::Header::new_gnu();
    header.set_size(2);
    header.set_mode(0o600);
    header.set_cksum();
    let member = &b"vm"[..];
    tar.append_data(&mut header, "machine.ovf", member).unwrap();
    tar.finish().unwrap();
    let got = ask(program, "trees/open", json!({ "path": machine }));
    assert_eq!(got["result"]["nodes"][0]["id"], "machine.ovf");
}
