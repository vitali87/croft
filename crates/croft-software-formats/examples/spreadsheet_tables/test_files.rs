//! The files that the tests of this program read.

use std::io::Write as _;
use std::path::Path;

/// A damaged zip (#2709): 16 bytes of junk in front shift every offset
/// the archive records, and its one entry claims, through its zip64
/// extra field, a local header at the last offset a u64 holds. Adding
/// the shift overflows, and the zip reader fails with its own "Archive
/// header is too large".
pub fn overflowing_zip(p: &Path) {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut buf);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("xl/workbook.xml", o).unwrap();
        z.write_all(b"<workbook/>").unwrap();
        z.finish().unwrap();
    }
    let mut bytes = buf.into_inner();
    let cd = bytes
        .windows(4)
        .position(|w| w == [0x50, 0x4b, 0x01, 0x02])
        .expect("a central directory entry");
    let name_len = u16::from_le_bytes([bytes[cd + 28], bytes[cd + 29]]) as usize;
    let extra_len = u16::from_le_bytes([bytes[cd + 30], bytes[cd + 31]]) as usize;
    // The local header offset becomes the zip64 sentinel, so the reader
    // takes it from the extra field instead.
    bytes[cd + 42..cd + 46].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut zip64 = vec![0x01, 0x00, 0x08, 0x00];
    zip64.extend_from_slice(&u64::MAX.to_le_bytes());
    let at = cd + 46 + name_len + extra_len;
    bytes.splice(at..at, zip64.iter().copied());
    bytes[cd + 30..cd + 32].copy_from_slice(&((extra_len + 12) as u16).to_le_bytes());
    let eocd = bytes
        .windows(4)
        .rposition(|w| w == [0x50, 0x4b, 0x05, 0x06])
        .expect("an end of central directory");
    let cd_size = u32::from_le_bytes(bytes[eocd + 12..eocd + 16].try_into().unwrap()) + 12;
    bytes[eocd + 12..eocd + 16].copy_from_slice(&cd_size.to_le_bytes());
    let mut out = vec![0u8; 16];
    out.extend_from_slice(&bytes);
    std::fs::write(p, out).unwrap();
}

pub fn formatted_report_with_grid(
    dir: &Path,
    name: &str,
    date1904: bool,
    date_serial: &str,
    grid: Option<&str>,
) -> std::path::PathBuf {
    formatted_report_with_calc(dir, name, date1904, date_serial, grid, false)
}

pub fn formatted_report_with_calc(
    dir: &Path,
    name: &str,
    date1904: bool,
    date_serial: &str,
    grid: Option<&str>,
    manual: bool,
) -> std::path::PathBuf {
    let calc = if manual {
        r#"<calcPr calcMode="manual"/>"#
    } else {
        ""
    };
    let p = dir.join(name);
    let mut z = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
    let o = zip::write::SimpleFileOptions::default();
    let wb_pr = if date1904 {
        r#"<workbookPr date1904="1"/>"#
    } else {
        ""
    };
    z.start_file("[Content_Types].xml", o).unwrap();
    z.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>
</Types>"#,
        )
        .unwrap();
    z.start_file("_rels/.rels", o).unwrap();
    z.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
        )
        .unwrap();
    z.start_file("xl/workbook.xml", o).unwrap();
    z.write_all(
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  {wb_pr}
  <sheets><sheet name="Report" sheetId="1" r:id="rId1"/></sheets>{calc}
</workbook>"#
            )
            .as_bytes(),
        )
        .unwrap();
    z.start_file("xl/_rels/workbook.xml.rels", o).unwrap();
    z.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#,
        )
        .unwrap();
    // cellXfs indices: 0=General, 1=yyyy-mm-dd, 2=hh:mm, 3=yyyy-mm-dd hh:mm,
    // 4=currency euro, 5=builtin 0% (id 9), 6=builtin 0.00% (id 10), 7=USD.
    z.start_file("xl/styles.xml", o).unwrap();
    z.write_all(
        r##"<?xml version="1.0" encoding="UTF-8"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <numFmts count="5">
<numFmt numFmtId="164" formatCode="yyyy-mm-dd"/>
<numFmt numFmtId="165" formatCode="hh:mm"/>
<numFmt numFmtId="166" formatCode="yyyy-mm-dd hh:mm"/>
<numFmt numFmtId="167" formatCode="#,##0.00 &quot;€&quot;"/>
<numFmt numFmtId="168" formatCode="$#,##0.00"/>
  </numFmts>
  <cellStyleXfs count="1"><xf numFmtId="0"/></cellStyleXfs>
  <cellXfs count="8">
<xf numFmtId="0"/>
<xf numFmtId="164" applyNumberFormat="1"/>
<xf numFmtId="165" applyNumberFormat="1"/>
<xf numFmtId="166" applyNumberFormat="1"/>
<xf numFmtId="167" applyNumberFormat="1"/>
<xf numFmtId="9" applyNumberFormat="1"/>
<xf numFmtId="10" applyNumberFormat="1"/>
<xf numFmtId="168" applyNumberFormat="1"/>
  </cellXfs>
</styleSheet>"##
            .as_bytes(),
    )
    .unwrap();
    z.start_file("xl/worksheets/sheet1.xml", o).unwrap();
    if let Some(grid) = grid {
        z.write_all(grid.as_bytes()).unwrap();
    } else {
        z.write_all(
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
<row r="1">
  <c r="A1" t="inlineStr"><is><t>Order</t></is></c>
  <c r="B1" t="inlineStr"><is><t>Date</t></is></c>
  <c r="C1" t="inlineStr"><is><t>Time</t></is></c>
  <c r="D1" t="inlineStr"><is><t>Stamp</t></is></c>
  <c r="E1" t="inlineStr"><is><t>Amount</t></is></c>
  <c r="F1" t="inlineStr"><is><t>Tax</t></is></c>
  <c r="G1" t="inlineStr"><is><t>Rate</t></is></c>
  <c r="H1" t="inlineStr"><is><t>Usd</t></is></c>
</row>
<row r="2">
  <c r="A2" s="0"><v>1001</v></c>
  <c r="B2" s="1"><v>{date_serial}</v></c>
  <c r="C2" s="2"><v>0.3958333333333333</v></c>
  <c r="D2" s="3"><v>46268.73958333334</v></c>
  <c r="E2" s="4"><v>1234.5</v></c>
  <c r="F2" s="5"><v>0.21</v></c>
  <c r="G2" s="6"><v>0.215</v></c>
  <c r="H2" s="7"><v>-1234.5</v></c>
</row>
  </sheetData>
</worksheet>"#
            )
            .as_bytes(),
        )
        .unwrap();
    }
    z.finish().unwrap();
    p
}
