use super::*;
use crate::test_files::*;
use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::path::Path;

use croft_software_formats::sheet::is_size_refusal;

fn open(path: &Path) -> std::io::Result<Vec<Sheet>> {
    open_workbook(path, crate::kind(path))
}

/// Save the edited cells of `sheets` in the file at `path`.
fn save_xlsx_edits(
    path: &Path,
    sheets: &[Sheet],
    edits: &[(usize, usize, usize)],
    overwrite_formulas: bool,
    allow_manual_recalculation: bool,
) -> Result<XlsxSaveReport, String> {
    let raw = std::fs::read(path).map_err(|e| e.to_string())?;
    let report = save_xlsx(
        sheets,
        edits,
        overwrite_formulas,
        allow_manual_recalculation,
        &raw,
        &mut FormulaBudget::new(),
    )?;
    std::fs::write(path, &report.file).map_err(|e| e.to_string())?;
    Ok(report)
}

#[test]
fn worksheet_lookup_preserves_tabs_and_decodes_escapes_like_calamine() {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("xl/workbook.xml", opts).unwrap();
    zip.write_all(b"<workbook><sheets><sheet name='A\tB &amp; C' r:id='r1'/></sheets></workbook>")
        .unwrap();
    zip.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
    zip.write_all(
        b"<Relationships><Relationship Id='r1' Target='worksheets/sheet1.xml'/></Relationships>",
    )
    .unwrap();
    zip.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
    let mut archive = zip::ZipArchive::new(zip.finish().unwrap()).unwrap();
    let paths = resolve_xlsx_sheet_paths(&mut archive).unwrap();
    assert_eq!(paths["A\tB & C"], "xl/worksheets/sheet1.xml");
}

/// A damaged workbook whose zip reader says "too large" failed to
/// parse; it was not refused for its size (#2709).
#[test]
fn a_damaged_workbook_is_not_refused_for_its_size() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("damaged.xlsx");
    overflowing_zip(&p);
    let e = open(&p).unwrap_err();
    assert!(
        e.to_string().contains("Archive header is too large"),
        "staging: the zip reader's own wording: {e}"
    );
    assert!(!is_size_refusal(&e), "{e}");
}

/// Formula error codes, scientific/positional float formatting, and strict
/// finite XLSX numeric parsing.
#[test]
fn cell_formatting_and_number_parsing() {
    use calamine::{CellErrorType as E, Data};
    for (e, code) in [
        (E::Div0, "#DIV/0!"),
        (E::NA, "#N/A"),
        (E::Name, "#NAME?"),
        (E::Null, "#NULL!"),
        (E::Num, "#NUM!"),
        (E::Ref, "#REF!"),
        (E::Value, "#VALUE!"),
        (E::GettingData, "#GETTING_DATA"),
    ] {
        assert_eq!(format_cell(&Data::Error(e)), code);
    }

    for (v, want) in [
        (6.62607015e-34, "6.62607015e-34"),
        (1e-50, "1e-50"),
        (6.02214076e23, "6.02214076e23"),
        (1e300, "1e300"),
        (-2.5e-7, "-2.5e-7"),
        (0.0, "0"),
        (42.0, "42"),
        (1234.5678, "1234.5678"),
        (0.00012, "0.00012"),
        (-0.5, "-0.5"),
    ] {
        assert_eq!(format_float(v), want, "format_float({v})");
    }
    for v in [6.62607015e-34, 1e-50, 1e300, 6.02214076e23, 0.1 + 0.2] {
        let s = format_float(v);
        assert!(s.len() <= 24, "{s} fits a column");
        assert_eq!(s.parse::<f64>().unwrap(), v, "{s} reads back exactly");
    }

    for (text, want) in [
        ("42", Some(42.0)),
        ("-0.5", Some(-0.5)),
        ("0", Some(0.0)),
        ("1.5e3", Some(1500.0)),
        ("02134", None),
        ("nan", None),
        ("inf", None),
        ("-infinity", None),
        ("1e400", None),
        ("+5", None),
        ("", None),
        (".5", None),
        ("1-2", None),
    ] {
        assert_eq!(xlsx_number(text), want, "xlsx_number({text:?})");
    }
}

/// OOXML relationship path normalization, formula shifting, and sheet file
/// extension classification.
#[test]
fn xlsx_rel_target_formula_shift_and_extensions() {
    for raw in [
        "worksheets/sheet1.xml",
        "./worksheets/sheet1.xml",
        "../xl/worksheets/sheet1.xml",
        "/xl/worksheets/sheet1.xml",
        "xl/worksheets/sheet1.xml",
        r"worksheets\sheet1.xml",
    ] {
        assert_eq!(
            normalize_xlsx_rel_target(raw),
            "xl/worksheets/sheet1.xml",
            "{raw}"
        );
    }

    assert_eq!(
        shift_excel_formula(
            r#"LOG10(S1!A2) + SUM(A$1:A2) + $B$3 + "B2" + 'Sheet 1'!C2"#,
            1,
            2
        ),
        r#"LOG10(S1!B4) + SUM(B$1:B4) + $B$3 + "B2" + 'Sheet 1'!D4"#
    );
}

/// Write a zip of `(name, text)` members.
fn zip_of(path: &Path, members: &[(&str, &str)]) {
    let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let o = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, text) in members {
        z.start_file(*name, o).unwrap();
        z.write_all(text.as_bytes()).unwrap();
    }
    z.finish().unwrap();
}

/// A one-table .ods whose `table:table` body is `rows`.
fn ods_with(path: &Path, rows: &str) {
    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" office:version="1.2"><office:body><office:spreadsheet><table:table table:name="Sheet1">{rows}</table:table></office:spreadsheet></office:body></office:document-content>"#
    );
    zip_of(
        path,
        &[
            ("mimetype", "application/vnd.oasis.opendocument.spreadsheet"),
            (
                "META-INF/manifest.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2"><manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/><manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/></manifest:manifest>"#,
            ),
            ("content.xml", &content),
        ],
    );
}

/// A one-sheet .xlsx whose `sheetData` is `data`.
fn xlsx_with(path: &Path, data: &str) {
    let sheet = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{data}</sheetData></worksheet>"#
    );
    zip_of(
        path,
        &[
            (
                "[Content_Types].xml",
                r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#,
            ),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            ("xl/worksheets/sheet1.xml", &sheet),
        ],
    );
}

/// ODS extent pre-scan counts bare `office:value` and empty string-typed
/// cells while ignoring zero repeats, empty typed floats, and annotations (#1187).
#[test]
fn ods_extent_counting_handles_repeats_bare_values_and_empty_cells() {
    let tmp = tempfile::tempdir().unwrap();

    for (name, rows, want_rows, want_cols) in [
        (
            "bare.ods",
            r#"<table:table-row table:number-rows-repeated="700"><table:table-cell office:value="1" table:number-columns-repeated="16384"/></table:table-row>"#,
            700,
            16384,
        ),
        (
            "padded.ods",
            concat!(
                r#"<table:table-row><table:table-cell office:value-type="string"><text:p>a</text:p></table:table-cell><table:table-cell table:number-columns-repeated="4"/><table:table-cell><office:annotation><text:p>note</text:p></office:annotation></table:table-cell></table:table-row>"#,
                r#"<table:table-row table:number-rows-repeated="700"><table:table-cell office:value-type="float" table:number-columns-repeated="16384"/></table:table-row>"#,
            ),
            1,
            1,
        ),
        (
            "zero.ods",
            concat!(
                r#"<table:table-row><table:table-cell office:value-type="string" table:number-columns-repeated="0"><text:p>gone</text:p></table:table-cell><table:table-cell office:value-type="string"><text:p>kept</text:p></table:table-cell></table:table-row>"#,
                r#"<table:table-row table:number-rows-repeated="0"><table:table-cell office:value-type="string"><text:p>none</text:p></table:table-cell></table:table-row>"#,
            ),
            1,
            1,
        ),
        (
            "blank.ods",
            r#"<table:table-row><table:table-cell office:value-type="string"><text:p>a</text:p></table:table-cell><table:table-cell table:number-columns-repeated="2"/><table:table-cell office:value-type="string"/></table:table-row>"#,
            1,
            4,
        ),
    ] {
        let p = tmp.path().join(name);
        ods_with(&p, rows);
        assert_eq!(
            ods_extents(&p).unwrap(),
            [(String::from("Sheet1"), want_rows, want_cols)],
            "{name}"
        );
    }

    let padded = tmp.path().join("padded.ods");
    let view = open(&padded).unwrap();
    assert_eq!(view[0].headers, ["a"]);
}

/// ODS repeat bombs past the cell budget are refused before expansion,
/// while LibreOffice trailing empty repeats still open cleanly (#1156).
#[test]
fn ods_cell_budget_refuses_huge_repeats_but_opens_libreoffice_padding() {
    let tmp = tempfile::tempdir().unwrap();

    let bomb = tmp.path().join("budget.ods");
    ods_with(
        &bomb,
        r#"<table:table-row table:number-rows-repeated="700"><table:table-cell office:value-type="string" table:number-columns-repeated="16384"><text:p>x</text:p></table:table-cell></table:table-row>"#,
    );
    assert!(std::fs::metadata(&bomb).unwrap().len() < 2048);
    let Err(err) = open(&bomb) else {
        panic!("must be refused");
    };
    let err = err.to_string();
    assert!(err.contains("too large"), "{err}");
    assert!(err.contains("700") && err.contains("16384"), "{err}");

    let real = tmp.path().join("real.ods");
    ods_with(
        &real,
        concat!(
            r#"<table:table-row><table:table-cell office:value-type="string"><text:p>name</text:p></table:table-cell><table:table-cell office:value-type="string"><text:p>qty</text:p></table:table-cell><table:table-cell table:number-columns-repeated="1022"/></table:table-row>"#,
            r#"<table:table-row table:number-rows-repeated="3"><table:table-cell office:value-type="string"><text:p>bolt</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="4"><text:p>4</text:p></table:table-cell><table:table-cell table:number-columns-repeated="1022"/></table:table-row>"#,
            r#"<table:table-row table:number-rows-repeated="1048572"><table:table-cell table:number-columns-repeated="1024"/></table:table-row>"#,
        ),
    );
    let view = open(&real).unwrap();
    assert_eq!(view[0].headers, ["name", "qty"]);
    assert_eq!(view[0].rows.len(), 3);
    assert_eq!(view[0].rows[2][1], "4");
}

/// XLSX open refuses unstreamable cells and opposite-corner cell bombs
/// while opening sparse sheets within the cell budget (#1156, #1187).
#[test]
fn xlsx_open_enforces_cell_budget_and_streaming_errors() {
    let tmp = tempfile::tempdir().unwrap();

    let broken = tmp.path().join("broken.xlsx");
    xlsx_with(
        &broken,
        r#"<row r="1"><c r="A1" t="inlineStr"><is><t>x</t></is></c></row><row r="2"><c r="!!" t="n"><v>1</v></c></row>"#,
    );
    assert!(open(&broken).is_err(), "unstreamable cell ref fails");

    let corner = tmp.path().join("corner.xlsx");
    xlsx_with(
        &corner,
        r#"<row r="1"><c r="A1" t="inlineStr"><is><t>corner one</t></is></c></row><row r="1048576"><c r="XFD1048576" t="inlineStr"><is><t>corner two</t></is></c></row>"#,
    );
    let Err(err) = open(&corner) else {
        panic!("must be refused");
    };
    let err = err.to_string();
    assert!(err.contains("too large"), "{err}");
    assert!(err.contains("1048576") && err.contains("16384"), "{err}");

    let ok = tmp.path().join("ok.xlsx");
    xlsx_with(
        &ok,
        r#"<row r="1"><c r="A1" t="inlineStr"><is><t>h</t></is></c></row><row r="5000"><c r="T5000" t="inlineStr"><is><t>far</t></is></c></row>"#,
    );
    let view = open(&ok).unwrap();
    assert_eq!(view[0].rows.len(), 4999);
    assert_eq!(view[0].rows[4998][19], "far");
}

#[test]
fn xlsx_edits_write_back_preserving_untouched_formulas() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("book.xlsx");
    // Build a minimal valid OOXML workbook fixture: headers on row 1, data
    // below, one formula cell.
    let mut book = crate::test_xlsx::new_file();
    let ws = book.sheet_mut(0).unwrap();
    ws.cell_mut((1, 1)).set_value("name");
    ws.cell_mut((2, 1)).set_value("qty");
    ws.cell_mut((1, 2)).set_value("apples");
    ws.cell_mut((2, 2)).set_value_number(3);
    ws.cell_mut((1, 3)).set_value("pears");
    ws.cell_mut((2, 3)).set_formula("SUM(B2)");
    crate::test_xlsx::write(&book, &p).unwrap();

    let mut view = open(&p).unwrap();
    let data = &mut view[0];
    assert_eq!(data.rows[0][0], "apples");
    // Edit a plain cell and TRY to edit the formula cell.
    data.set_cell(0, 1, String::from("99"));
    data.set_cell(1, 1, String::from("7"));
    let edits = vec![(0usize, 0usize, 1usize), (0, 1, 1)];
    let report = save_xlsx_edits(&p, &view, &edits, false, false).unwrap();
    assert_eq!(report.written, 1, "the formula cell is skipped");
    assert_eq!(
        report.formula_skipped,
        vec![String::from("Sheet1!B3")],
        "skip keys are sheet-qualified (#194 review)"
    );

    // calamine re-read sees the new number; XML re-read still holds
    // the formula.
    let again = open(&p).unwrap();
    assert_eq!(again[0].rows[0][1], "99");
    let book2 = crate::test_xlsx::read(&p).unwrap();
    let ws2 = book2.sheet_by_name("Sheet1").unwrap();
    assert!(ws2.cell((2u32, 3u32)).unwrap().is_formula());

    // Explicit consent overwrites the formula with the literal.
    let report = save_xlsx_edits(&p, &view, &edits, true, false).unwrap();
    assert_eq!(report.written, 2);
    // Booleans round-trip TYPED, not as strings (#194 review).
    let data = &mut view[0];
    data.set_cell(0, 1, String::from("true"));
    data.set_cell(1, 1, String::from("FALSE"));
    let bool_edits = vec![(0usize, 0usize, 1usize), (0, 1, 1)];
    save_xlsx_edits(&p, &view, &bool_edits, true, false).unwrap();
    let again = open(&p).unwrap();
    assert_eq!(again[0].rows[0][1], "true", "typed bool re-reads as bool");
    assert_eq!(again[0].rows[1][1], "false");
    let book3 = crate::test_xlsx::read(&p).unwrap();
    let ws3 = book3.sheet_by_name("Sheet1").unwrap();
    assert!(!ws3.cell((2u32, 3u32)).unwrap().is_formula());
}

/// #1125: editing an `.xlsx` input cell and saving must clear stale cached
/// `<v>` results on formula cells (across all sheets) while keeping their
/// `<f>` formulas intact, set `fullCalcOnLoad="1"` on `<calcPr>` in
/// `xl/workbook.xml`, and display the formula (`=SUM(...)`) instead of the
/// stale total when reopened.
#[test]
fn xlsx_edit_clears_stale_formula_caches_and_sets_full_calc_on_load() {
    use std::io::Read as _;
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("budget.xlsx");
    let mut book = crate::test_xlsx::new_file();
    let ws = book.sheet_mut(0).unwrap();
    ws.set_name("Budget");
    ws.cell_mut((1, 2)).set_value("Item");
    ws.cell_mut((2, 2)).set_value("Amount");
    ws.cell_mut((1, 3)).set_value("Laptops");
    ws.cell_mut((2, 3)).set_value_number(4200.0);
    ws.cell_mut((1, 4)).set_value("Cloud");
    ws.cell_mut((2, 4)).set_value_number(1850.5);
    ws.cell_mut((1, 5)).set_value("Total");
    ws.cell_mut((2, 5))
        .set_formula("SUM(B3:B4)")
        .set_formula_result_number(6050.5);
    crate::test_xlsx::write(&book, &p).unwrap();

    let mut view = open(&p).unwrap();
    assert_eq!(view[0].rows[2][1], "6050.5");
    view[0].set_cell(0, 1, String::from("4500"));
    let report = save_xlsx_edits(&p, &view, &[(0, 0, 1)], false, false).unwrap();
    assert_eq!(report.written, 1);
    assert_eq!(report.cleared_formulas.len(), 1);
    assert_eq!(report.cleared_formulas[0].0, "Budget");
    assert_eq!(report.cleared_formulas[0].3, "SUM(B3:B4)");

    // 1) xl/workbook.xml has fullCalcOnLoad="1" on <calcPr>.
    let file = std::fs::File::open(&p).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();
    let mut wb_xml = String::new();
    archive
        .by_name("xl/workbook.xml")
        .unwrap()
        .read_to_string(&mut wb_xml)
        .unwrap();
    assert!(
        wb_xml.contains("fullCalcOnLoad=\"1\""),
        "xl/workbook.xml must carry fullCalcOnLoad=\"1\": {wb_xml}"
    );

    // 2) Formula stays intact in worksheet XML, with its stale cached result cleared.
    let book2 = crate::test_xlsx::read(&p).unwrap();
    let ws2 = book2.sheet_by_name("Budget").unwrap();
    let total = ws2.cell((2u32, 5u32)).unwrap();
    assert!(total.is_formula(), "formula must be preserved");
    assert_eq!(total.formula(), "SUM(B3:B4)");
    assert!(
        total.value().is_empty(),
        "stale cached total must be cleared, got {:?}",
        total.value()
    );

    // 3) Reopening in croft surfaces the formula rather than stale 6050.5.
    let reopened = open(&p).unwrap();
    assert_eq!(reopened[0].rows[0][1], "4500");
    assert_eq!(reopened[0].rows[2][1], "=SUM(B3:B4)");
}

/// The text of one zip member of the workbook at `path`.
fn zip_member(path: &std::path::Path, name: &str) -> String {
    use std::io::Read as _;
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut text = String::new();
    archive
        .by_name(name)
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    text
}

/// #1125: a save clears the cached result of every formula, shared ones
/// included, keeps each `<f>` as written, reports each cell's own
/// formula, and asks for a recalculation where the workbook had no
/// `<calcPr>`. Reopened, formulas outside the values' extent still show.
#[test]
fn an_xlsx_save_clears_every_formula_cache_shared_ones_included() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("shared.xlsx");
    xlsx_with(
        &p,
        r#"<row r="1"><c r="A1" t="inlineStr"><is><t>n</t></is></c><c r="B1"><f>SUM(A2:A3)</f><v>3</v></c></row><row r="2"><c r="A2"><v>1</v></c><c r="B2"><f t="shared" ref="B2:B3" si="0">A2*2</f><v>2</v></c></row><row r="3"><c r="A3"><v>2</v></c><c r="B3"><f t="shared" si="0"/><v>4</v></c><c r="C3" t="str"><f>"x"&amp;A3</f><v>x2</v></c></row>"#,
    );
    let mut view = open(&p).unwrap();
    assert_eq!(view[0].headers, ["n", "3", ""]);
    view[0].set_cell(0, 0, String::from("5"));
    let report = save_xlsx_edits(&p, &view, &[(0, 0, 0)], false, false).unwrap();
    assert_eq!(report.written, 1);
    let cleared: Vec<_> = report
        .cleared_formulas
        .iter()
        .map(|(s, r, c, f)| (s.as_str(), *r, *c, f.as_str()))
        .collect();
    assert_eq!(
        cleared,
        [
            ("Sheet1", 1, 2, "SUM(A2:A3)"),
            ("Sheet1", 2, 2, "A2*2"),
            ("Sheet1", 3, 2, "A3*2"),
            ("Sheet1", 3, 3, "\"x\"&A3"),
        ]
    );

    let sheet = zip_member(&p, "xl/worksheets/sheet1.xml");
    assert_strict_xml_valid(sheet.as_bytes());
    assert!(!sheet.contains("<v>3</v>"), "{sheet}");
    assert!(
        !sheet.contains("<v>4</v>") && !sheet.contains("x2"),
        "{sheet}"
    );
    assert!(
        !sheet.contains(r#"t="str""#),
        "a cleared result keeps no type: {sheet}"
    );
    assert!(sheet.contains(r#"<f t="shared" si="0"/>"#), "{sheet}");
    assert!(
        sheet.contains("<f>&quot;x&quot;&amp;A3</f>") || sheet.contains(r#"<f>"x"&amp;A3</f>"#),
        "{sheet}"
    );
    assert!(sheet.contains("<v>5</v>"), "the edit landed: {sheet}");
    let workbook = zip_member(&p, "xl/workbook.xml");
    assert!(
        workbook.contains(r#"<calcPr fullCalcOnLoad="1"/></workbook>"#),
        "{workbook}"
    );

    let reopened = open(&p).unwrap();
    let s = &reopened[0];
    assert_eq!(s.origin, (0, 0));
    assert_eq!(s.headers, ["n", "=SUM(A2:A3)", ""]);
    assert_eq!(s.rows, [["5", "=A2*2", ""], ["2", "=A3*2", "=\"x\"&A3"]]);
}

/// #1125: a formula with no cached result above, left of, below or right
/// of every value widens the grid to reach it instead of vanishing.
#[test]
fn uncached_formulas_outside_the_values_widen_the_grid() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("around.xlsx");
    xlsx_with(
        &p,
        r#"<row r="1"><c r="A1"><f>B2+1</f></c></row><row r="2"><c r="B2"><v>1</v></c><c r="C2"><v>2</v></c></row><row r="4"><c r="D4"><f>C2*2</f></c></row>"#,
    );
    let view = open(&p).unwrap();
    let s = &view[0];
    assert_eq!(s.origin, (0, 0));
    assert_eq!(s.headers, ["=B2+1", "", "", ""]);
    assert_eq!(
        s.rows,
        [["", "1", "2", ""], ["", "", "", ""], ["", "", "", "=C2*2"],]
    );
    assert_eq!(s.col_count(), 4);
}

/// #1125 (review): formulas count toward the cell budget like values, so
/// two at opposite corners are refused before any grid is built for them.
#[test]
fn an_xlsx_with_uncached_formulas_at_opposite_corners_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("corner-formulas.xlsx");
    xlsx_with(
        &p,
        r#"<row r="1"><c r="A1"><f>1+1</f></c></row><row r="1048576"><c r="XFD1048576"><f>2+2</f></c></row>"#,
    );
    let Err(err) = open(&p) else {
        panic!("must be refused");
    };
    let err = err.to_string();
    assert!(err.contains("too large"), "{err}");
}

/// #1125: a shared formula's index is only a key: one far past any real
/// group allocates nothing, and the group's cells still expand.
#[test]
fn a_huge_shared_formula_index_opens_and_expands() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("si.xlsx");
    xlsx_with(
        &p,
        r#"<row r="1"><c r="A1"><v>1</v></c><c r="B1"><f t="shared" ref="B1:B2" si="4000000000">A1*3</f></c></row><row r="2"><c r="A2"><v>2</v></c><c r="B2"><f t="shared" si="4000000000"/></c></row>"#,
    );
    let view = open(&p).unwrap();
    let s = &view[0];
    assert_eq!(s.headers, ["1", "=A1*3"]);
    assert_eq!(s.rows, [["2", "=A2*3"]]);
}

/// #1125: `fullCalcOnLoad="1"` joins an existing `<calcPr>` (replacing
/// any other value of it), or a new one goes where the schema orders it,
/// under the root's own prefix.
#[test]
fn full_calc_on_load_is_set_once_and_in_schema_order() {
    let patch = |xml: &str| {
        String::from_utf8(super::ensure_workbook_full_calc_on_load(xml.as_bytes()).unwrap())
            .unwrap()
    };
    assert_eq!(
        patch(r#"<workbook><sheets/><calcPr calcId="191029"/></workbook>"#),
        r#"<workbook><sheets/><calcPr calcId="191029" fullCalcOnLoad="1"/></workbook>"#
    );
    assert_eq!(
        patch(r#"<workbook><calcPr fullCalcOnLoad="0" calcId="1"></calcPr></workbook>"#),
        r#"<workbook><calcPr calcId="1" fullCalcOnLoad="1"></calcPr></workbook>"#
    );
    assert_eq!(
        patch(r#"<workbook><sheets/><definedNames/><pivotCaches/><extLst/></workbook>"#),
        r#"<workbook><sheets/><definedNames/><calcPr fullCalcOnLoad="1"/><pivotCaches/><extLst/></workbook>"#
    );
    assert_eq!(
        patch(r#"<x:workbook xmlns:x="urn:x"><x:sheets><x:sheet/></x:sheets></x:workbook>"#),
        r#"<x:workbook xmlns:x="urn:x"><x:sheets><x:sheet/></x:sheets><x:calcPr fullCalcOnLoad="1"/></x:workbook>"#
    );
}

/// Strict XML well-formedness check (matching start/end tags, including prefixes).
fn assert_strict_xml_valid(xml: &[u8]) {
    let mut reader = quick_xml::Reader::from_reader(xml);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(quick_xml::events::Event::Eof) => break,
            Ok(_) => {}
            Err(e) => panic!("invalid XML: {e}\n{}", String::from_utf8_lossy(xml)),
        }
        buf.clear();
    }
}

/// Prefixed OOXML worksheets (`<x:worksheet xmlns:x="...">`), including
/// self-closing `<x:row/>` and `<x:sheetData/>`, must keep their `x:`
/// prefix on every generated tag and closing tag so strict XML parsers
/// and Excel keep the edited cells in the spreadsheetml namespace.
#[test]
fn xlsx_patch_preserves_xml_namespace_prefix() {
    // 1. Editing both an existing prefixed cell and a self-closing `<x:row r="2"/>`
    //    plus inserting a brand-new row (`r="4"`).
    let xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<x:worksheet xmlns:x="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <x:sheetData>
<x:row r="1"><x:c r="A1" t="inlineStr"><x:is><x:t>ColA</x:t></x:is></x:c></x:row>
<x:row r="2"/>
<x:row r="3"><x:c r="A3" t="inlineStr"><x:is><x:t>Old</x:t></x:is></x:c></x:row>
  </x:sheetData>
</x:worksheet>"#;
    let mut edits = BTreeMap::new();
    edits.insert(2, BTreeMap::from([(1, String::from("Filled"))]));
    edits.insert(3, BTreeMap::from([(1, String::from("42"))]));
    edits.insert(4, BTreeMap::from([(1, String::from("true"))]));

    let patch =
        patch_worksheet_xml(xml, "Sheet1", edits, false, &mut FormulaBudget::new()).unwrap();
    assert_eq!(patch.written, 3);
    assert!(patch.formula_skipped.is_empty());
    assert_strict_xml_valid(&patch.xml);
    let out_str = String::from_utf8(patch.xml).unwrap();
    assert!(out_str.contains("<x:row r=\"2\"><x:c r=\"A2\" t=\"inlineStr\"><x:is><x:t>Filled</x:t></x:is></x:c></x:row>"), "{out_str}");
    assert!(
        out_str.contains("<x:c r=\"A3\"><x:v>42</x:v></x:c>"),
        "{out_str}"
    );
    assert!(
        out_str.contains("<x:row r=\"4\"><x:c r=\"A4\" t=\"b\"><x:v>1</x:v></x:c></x:row>"),
        "{out_str}"
    );
    assert!(!out_str.contains("<c "), "no unprefixed <c>: {out_str}");
    assert!(
        !out_str.contains("</row>"),
        "no unprefixed </row>: {out_str}"
    );

    // 2. Self-closing `<x:sheetData/>` must close with `</x:sheetData>`.
    let empty_sd = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<x:worksheet xmlns:x="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><x:sheetData/></x:worksheet>"#;
    let mut sd_edits = BTreeMap::new();
    sd_edits.insert(1, BTreeMap::from([(1, String::from("Hi"))]));
    let patch2 = patch_worksheet_xml(
        empty_sd,
        "Sheet1",
        sd_edits,
        false,
        &mut FormulaBudget::new(),
    )
    .unwrap();
    assert_eq!(patch2.written, 1);
    assert_strict_xml_valid(&patch2.xml);
    let out2_str = String::from_utf8(patch2.xml).unwrap();
    assert!(out2_str.contains("</x:sheetData>"), "{out2_str}");
    assert!(
        out2_str.contains("<x:row r=\"1\"><x:c r=\"A1\""),
        "{out2_str}"
    );
}

/// OOXML allows `<c>` elements to omit the `r` attribute, assigning columns
/// sequentially from the previous cell (ECMA-376 §18.3.1.4). Patching must
/// replace such cells in place rather than appending duplicate `<c>` nodes
/// out of order, while preserving styles and formula protection.
#[test]
fn xlsx_patch_handles_cells_without_r_attribute() {
    let xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
<row r="1"><c t="inlineStr"><is><t>Name</t></is></c><c t="inlineStr"><is><t>Val</t></is></c><c t="inlineStr"><is><t>Formula</t></is></c></row>
<row r="2"><c s="3" t="inlineStr"><is><t>Alice</t></is></c><c><v>10</v></c><c><f>B2*2</f><v>20</v></c><c s="4"/></row>
  </sheetData>
</worksheet>"#;
    let mut edits = BTreeMap::new();
    edits.insert(
        2,
        BTreeMap::from([
            (1, String::from("Bob")),
            (3, String::from("99")),
            (4, String::from("filled")),
        ]),
    );

    let patch =
        patch_worksheet_xml(xml, "Sheet1", edits, false, &mut FormulaBudget::new()).unwrap();
    assert_eq!(patch.written, 2, "A2 and D2 written; formula C2 skipped");
    assert_eq!(patch.formula_skipped, vec![String::from("Sheet1!C2")]);
    assert!(!patch.formula_overwritten);
    assert_strict_xml_valid(&patch.xml);
    let out_str = String::from_utf8(patch.xml).unwrap();
    assert!(
        !out_str.contains("Alice"),
        "old implicit-ref A2 must be replaced in place: {out_str}"
    );
    assert!(
        out_str.contains(
            "<c r=\"A2\" s=\"3\" t=\"inlineStr\"><is><t>Bob</t></is></c><c><v>10</v></c><c><f>B2*2</f><v>20</v></c><c r=\"D2\" s=\"4\" t=\"inlineStr\"><is><t>filled</t></is></c>"
        ),
        "exact in-place replacement in column order preserving styles: {out_str}"
    );
}

/// Overwriting a formula cell must drop stale `xl/calcChain.xml` and its
/// manifest/relationship links so Excel does not flag a repair error;
/// non-formula edits leave `xl/calcChain.xml` untouched.
#[test]
fn xlsx_formula_overwrite_drops_stale_calc_chain() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("with_calc_chain.xlsx");
    zip_of(
        &p,
        &[
            (
                "[Content_Types].xml",
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/calcChain.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.calcChain+xml"/>
</Types>"#,
            ),
            (
                "_rels/.rels",
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/calcChain" Target="calcChain.xml"/>
</Relationships>"#,
            ),
            (
                "xl/calcChain.xml",
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<calcChain xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><c r="B2" i="1"/></calcChain>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
<row r="1"><c r="A1" t="inlineStr"><is><t>Val</t></is></c><c r="B1" t="inlineStr"><is><t>Double</t></is></c></row>
<row r="2"><c r="A2"><v>5</v></c><c r="B2"><f>A2*2</f><v>10</v></c></row>
  </sheetData>
</worksheet>"#,
            ),
        ],
    );

    // 1. Editing only plain cell A2 keeps xl/calcChain.xml intact.
    let mut view = open(&p).unwrap();
    view[0].set_cell(0, 0, String::from("7"));
    save_xlsx_edits(&p, &view, &[(0, 0, 0)], false, false).unwrap();
    {
        let mut z = zip::ZipArchive::new(std::fs::File::open(&p).unwrap()).unwrap();
        assert!(
            z.by_name("xl/calcChain.xml").is_ok(),
            "non-formula edit preserves calcChain.xml"
        );
    }

    // 2. Overwriting formula cell B2 drops xl/calcChain.xml and cleans its
    //    [Content_Types].xml override and workbook.xml.rels relationship.
    view[0].set_cell(0, 1, String::from("14"));
    save_xlsx_edits(&p, &view, &[(0, 0, 1)], true, false).unwrap();
    {
        let mut z = zip::ZipArchive::new(std::fs::File::open(&p).unwrap()).unwrap();
        assert!(
            z.by_name("xl/calcChain.xml").is_err(),
            "stale calcChain.xml must be omitted after formula overwrite"
        );
        let mut rels = String::new();
        z.by_name("xl/_rels/workbook.xml.rels")
            .unwrap()
            .read_to_string(&mut rels)
            .unwrap();
        assert_strict_xml_valid(rels.as_bytes());
        assert!(!rels.contains("calcChain"), "rels cleaned: {rels}");
        assert!(rels.contains("worksheets/sheet1.xml"), "{rels}");

        let mut ct = String::new();
        z.by_name("[Content_Types].xml")
            .unwrap()
            .read_to_string(&mut ct)
            .unwrap();
        assert_strict_xml_valid(ct.as_bytes());
        assert!(!ct.contains("calcChain"), "content types cleaned: {ct}");
        assert!(ct.contains("/xl/worksheets/sheet1.xml"), "{ct}");
    }
    // Workbook still opens cleanly in both calamine and raw OOXML reader.
    let reopened = open(&p).unwrap();
    assert_eq!(reopened[0].rows[0][0], "7");
    assert_eq!(reopened[0].rows[0][1], "14");
    let book = crate::test_xlsx::read(&p).unwrap();
    assert_eq!(
        book.sheet_by_name("Sheet1")
            .unwrap()
            .cell((2u32, 2u32))
            .unwrap()
            .value(),
        "14"
    );
}

#[test]
fn excel_datetime_formats_dates_times_datetimes_durations_and_1904_epoch() {
    use calamine::{Data, ExcelDateTime, ExcelDateTimeType};

    // 1900 epoch: date-only, datetime, datetime with seconds, time-only, midnight.
    let date = ExcelDateTime::new(46266.0, ExcelDateTimeType::DateTime, false);
    assert_eq!(format_cell(&Data::DateTime(date)), "2026-09-01");

    let dt = ExcelDateTime::new(46268.73958333334, ExcelDateTimeType::DateTime, false);
    assert_eq!(format_cell(&Data::DateTime(dt)), "2026-09-03 17:45");

    let dt_secs = ExcelDateTime::new(46268.73975694444, ExcelDateTimeType::DateTime, false);
    assert_eq!(format_cell(&Data::DateTime(dt_secs)), "2026-09-03 17:45:15");

    let time = ExcelDateTime::new(0.3958333333333333, ExcelDateTimeType::DateTime, false);
    assert_eq!(format_cell(&Data::DateTime(time)), "09:30");

    let midnight = ExcelDateTime::new(0.0, ExcelDateTimeType::DateTime, false);
    assert_eq!(format_cell(&Data::DateTime(midnight)), "00:00");

    // Duration (`[h]:mm:ss`): positive > 24h and negative.
    let dur = ExcelDateTime::new(1.5, ExcelDateTimeType::TimeDelta, false);
    assert_eq!(format_cell(&Data::DateTime(dur)), "36:00:00");
    let neg_dur = ExcelDateTime::new(-0.25, ExcelDateTimeType::TimeDelta, false);
    assert_eq!(format_cell(&Data::DateTime(neg_dur)), "-6:00:00");

    // 1904 epoch: serial 44804 is 2026-09-01, serial 0 is 1904-01-01, fractional is time.
    let date_1904 = ExcelDateTime::new(44804.0, ExcelDateTimeType::DateTime, true);
    assert_eq!(format_cell(&Data::DateTime(date_1904)), "2026-09-01");
    let epoch_1904 = ExcelDateTime::new(0.0, ExcelDateTimeType::DateTime, true);
    assert_eq!(format_cell(&Data::DateTime(epoch_1904)), "1904-01-01");
    let time_1904 = ExcelDateTime::new(0.3958333333333333, ExcelDateTimeType::DateTime, true);
    assert_eq!(format_cell(&Data::DateTime(time_1904)), "09:30");
}

/// A one-row "Report" workbook (#1004): an order number, then a date
/// (`date_serial`), a time, a datetime, euros, 0%, 0.00% and dollars.
fn formatted_report_xlsx(
    dir: &Path,
    name: &str,
    date1904: bool,
    date_serial: &str,
) -> std::path::PathBuf {
    formatted_report_with_grid(dir, name, date1904, date_serial, None)
}

#[test]
fn xlsx_data_table_invalidates_only_its_results() {
    let xml = br#"<worksheet><sheetData><row r="2"><c r="B2"><v>41</v></c><c r="C2"><f t="dataTable" ref="$C$2:$D$3" r1="B2"/><v>4</v></c><c r="D2"><v>6</v></c></row><row r="3"><c r="B3"><v>42</v></c><c r="C3"><v>8</v></c><c r="D3"><v>10</v></c></row><row r="4"><c r="C4"><v>12</v></c></row></sheetData></worksheet>"#;
    let (saved, cleared) = clear_formula_caches(xml, "Report", &mut FormulaBudget::new())
        .unwrap()
        .unwrap();
    let xml = String::from_utf8(saved).unwrap();
    assert!(xml.contains(r#"t="dataTable""#));
    assert_eq!(
        cleared
            .iter()
            .map(|(_, r, c, _)| (*r, *c))
            .collect::<Vec<_>>(),
        [(2, 3), (2, 4), (3, 3), (3, 4)]
    );
    assert_eq!(xml.matches("<v>").count(), 3);
    for n in [41, 42, 12] {
        assert!(xml.contains(&format!("<v>{n}</v>")));
    }
}

#[test]
fn xlsx_grid_budget_counts_formula_ranges_across_sheets() {
    let mut remaining = MAX_SHEET_CELLS;
    let extent = streamed_extent(Some([0, 0, 999, 5999]), || Ok::<_, ()>(None)).unwrap();
    assert_eq!(extent, (1000, 6000));
    reserve_xlsx_grid(&mut remaining, "A", extent).unwrap();
    assert!(is_size_refusal(
        &reserve_xlsx_grid(&mut remaining, "B", extent).unwrap_err()
    ));
    assert_eq!(remaining, 4_000_000);
    reserve_xlsx_grid(&mut remaining, "C", (1000, 4000)).unwrap();
    assert_eq!(remaining, 0);
}

#[test]
fn xlsx_disjoint_ranges_expire_and_leave_gaps_untouched() {
    let xml = br#"<worksheet><sheetData>
    <row r="1"><c r="A1"><f t="array" ref="A1:B2">1</f><v>1</v></c><c r="D1"><f t="dataTable" ref="D1:D3"/><v>2</v></c></row>
    <row r="2"><c r="B2"><v>3</v></c><c r="C2"><v>4</v></c><c r="D2"><v>5</v></c></row>
    <row r="3"><c r="A3"><v>6</v></c><c r="B3"><v>7</v></c><c r="D3"><v>8</v></c></row>
    <row r="4"><c r="D4"><v>9</v></c></row></sheetData></worksheet>"#;
    let (_, cleared) = clear_formula_caches(xml, "Report", &mut FormulaBudget::new())
        .unwrap()
        .unwrap();
    assert_eq!(
        cleared
            .iter()
            .map(|(_, r, c, _)| (*r, *c))
            .collect::<Vec<_>>(),
        [(1, 1), (1, 4), (2, 2), (2, 4), (3, 4)]
    );
}

#[test]
fn xlsx_empty_result_ranges_count_towards_the_grid_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wide.xlsx");
    for kind in ["array", "dataTable"] {
        xlsx_with(
            &path,
            &format!(r#"<row r="1"><c r="A1"><f t="{kind}" ref="A1:XFD1048576">1</f></c></row>"#),
        );
        assert!(open(&path).is_err());
    }
}

#[test]
fn xlsx_shared_formulas_respect_one_budget_per_workbook_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared.xlsx");
    let cells = r#"<row r="1"><c r="A1"><v>1</v></c></row><row r="2"><c r="A2"><v>3</v></c><c r="B2"><f t="shared" ref="B2:B4" si="1">A2+A2+A2+A2+A2</f></c></row><row r="3"><c r="B3"><f t="shared" si="1"/></c></row><row r="4"><c r="B4"><f t="shared" si="1"/></c></row>"#;
    xlsx_with(&path, cells);
    assert!(matches!(
        read_calamine_workbook(&path, Kind::Xlsx, &mut FormulaBudget(90)),
        Err(WorkbookError::TooLarge(_))
    ));
    xlsx_with(
        &path,
        &cells
            .replace("</f>", "</f><v>15</v>")
            .replace(r#"si="1"/>"#, r#"si="1"/><v>15</v>"#),
    );
    let mut view = open(&path).unwrap();
    view[0].set_cell(0, 0, String::from("8"));
    let original = std::fs::read(&path).unwrap();
    let err = save_xlsx(
        &view,
        &[(0, 0, 0)],
        false,
        false,
        &original,
        &mut FormulaBudget(130),
    )
    .err()
    .unwrap();
    assert!(err.contains("formula memory limit"), "{err}");
}

#[test]
fn xlsx_manual_calculation_is_detected_and_preserved() {
    let xml = br#"<workbook><calcPr calcMode="manual"/></workbook>"#;
    assert!(workbook_manual_calculation(xml).unwrap());
    let patched = ensure_workbook_full_calc_on_load(xml).unwrap();
    assert!(workbook_manual_calculation(&patched).unwrap());
    assert!(
        !workbook_manual_calculation(br#"<workbook><calcPr calcMode="auto"/></workbook>"#).unwrap()
    );
}

#[test]
fn xlsx_array_followers_lose_cached_results_but_not_neighboring_values() {
    let xml = br#"<worksheet><sheetData><row r="2"><c r="C2"><f t="array" ref="C2:D3">A2:B3*2</f><v>4</v></c><c r="D2"><v>6</v></c></row><row r="3"><c r="B3"><v>42</v></c><c r="C3"><v>8</v></c><c r="D3"><v>10</v></c></row><row r="4"><c r="C4"><v>12</v></c></row></sheetData></worksheet>"#;
    let (saved, cleared) = clear_formula_caches(xml, "Report", &mut FormulaBudget::new())
        .unwrap()
        .unwrap();
    assert_eq!(
        cleared
            .iter()
            .map(|(_, r, c, _)| (*r, *c))
            .collect::<Vec<_>>(),
        [(2, 3), (2, 4), (3, 3), (3, 4)]
    );
    let saved = String::from_utf8(saved).unwrap();
    assert!(saved.contains("A2:B3*2"));
    assert!(saved.contains("<v>42</v>"));
    assert!(saved.contains("<v>12</v>"));
    assert_eq!(saved.matches("<v>").count(), 2);
}

#[test]
fn an_uncached_formula_shifts_the_raw_number_with_its_display() {
    let dir = tempfile::tempdir().unwrap();
    let p = formatted_report_with_grid(
        dir.path(),
        "shift.xlsx",
        false,
        "",
        Some(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
        <row r="1"><c r="A1"><f>B2+1</f></c></row>
        <row r="2"><c r="B2" s="5"><v>0.21</v></c></row>
        </sheetData></worksheet>"#,
        ),
    );
    let view = open(&p).unwrap();
    let data = &view[0];
    assert_eq!(data.headers[0], "=B2+1");
    assert_eq!(data.rows[0][1], "21%");
    assert_eq!(data.cell_value(0, 1), "0.21");
}

#[test]
fn xlsx_preview_formats_dates_times_percents_currency_and_1904_workbook() {
    let tmp = tempfile::tempdir().unwrap();
    let p1900 = formatted_report_xlsx(tmp.path(), "report1900.xlsx", false, "46266");
    let view = open(&p1900).unwrap();
    let row = &view[0].rows[0];
    assert_eq!(row[0], "1001");
    assert_eq!(row[1], "2026-09-01");
    assert_eq!(row[2], "09:30");
    assert_eq!(row[3], "2026-09-03 17:45");
    assert_eq!(row[4], "1,234.50 €");
    assert_eq!(row[5], "21%");
    assert_eq!(row[6], "21.50%");
    assert_eq!(row[7], "-$1,234.50");

    let p1904 = formatted_report_xlsx(tmp.path(), "report1904.xlsx", true, "44804");
    let view1904 = open(&p1904).unwrap();
    assert_eq!(view1904[0].rows[0][1], "2026-09-01");
    assert_eq!(view1904[0].rows[0][2], "09:30");
}

#[test]
fn a_formatted_xlsx_cell_edits_and_saves_as_the_number_it_holds() {
    let tmp = tempfile::tempdir().unwrap();
    let p = formatted_report_xlsx(tmp.path(), "report.xlsx", false, "46266");
    let mut view = open(&p).unwrap();
    let shown = view[0].rows[0].clone();
    let data = &view[0];
    // The editor starts from the number, not from what the cell shows.
    assert_eq!(data.rows[0][5], "21%");
    assert_eq!(data.cell_value(0, 5), "0.21");
    assert_eq!(data.cell_value(0, 1), "46266", "a date's serial");
    assert_eq!(data.cell_value(0, 3), "46268.73958333334");
    assert_eq!(data.cell_value(0, 7), "-1234.5");
    assert_eq!(
        data.cell_value(0, 0),
        "1001",
        "an unformatted cell is as shown"
    );

    // Every cell edited to what its editor started from.
    let mut cells = Vec::new();
    for c in 0..shown.len() {
        let value = view[0].cell_value(0, c).to_string();
        view[0].set_cell(0, c, value).unwrap();
        cells.push((0, 0, c));
    }
    save_xlsx_edits(&p, &view, &cells, false, false).unwrap();
    let again = open(&p).unwrap();
    assert_eq!(
        again[0].rows[0], shown,
        "the saved cells are the same numbers under the same formats"
    );

    // A new number keeps the cell's format: it shows as typed until the
    // workbook is read again.
    let mut view = again;
    view[0].set_cell(0, 5, String::from("0.3"));
    assert_eq!(view[0].rows[0][5], "0.3");
    assert_eq!(view[0].cell_value(0, 5), "0.3");
    save_xlsx_edits(&p, &view, &[(0, 0, 5)], false, false).unwrap();
    assert_eq!(open(&p).unwrap()[0].rows[0][5], "30%");
}

#[test]
fn number_formats_that_scale_or_run_too_long_are_left_to_the_default() {
    // Commas after the last digit placeholder divide by 1,000 each.
    for code in ["0.0,, \"M\"", "#,##0,", "0.00,", "#,##0.0,,\"M\""] {
        assert_eq!(parse_xlsx_num_fmt(code), None, "{code}");
    }
    assert_eq!(
        parse_xlsx_num_fmt("#,##0.0"),
        Some(XlsxNumFmt::Number {
            prefix: String::new(),
            suffix: String::new(),
            thousands: true,
            min_decimals: 1,
            max_decimals: 1,
        }),
        "a grouping comma still groups"
    );
    // A literal no longer than Excel takes is kept; a longer one is not.
    let fits = format!("0 \"{}\"", "x".repeat(MAX_NUM_FMT_CODE_CHARS - 4));
    assert!(parse_xlsx_num_fmt(&fits).is_some());
    let too_long = format!("0 \"{}\"", "x".repeat(MAX_NUM_FMT_CODE_CHARS));
    assert_eq!(parse_xlsx_num_fmt(&too_long), None);
}

fn make_minimal_xlsx(
    wb_entry: &str,
    rels_entry: &str,
    sheet_entry: &str,
    rel_target: &str,
    sheet_xml: &str,
) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut cursor);
        let opts = zip::write::SimpleFileOptions::default();
        z.start_file("[Content_Types].xml", opts).unwrap();
        z.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#,
        )
        .unwrap();
        z.start_file("_rels/.rels", opts).unwrap();
        z.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
        )
        .unwrap();
        z.start_file(wb_entry, opts).unwrap();
        z.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#,
        )
        .unwrap();
        z.start_file(rels_entry, opts).unwrap();
        z.write_all(
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="{rel_target}"/>
</Relationships>"#
            )
            .as_bytes(),
        )
        .unwrap();
        z.start_file(sheet_entry, opts).unwrap();
        z.write_all(sheet_xml.as_bytes()).unwrap();
        z.finish().unwrap();
    }
    cursor.into_inner()
}

#[test]
fn xlsx_save_handles_case_insensitive_zip_members() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("upper.xlsx");
    let sheet_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
<row r="1"><c r="A1" t="inlineStr"><is><t>Col</t></is></c></row>
<row r="2"><c r="A2"><v>10</v></c></row>
  </sheetData>
</worksheet>"#;
    let zip_bytes = make_minimal_xlsx(
        "XL/WORKBOOK.XML",
        "xl/_rels/WORKBOOK.XML.RELS",
        "XL/WORKSHEETS/SHEET1.XML",
        "worksheets/sheet1.xml",
        sheet_xml,
    );
    std::fs::write(&path, zip_bytes).unwrap();

    let data = Sheet {
        name: "Sheet1".to_string(),
        headers: vec!["Col".to_string()],
        rows: vec![vec!["42".to_string()]],
        ..Sheet::default()
    };
    let report = save_xlsx_edits(&path, &[data], &[(0, 0, 0)], false, false).unwrap();
    assert_eq!(report.written, 1);

    let saved = std::fs::read(&path).unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(saved)).unwrap();
    let mut out_xml = String::new();
    archive
        .by_name("XL/WORKSHEETS/SHEET1.XML")
        .unwrap()
        .read_to_string(&mut out_xml)
        .unwrap();
    assert!(out_xml.contains("<v>42</v>"), "xml:\n{out_xml}");
}

/// Overwriting a shared-formula master (explicit or implicit after a
/// self-closing row) materializes surviving dependents without disturbing
/// unrelated shared-formula groups.
#[test]
fn forced_edit_on_shared_formula_master_materializes_dependents() {
    let sheet_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
<row r="1">
  <c r="A1" t="inlineStr"><is><t>X</t></is></c>
  <c r="B1" t="inlineStr"><is><t>Y</t></is></c>
  <c r="C1" t="inlineStr"><is><t>Z</t></is></c>
</row>
<row r="2">
  <c r="A2"><v>10</v></c>
  <c r="B2"><f t="shared" ref="B2:B4" si="0">IF(A2&lt;100, $A$1 + A2*2, "A2")</f><v>20</v></c>
  <c r="C2"><f t="shared" ref="C2:C3" si="1">A2+1</f><v>11</v></c>
</row>
<row r="3">
  <c r="A3"><v>20</v></c>
  <c r="B3"><f t="shared" si="0"/><v>40</v></c>
  <c r="C3"><f t="shared" si="1"/><v>21</v></c>
</row>
<row r="4">
  <c r="A4"><v>30</v></c>
  <c r="B4"><f t="shared" si="0"></f><v>60</v></c>
</row>
  </sheetData>
</worksheet>"#;

    let edits = BTreeMap::from([(2u32, BTreeMap::from([(2u32, "999".to_string())]))]);
    let patch =
        patch_worksheet_xml(sheet_xml, "Sheet1", edits, true, &mut FormulaBudget::new()).unwrap();
    assert_eq!(patch.written, 1);
    assert!(patch.formula_skipped.is_empty());
    assert!(patch.formula_overwritten);
    let out = String::from_utf8(patch.xml).unwrap();
    assert!(out.contains(r#"<c r="B2"><v>999</v></c>"#), "{out}");
    assert!(
        !out.contains(r#"si="0""#),
        "no orphaned si=0 shared reference may remain:\n{out}"
    );
    assert!(
        out.contains(r#"<c r="B3"><f>IF(A3&lt;100, $A$1 + A3*2, &quot;A2&quot;)</f><v>40</v></c>"#),
        "B3 formula was not materialized accurately:\n{out}"
    );
    assert!(
        out.contains(r#"<c r="B4"><f>IF(A4&lt;100, $A$1 + A4*2, &quot;A2&quot;)</f><v>60</v></c>"#),
        "B4 formula was not materialized accurately:\n{out}"
    );
    assert!(
        out.contains(r#"<f t="shared" ref="C2:C3" si="1">A2+1</f>"#),
        "{out}"
    );
    assert!(out.contains(r#"<f t="shared" si="1"/>"#), "{out}");

    // Implicit shared-formula master after a self-closing <row r="2"/>.
    let implicit_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
<row r="1"><c r="A1" t="inlineStr"><is><t>Val</t></is></c></row>
<row r="2"/>
<row>
  <c><f t="shared" ref="A3:A4" si="0">B3*2</f><v>10</v></c>
</row>
<row>
  <c><f t="shared" si="0"/><v>20</v></c>
</row>
  </sheetData>
</worksheet>"#;
    let edits = BTreeMap::from([(3u32, BTreeMap::from([(1u32, "777".to_string())]))]);
    let patch = patch_worksheet_xml(
        implicit_xml,
        "Sheet1",
        edits,
        true,
        &mut FormulaBudget::new(),
    )
    .unwrap();
    assert_eq!(patch.written, 1);
    assert!(patch.formula_skipped.is_empty());
    assert!(patch.formula_overwritten);
    let out = String::from_utf8(patch.xml).unwrap();
    assert!(out.contains(r#"<c r="A3"><v>777</v></c>"#), "{out}");
    assert!(
        !out.contains(r#"si="0""#),
        "no orphaned si=0 shared reference may remain:\n{out}"
    );
    assert!(
        out.contains(r#"<c><f>B4*2</f><v>20</v></c>"#),
        "A4 dependent formula was not materialized accurately:\n{out}"
    );
}

/// Expanding a shared formula shifts whole-column (`A:A`, `$A:B`) and
/// whole-row (`1:1`, `$1:2`) ranges while leaving 3D sheet prefixes
/// (`AB:CD!A1`) intact and clamping out-of-bounds shifts to `#REF!`.
#[test]
fn shift_excel_formula_handles_whole_column_and_whole_row_ranges() {
    assert_eq!(shift_excel_formula("SUM(A:A)", 1, 0), "SUM(B:B)");
    assert_eq!(shift_excel_formula("SUM($A:B)", 2, 3), "SUM($A:D)");
    assert_eq!(
        shift_excel_formula("SUM(Sheet1!A:$B)", 1, 0),
        "SUM(Sheet1!B:$B)"
    );
    assert_eq!(shift_excel_formula("SUM(AB:CD!A1)", 1, 1), "SUM(AB:CD!B2)");
    assert_eq!(shift_excel_formula("SUM(A:B)", -1, 0), "SUM(#REF!)");

    assert_eq!(shift_excel_formula("SUM(1:1)", 0, 2), "SUM(3:3)");
    assert_eq!(shift_excel_formula("SUM($1:2)", 1, 3), "SUM($1:5)");
    assert_eq!(
        shift_excel_formula("SUM(Sheet1!1:$2)", 0, 1),
        "SUM(Sheet1!2:$2)"
    );
    assert_eq!(shift_excel_formula("SUM(1:2)", 0, -1), "SUM(#REF!)");

    let sheet_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
<row r="1">
  <c r="A1"><f t="shared" ref="A1:B1" si="0">SUM(A:A)</f><v>1</v></c>
  <c r="B1"><f t="shared" si="0"/><v>2</v></c>
</row>
<row r="2">
  <c r="A2"><f t="shared" ref="A2:A3" si="1">SUM(1:1)</f><v>3</v></c>
</row>
<row r="3">
  <c r="A3"><f t="shared" si="1"/><v>4</v></c>
</row>
  </sheetData>
</worksheet>"#;
    let edits = BTreeMap::from([
        (1u32, BTreeMap::from([(1u32, "99".to_string())])),
        (2u32, BTreeMap::from([(1u32, "88".to_string())])),
    ]);
    let patch =
        patch_worksheet_xml(sheet_xml, "Sheet1", edits, true, &mut FormulaBudget::new()).unwrap();
    let out = String::from_utf8(patch.xml).unwrap();
    assert!(
        out.contains(r#"<c r="B1"><f>SUM(B:B)</f><v>2</v></c>"#),
        "{out}"
    );
    assert!(
        out.contains(r#"<c r="A3"><f>SUM(2:2)</f><v>4</v></c>"#),
        "{out}"
    );
}
