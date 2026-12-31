//! The program, asked as croft asks it.

use std::io::Write as _;
use std::path::Path;

use croft_software_formats::ext_proto::{FileSource, serve};
use serde_json::{Value, json};

use crate::workbook::Sheet;
use crate::{PAGE_ROWS, Read, Spreadsheets, page_rows};

/// The program's answer to one request.
fn ask(source: &mut impl FileSource, method: &str, params: Value) -> Value {
    let request = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let mut said = Vec::new();
    serve(format!("{request}\n").as_bytes(), &mut said, source).unwrap();
    serde_json::from_slice(&said).unwrap()
}

fn zip_file(path: &Path, members: &[(&str, &str)]) {
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, text) in members {
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(*name, options).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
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
    let mut program = Spreadsheets::default();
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
    let mut program = Spreadsheets::default();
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

/// Pages get shorter for a workbook with wide sheets, and a sheet that doesn't
/// fit in the answer is left for later.
#[test]
fn a_large_workbook_comes_in_answers_croft_takes() {
    let sheet = |name: &str, width: usize, text: usize| Sheet {
        name: name.to_string(),
        headers: vec![String::from("h"); width],
        rows: vec![vec!["x".repeat(text); width]; 600],
        origin: (2, 1),
        ..Sheet::default()
    };
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("big.xlsx");
    std::fs::write(&path, "read already").unwrap();
    let open = |sheets: Vec<Sheet>| {
        let meta = std::fs::metadata(&path).unwrap();
        let mut program = Spreadsheets {
            last: Some(Read {
                stamp: (path.clone(), meta.len(), meta.modified().ok()),
                page_rows: page_rows(&sheets),
                sheets,
            }),
        };
        let got = program.open(&path).unwrap();
        let last = program.last_page(&path, "b").unwrap();
        let page = program.page(&path, "b", last).unwrap();
        assert_eq!(last * got.page_rows + page.rows.len(), 600);
        assert!(!page.more);
        got
    };
    let small = open(vec![sheet("a", 2, 1), sheet("b", 2, 1)]);
    assert_eq!(small.page_rows, PAGE_ROWS);
    assert!(small.tables.iter().all(|t| !t.first.unread()));
    assert_eq!(small.tables[0].starts, Some((2, 1)));
    assert_eq!(small.tables[0].size, Some((600, 2)));

    let wide = open(vec![sheet("a", 3000, 0), sheet("b", 3000, 0)]);
    assert_eq!(wide.page_rows, 250, "of 3000 cells each");
    assert!(!wide.tables[0].first.unread());
    assert_eq!(wide.tables[1].size.map(|s| s.0), Some(600), "all its pages");
    assert!(wide.tables[1].first.unread(), "asked for later");

    let long = open(vec![sheet("a", 1, 100_000), sheet("b", 1, 1)]);
    assert_eq!(long.page_rows, 250);
}
