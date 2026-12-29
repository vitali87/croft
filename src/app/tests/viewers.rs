//! Non-text viewers: images, PDF, spreadsheets, SQLite, archives, hex, docx
//! and extension viewers.

use super::*;

/// A database with one table `t` of `n` rows holding 1..=n.
fn sqlite_table_of(dir: &std::path::Path, n: usize) -> std::path::PathBuf {
    let p = dir.join("big.db");
    let conn = rusqlite::Connection::open(&p).unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE t (n INTEGER); WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL \
         SELECT x+1 FROM c WHERE x < {n}) INSERT INTO t SELECT x FROM c;"
    ))
    .unwrap();
    p
}

/// A WAL-mode database with one row, and the connection that wrote it,
/// kept open like a running app's so nothing checkpoints into the file.
fn wal_database(dir: &std::path::Path) -> (std::path::PathBuf, rusqlite::Connection) {
    let db = dir.join("app.db");
    let writer = rusqlite::Connection::open(&db).unwrap();
    writer
        .execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; \
             CREATE TABLE kv (k TEXT); INSERT INTO kv VALUES ('a');",
        )
        .unwrap();
    (db, writer)
}

fn sqlite_keys(app: &App) -> Vec<String> {
    let data = &app.editor.sheet.as_ref().expect("a SQLite tab").sheets[0];
    data.rows.iter().map(|r| r[0].clone()).collect()
}

/// #201 / #1222: SQLite batch paging (PageDown/PageUp at batch boundaries,
/// Ctrl+End/Ctrl+Home across batches, table-relative row numbering in the
/// rendered grid), plus the one-batch table and CSV negatives.
#[test]
fn sqlite_paging_ctrl_end_home_and_row_numbering() {
    let tmp = tempfile::tempdir().unwrap();
    let p = sqlite_table_of(tmp.path(), 2 * crate::sqlite_view::ROW_CAP + 7);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&p).unwrap();
    let view = app.editor.sheet.as_ref().unwrap();
    assert_eq!(view.sheets[0].row_count(), 500);
    assert!(view.sheets[0].name.contains("rows 1-500, more follow"));

    // PageDown at the bottom of a full batch fetches the next page; at the
    // end of page 2 it lands on the partial third page; PageUp steps back.
    {
        let sheet = &mut app.editor.sheet.as_mut().unwrap().sheets[0];
        sheet.cur_row = sheet.row_count() - 1;
    }
    app.handle_sheet_key(key(KeyCode::PageDown, KeyModifiers::NONE));
    let data = &app.editor.sheet.as_ref().unwrap().sheets[0];
    assert_eq!(data.row_count(), 500);
    assert!(data.name.contains("rows 501-1000"), "{}", data.name);
    assert_eq!(data.cell(0, 0), "501", "first value of page 2");

    {
        let sheet = &mut app.editor.sheet.as_mut().unwrap().sheets[0];
        sheet.cur_row = sheet.row_count() - 1;
    }
    app.handle_sheet_key(key(KeyCode::PageDown, KeyModifiers::NONE));
    let data = &app.editor.sheet.as_ref().unwrap().sheets[0];
    assert_eq!(data.row_count(), 7, "partial final batch loaded");
    assert!(data.name.ends_with("rows 1001-1007"), "{}", data.name);
    assert_eq!(data.cell(0, 0), "1001");

    {
        let sheet = &mut app.editor.sheet.as_mut().unwrap().sheets[0];
        (sheet.cur_row, sheet.scroll_row) = (0, 0);
    }
    app.handle_sheet_key(key(KeyCode::PageUp, KeyModifiers::NONE));
    assert!(
        app.editor.sheet.as_ref().unwrap().sheets[0]
            .name
            .contains("rows 501-1000")
    );
    {
        let sheet = &mut app.editor.sheet.as_mut().unwrap().sheets[0];
        (sheet.cur_row, sheet.scroll_row) = (0, 0);
    }
    app.handle_sheet_key(key(KeyCode::PageUp, KeyModifiers::NONE));
    assert!(
        app.editor.sheet.as_ref().unwrap().sheets[0]
            .name
            .contains("rows 1-500")
    );

    // Ctrl+End reaches the table's last row and renders table-relative row numbers.
    app.handle_sheet_key(key(KeyCode::End, KeyModifiers::CONTROL));
    let view = app.editor.sheet.as_ref().unwrap();
    assert_eq!(view.sqlite_pages[0].1, 2, "page index follows the jump");
    assert!(view.sheets[0].name.ends_with("rows 1001-1007"));
    assert_eq!(
        view.sheets[0].cell(view.sheets[0].cur_row, view.sheets[0].cur_col),
        "1007"
    );
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let dump: String = (0..buf.area.height)
        .map(|y| {
            let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
            row + "\n"
        })
        .collect();
    assert!(
        dump.contains(" 1007 ") && dump.contains("rows 1001–1007"),
        "{dump}"
    );

    // PageUp at the top of the last page still steps back one page, and Ctrl+Home returns to 1.
    {
        let view = app.editor.sheet.as_mut().unwrap();
        (view.sheets[0].cur_row, view.sheets[0].scroll_row) = (0, 0);
    }
    app.handle_sheet_key(key(KeyCode::PageUp, KeyModifiers::NONE));
    assert!(
        app.editor.sheet.as_ref().unwrap().sheets[0]
            .name
            .contains("rows 501-1000")
    );
    app.handle_sheet_key(key(KeyCode::Home, KeyModifiers::CONTROL));
    let data = &app.editor.sheet.as_ref().unwrap().sheets[0];
    assert!(
        data.name.contains("rows 1-500, more follow"),
        "{}",
        data.name
    );
    assert_eq!(data.cell(data.cur_row, data.cur_col), "1");

    // Negative (#1222): a one-batch table and a CSV stay within what is loaded.
    let small_tmp = tempfile::tempdir().unwrap();
    let small_db = sqlite_table_of(small_tmp.path(), 7);
    let mut app = App::new(small_tmp.path().to_path_buf()).unwrap();
    app.editor.open(&small_db).unwrap();
    app.handle_sheet_key(key(KeyCode::End, KeyModifiers::CONTROL));
    let data = &app.editor.sheet.as_ref().unwrap().sheets[0];
    assert_eq!(data.name, "t: 7 rows");
    assert_eq!(data.cell(data.cur_row, data.cur_col), "7");
    app.handle_sheet_key(key(KeyCode::PageDown, KeyModifiers::NONE));
    assert_eq!(app.status, "Last page");
    app.handle_sheet_key(key(KeyCode::Home, KeyModifiers::CONTROL));
    app.handle_sheet_key(key(KeyCode::PageUp, KeyModifiers::NONE));
    assert_eq!(app.editor.sheet.as_ref().unwrap().sqlite_pages[0].1, 0);
    let csv = small_tmp.path().join("s.csv");
    std::fs::write(&csv, "a,b\n1,2\n3,4\n").unwrap();
    app.editor.open(&csv).unwrap();
    app.handle_sheet_key(key(KeyCode::End, KeyModifiers::CONTROL));
    let data = &app.editor.sheet.as_ref().unwrap().sheets[0];
    assert_eq!((data.cur_row, data.cur_col), (1, 1));
    assert_eq!(data.row_base, 0);
}

/// #1643: the open-file poll watches a SQLite tab's `-wal` (and no other tab's),
/// a WAL commit reloads the tab even though `app.db` is untouched, and a sweep
/// with no new commit leaves the tab and its cursor alone.
#[test]
fn sqlite_wal_polling_and_reload_on_commit() {
    // Poll watches big.db-wal even before the WAL exists, never notes.txt-wal.
    let poll_tmp = tempfile::tempdir().unwrap();
    let db = sqlite_table_of(poll_tmp.path(), 3);
    let txt = poll_tmp.path().join("notes.txt");
    std::fs::write(&txt, "x\n").unwrap();
    let mut app = App::new(poll_tmp.path().to_path_buf()).unwrap();
    app.editor.open(&txt).unwrap();
    app.editor.open_in_new_tab(&db).unwrap();
    let polled = app.polled_open_file_paths();
    let real_dir = std::fs::canonicalize(poll_tmp.path()).unwrap();
    assert!(polled.contains(&real_dir.join("big.db-wal")), "{polled:?}");
    assert!(
        !polled.contains(&poll_tmp.path().join("notes.txt-wal"))
            && !polled.contains(&real_dir.join("notes.txt-wal")),
        "{polled:?}"
    );
    assert!(polled.contains(&db) && polled.contains(&txt));

    // WAL commit reloads while leaving app.db untouched; quiet sweep is a no-op.
    let tmp = tempfile::tempdir().unwrap();
    let (db, writer) = wal_database(tmp.path());
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&db).unwrap();
    assert_eq!(sqlite_keys(&app), ["a"]);
    let stamp = |p: &std::path::Path| {
        let m = std::fs::metadata(p).unwrap();
        (m.modified().unwrap(), m.len())
    };
    let before = stamp(&db);
    writer.execute("INSERT INTO kv VALUES ('b')", []).unwrap();
    assert_eq!(stamp(&db), before, "setup: the commit left app.db alone");
    assert!(app.reload_open_file_after_external_change());
    assert_eq!(sqlite_keys(&app), ["a", "b"]);

    // With no new commit, the sweep leaves the tab and cursor untouched.
    app.editor.sheet.as_mut().unwrap().sheets[0].cur_row = 1;
    assert!(!app.reload_open_file_after_external_change());
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].cur_row, 1);
    assert_eq!(sqlite_keys(&app), ["a", "b"]);
    drop(writer);
}

/// #1643: a database opened through a symlink has its write-ahead log
/// beside the real file, and a commit there still reloads the tab.
#[cfg(unix)]
#[test]
fn a_wal_commit_reloads_a_database_opened_through_a_symlink() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let (db, writer) = wal_database(&real);
    let link = tmp.path().join("link.db");
    std::os::unix::fs::symlink(&db, &link).unwrap();
    assert_eq!(
        crate::widgets::editor::sqlite_wal_path(&link),
        Some(std::fs::canonicalize(&real).unwrap().join("app.db-wal"))
    );
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&link).unwrap();
    assert_eq!(sqlite_keys(&app), ["a"]);
    writer.execute("INSERT INTO kv VALUES ('b')", []).unwrap();
    assert!(app.reload_open_file_after_external_change());
    assert_eq!(sqlite_keys(&app), ["a", "b"]);
    drop(writer);
}

/// #1643: a WAL commit's reload keeps the reader's table, page, cell and
/// scroll, and clamps them when the page no longer exists.
#[test]
fn a_wal_reload_keeps_the_sqlite_table_page_and_cell() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("app.db");
    let writer = rusqlite::Connection::open(&db).unwrap();
    writer
        .execute_batch(&format!(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; \
             CREATE TABLE a_small (k TEXT); INSERT INTO a_small VALUES ('a'); \
             CREATE TABLE z_big (n INTEGER, m INTEGER); WITH RECURSIVE c(x) AS \
             (SELECT 1 UNION ALL SELECT x+1 FROM c WHERE x < {}) \
             INSERT INTO z_big SELECT x, x FROM c;",
            crate::sqlite_view::ROW_CAP + 40
        ))
        .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&db).unwrap();
    app.editor.sheet.as_mut().unwrap().current_sheet = 1;
    app.sqlite_load_page(1, false);
    {
        let data = &mut app.editor.sheet.as_mut().unwrap().sheets[1];
        (data.cur_row, data.cur_col) = (30, 1);
        (data.scroll_row, data.scroll_col) = (20, 1);
    }
    writer
        .execute("INSERT INTO a_small VALUES ('b')", [])
        .unwrap();
    assert!(app.reload_open_file_after_external_change());
    let view = app.editor.sheet.as_ref().unwrap();
    assert_eq!(view.current_sheet, 1);
    assert_eq!(view.sqlite_pages[1], (String::from("z_big"), 1));
    let data = &view.sheets[1];
    assert_eq!(data.row_base, crate::sqlite_view::ROW_CAP);
    assert_eq!((data.cur_row, data.cur_col), (30, 1));
    assert_eq!((data.scroll_row, data.scroll_col), (20, 1));
    assert_eq!(view.sheets[0].rows.len(), 2, "the reload saw the commit");

    // The table shrinks below that page: back to its first, cell clamped.
    writer.execute("DELETE FROM z_big WHERE n > 5", []).unwrap();
    assert!(app.reload_open_file_after_external_change());
    let view = app.editor.sheet.as_ref().unwrap();
    assert_eq!(view.current_sheet, 1);
    assert_eq!(view.sqlite_pages[1].1, 0);
    let data = &view.sheets[1];
    assert_eq!((data.cur_row, data.cur_col), (4, 1));
    assert!(data.scroll_row <= data.cur_row);
    drop(writer);
}

#[test]
fn media_file_opens_as_an_info_card_and_save_refuses() {
    // #183: a WAV opens as the rendered info card (duration, rates), a
    // save refuses (#185 class), and junk with a media extension falls
    // through to the binary path instead of erroring.
    use std::io::Write as _;
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("tone.wav");
    let mut f = std::fs::File::create(&p).unwrap();
    let byte_rate = 16000u32;
    let data = vec![0u8; byte_rate as usize]; // 1 second
    let mut hdr = Vec::new();
    hdr.extend_from_slice(b"RIFF");
    hdr.extend_from_slice(&((36 + data.len()) as u32).to_le_bytes());
    hdr.extend_from_slice(b"WAVEfmt ");
    hdr.extend_from_slice(&16u32.to_le_bytes());
    hdr.extend_from_slice(&1u16.to_le_bytes());
    hdr.extend_from_slice(&1u16.to_le_bytes());
    hdr.extend_from_slice(&8000u32.to_le_bytes());
    hdr.extend_from_slice(&byte_rate.to_le_bytes());
    hdr.extend_from_slice(&2u16.to_le_bytes());
    hdr.extend_from_slice(&16u16.to_le_bytes());
    hdr.extend_from_slice(b"data");
    hdr.extend_from_slice(&(data.len() as u32).to_le_bytes());
    f.write_all(&hdr).unwrap();
    f.write_all(&data).unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&p).unwrap();
    let md = app
        .editor
        .markdown_preview
        .as_ref()
        .expect("media opens as the info card");
    assert!(md.media && md.doc_path.is_some());
    let all: String = md
        .lines
        .iter()
        .flat_map(|l| l.spans.iter())
        .map(|s| s.content.as_ref())
        .collect();
    assert!(all.contains("tone.wav"), "{all}");
    assert!(all.contains("8000 Hz"), "{all}");
    let before = std::fs::read(&p).unwrap();
    assert!(app.editor.save_to_disk().is_err(), "info card save refuses");
    assert_eq!(std::fs::read(&p).unwrap(), before);

    // Junk wearing .mp3: never a dead-end.
    let junk = tmp.path().join("noise.mp3");
    std::fs::write(&junk, b"\x00\x01 not audio").unwrap();
    let mut e = crate::widgets::editor::Editor::new();
    e.open(&junk).unwrap();
    assert!(e.hex.is_some(), "junk media falls to hex");
}

/// #1590: identify recordings by content even when renamed or larger than
/// the editor buffer cap. TypeScript shares the transport stream suffix.
#[test]
fn media_magic_routes_renamed_files_and_preserves_typescript() {
    let tmp = tempfile::tempdir().unwrap();
    let mut e = crate::widgets::editor::Editor::new();
    for (name, bytes) in [
        ("movie", b"\x1a\x45\xdf\xa3\x84webm".as_slice()),
        ("renamed.bin", b"OggS\0\0OpusHead"),
        ("capture.mkv", b"\x1a\x45\xdf\xa3\x88matroska"),
        ("music.oga", b"OggS\0\0\x01vorbis"),
        ("track.aif", b"FORM\0\0\0\0AIFF"),
        ("large.bin", b"RIFF\0\0\0\0AVI "),
    ] {
        let path = tmp.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        if name == "large.bin" {
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_len(64 << 20)
                .unwrap();
        }
        e.open(&path).unwrap();
        assert!(
            e.markdown_preview.as_ref().is_some_and(|md| md.media),
            "{name}"
        );
        assert!(e.save_to_disk().is_err());
    }
    let ts = tmp.path().join("film.ts");
    let mut data = vec![0; 188 * 3];
    for i in [0, 188, 376] {
        data[i] = 0x47;
        data[i + 3] = 0x10;
    }
    std::fs::write(&ts, data).unwrap();
    e.open(&ts).unwrap();
    assert!(e.markdown_preview.as_ref().is_some_and(|md| md.media));
    let source = tmp.path().join("source.ts");
    std::fs::write(&source, "export const count = 42;").unwrap();
    e.open(&source).unwrap();
    assert!(e.markdown_preview.is_none() && e.hex.is_none());
    assert_eq!(e.lines[0], "export const count = 42;");
}

/// #181 / #200 / #1979: `.docx` and Word 97-2003 `.doc` open as read-only
/// rendered previews whose saves refuse, while HTML-named `.doc` falls back to
/// text and truncated compound `.doc` falls back to hex.
#[test]
fn docx_and_word97_doc_render_read_only_and_fall_back() {
    use std::io::Write as _;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    let preview_text = |app: &App| -> String {
        app.editor
            .markdown_preview
            .as_ref()
            .expect("opens rendered")
            .lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .map(|s| s.content.as_ref())
            .collect()
    };

    // .docx opens rendered and refuses saves.
    let docx = tmp.path().join("memo.docx");
    {
        let f = std::fs::File::create(&docx).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("word/document.xml", o).unwrap();
        z.write_all(
            br#"<w:document xmlns:w="x"><w:body>
<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Memo Title</w:t></w:r></w:p>
<w:p><w:hyperlink r:id="docs"><w:r><w:t>memo body</w:t></w:r></w:hyperlink></w:p></w:body></w:document>"#,
        )
        .unwrap();
        z.start_file("word/_rels/document.xml.rels", o).unwrap();
        z.write_all(br#"<Relationships><Relationship Id="docs" Type="word/hyperlink" Target="https://example.org/memo" TargetMode="External"/></Relationships>"#).unwrap();
        z.finish().unwrap();
    }
    app.editor.open(&docx).unwrap();
    assert!(
        app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .doc_path
            .is_some()
    );
    let all = preview_text(&app);
    assert!(
        all.contains("Memo Title") && all.contains("memo body"),
        "{all}"
    );
    assert_eq!(
        app.editor.markdown_preview.as_ref().unwrap().links.links[0].dest,
        "https://example.org/memo"
    );
    let before = std::fs::read(&docx).unwrap();
    assert!(app.editor.save_to_disk().is_err(), "docx save refuses");
    assert_eq!(std::fs::read(&docx).unwrap(), before);

    // Word 97 .doc opens rendered, hides field codes, and refuses saves.
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("crates/croft-software-formats/src/word97/testdata/report.doc");
    let doc = tmp.path().join("report.doc");
    std::fs::copy(&fixture, &doc).unwrap();
    app.editor.open(&doc).unwrap();
    assert!(app.editor.hex.is_none(), "not the hex viewer");
    let all = preview_text(&app);
    for text in ["Quarterly report", "North", "1,200", "日本語"] {
        assert!(all.contains(text), "{text:?} missing from {all}");
    }
    assert!(!all.contains("HYPERLINK"), "field codes stay hidden");
    let before = std::fs::read(&doc).unwrap();
    assert!(app.editor.save_to_disk().is_err(), ".doc save refuses");
    assert_eq!(std::fs::read(&doc).unwrap(), before);

    // Non-Word .doc fallbacks: HTML opens as text, truncated OLE opens as hex.
    let page = tmp.path().join("page.doc");
    std::fs::write(&page, "<html><body>Hello</body></html>\n").unwrap();
    app.editor.open(&page).unwrap();
    assert!(app.editor.markdown_preview.is_none() && app.editor.hex.is_none());
    assert_eq!(app.editor.lines[0], "<html><body>Hello</body></html>");

    let broken = tmp.path().join("broken.doc");
    std::fs::write(&broken, &std::fs::read(&fixture).unwrap()[..3000]).unwrap();
    app.editor.open(&broken).unwrap();
    assert!(app.editor.markdown_preview.is_none());
    assert!(app.editor.hex.is_some(), "a broken .doc opens as bytes");
}

/// #179: archive browser lists & extracts members, sniffs misnamed zips by
/// content, extracts same-named members from two archives separately with
/// disambiguated tab labels, and re-opens read-only extracted copies.
#[test]
fn archive_browser_extraction_sniffing_and_disambiguation() {
    use std::io::Write as _;
    let tmp = tempfile::tempdir().unwrap();
    let write_zip = |name: &str, member: &str, body: &[u8]| {
        let p = tmp.path().join(name);
        let f = std::fs::File::create(&p).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file(member, opts).unwrap();
        z.write_all(body).unwrap();
        z.finish().unwrap();
        p
    };

    // Standard zip listing and member extraction.
    let zp = write_zip("bundle.zip", "notes/inner.txt", b"member text");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&zp).unwrap();

    // It comes from the archive it was chosen in, also when another tab comes
    // in front while the prompt is open.
    app.handle_archive_key(key(KeyCode::Char('e'), KeyModifiers::NONE));
    let prompt = app.input_prompt.take().expect("asks where to");
    let other = write_zip("other.zip", "notes/inner.txt", b"another text");
    app.editor.open(&other).unwrap();
    let to = tmp.path().join("out");
    app.input_prompt = Some(prompt.with_value(to.display().to_string()));
    app.submit_input_prompt();
    let got = std::fs::read_to_string(to.join("notes/inner.txt")).unwrap();
    assert_eq!(got, "member text");
    app.editor.open(&zp).unwrap();

    let view = app.editor.archive.as_ref().expect("zip opens as a browser");
    assert_eq!(view.entries.len(), 1);
    assert_eq!(view.entries[0].path, "notes/inner.txt");
    app.handle_archive_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        app.editor.archive.is_none(),
        "member opened: {}",
        app.status
    );
    assert_eq!(app.editor.lines, ["member text"]);
    assert!(app.status.contains("bundle.zip"), "{}", app.status);

    // Misnamed zip routes to the archive browser by magic bytes.
    let bin = write_zip("data.bin", "x.txt", b"in");
    let mut ed = crate::widgets::editor::Editor::new();
    ed.open(&bin).unwrap();
    assert!(
        ed.archive.is_some(),
        "sniffed zip lands in browser, not hex"
    );

    // Same member path in two wheels extracts separately and disambiguates tabs.
    let w1 = write_zip(
        "pkg-1.0-py3-none-any.whl",
        "pkg/__init__.py",
        b"VERSION = \"1.0\"\n",
    );
    let w2 = write_zip(
        "pkg-1.1-py3-none-any.whl",
        "pkg/__init__.py",
        b"VERSION = \"1.1\"\n",
    );
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&w1).unwrap();
    app.handle_archive_key(key(KeyCode::Enter, KeyModifiers::NONE));
    let p1 = app.editor.path.clone().expect("first extracted path");
    assert_eq!(app.editor.lines, ["VERSION = \"1.0\""]);
    #[cfg(unix)]
    assert!(
        app.editor.write_protected,
        "extracted archive member should open read-only"
    );

    app.editor.open(&w2).unwrap();
    app.handle_archive_key(key(KeyCode::Enter, KeyModifiers::NONE));
    let p2 = app.editor.path.clone().expect("second extracted path");
    assert_eq!(app.editor.lines, ["VERSION = \"1.1\""]);
    assert_ne!(p1, p2, "two archives must extract into separate paths");
    assert_eq!(std::fs::read_to_string(&p1).unwrap(), "VERSION = \"1.0\"\n");
    assert_eq!(std::fs::read_to_string(&p2).unwrap(), "VERSION = \"1.1\"\n");

    let labels = app.editor.tab_display_labels();
    assert!(
        labels
            .iter()
            .any(|l| l.contains("pkg-1.0-py3-none-any.whl")),
        "first member tab disambiguated: {labels:?}"
    );
    assert!(
        labels
            .iter()
            .any(|l| l.contains("pkg-1.1-py3-none-any.whl")),
        "second member tab disambiguated: {labels:?}"
    );

    // Re-opening the same read-only (0o444) member from the first archive works.
    app.editor.open(&w1).unwrap();
    app.handle_archive_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.editor.lines, ["VERSION = \"1.0\""]);
    assert_eq!(app.editor.path.as_ref(), Some(&p1));
}

/// Whether poppler can render pages and read their links here; says why
/// not when it cannot.
fn pdf_links_readable() -> bool {
    let readable = crate::pdf::detect_backend() == Some(crate::pdf::PdfBackend::PdftoppmCli)
        && !crate::pdf::page_links(std::path::Path::new("/nonexistent"), 1)
            .err()
            .is_some_and(|e| e.to_string().contains("install poppler"));
    if !readable {
        eprintln!("skipping: poppler (pdftoppm + pdftohtml) not installed");
    }
    readable
}

/// A minimal two-page PDF whose page 1 carries the text "go to two" under a
/// GoTo link annotation targeting page 2. Hand-assembled (correct xref
/// offsets included) so the test needs no pdflatex, only poppler to read it.
fn two_page_pdf_with_internal_link() -> Vec<u8> {
    let s1 = b"BT /F1 12 Tf 20 50 Td (go to two) Tj ET";
    let s2 = b"BT /F1 12 Tf 20 50 Td (second page) Tj ET";
    let objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R \
           /Resources << /Font << /F1 6 0 R >> >> /Annots [7 0 R] >>"
            .to_vec(),
        [
            format!("<< /Length {} >>\nstream\n", s1.len()).into_bytes(),
            s1.to_vec(),
            b"\nendstream".to_vec(),
        ]
        .concat(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 8 0 R \
           /Resources << /Font << /F1 6 0 R >> >> >>"
            .to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        b"<< /Type /Annot /Subtype /Link /Rect [18 44 92 64] /Border [0 0 0] \
           /A << /S /GoTo /D [5 0 R /Fit] >> >>"
            .to_vec(),
        [
            format!("<< /Length {} >>\nstream\n", s2.len()).into_bytes(),
            s2.to_vec(),
            b"\nendstream".to_vec(),
        ]
        .concat(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objs.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in &offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// #2824: clicking an internal PDF link through the real overlay geometry flips
/// asynchronously to its target page, while a pending click is dropped if the
/// user switches tabs before the links arrive.
#[test]
fn pdf_internal_link_click_and_tab_switch_cancellation() {
    use crossterm::event::{MouseButton, MouseEventKind};
    if !pdf_links_readable() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let pdf = tmp.path().join("linked.pdf");
    std::fs::write(&pdf, two_page_pdf_with_internal_link()).unwrap();
    let notes = tmp.path().join("notes.txt");
    std::fs::write(&notes, "notes\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.cell_pixel = Some((10, 20));
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.editor.open_pinned(&pdf).unwrap();
    settle_pdf(&mut app);

    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let layout = app.overlays.editor[0]
        .layout()
        .expect("rendering a PDF tab bakes the image overlay")
        .clone();
    let image = app.editor.image.as_ref().unwrap();
    let (px_w, px_h) = (image.pixel_w, image.pixel_h);
    let (mut col, mut row) = (0u16, 0u16);
    'outer: for r in 0..layout.cell_h {
        for c in 0..layout.cell_w {
            if let Some((x0, y0, x1, y1)) = crate::iterm2_inline::cell_source_fraction(
                (c, r),
                (10, 20),
                (layout.cell_w, layout.cell_h),
                (px_w, px_h),
            ) && x0 <= 0.22
                && 0.22 < x1
                && y0 <= 0.47
                && 0.47 < y1
            {
                (col, row) = (layout.cell_x + c, layout.cell_y + r);
                break 'outer;
            }
        }
    }
    assert!(col > 0, "some cell must cover the link's page position");
    assert_eq!(app.editor.pdf_page(), Some(1));
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    assert_eq!(
        app.editor.pdf_page(),
        Some(1),
        "the click must not wait for the links"
    );
    settle_pdf(&mut app);
    assert_eq!(
        app.editor.pdf_page(),
        Some(2),
        "clicking the internal link flips to page 2; status: {}",
        app.status
    );

    // Leaving the tab while links are in flight drops the pending click.
    let on_the_link = (0.2, 0.45, 0.25, 0.5);
    app.jump_pdf_page(1);
    settle_pdf(&mut app);
    app.editor.read_pdf_links_for(on_the_link);
    app.editor.open_pinned(&notes).unwrap();
    settle_pdf(&mut app);
    let pdf_tab = app
        .editor
        .editors
        .iter()
        .position(|ed| ed.pdf_page().is_some())
        .expect("the PDF tab stays open");
    app.editor.select(pdf_tab);
    settle_pdf(&mut app);
    assert_eq!(
        app.editor.pdf_page(),
        Some(1),
        "a click left behind on a tab must not act when the user returns"
    );
}

/// `stock.csv` open in the grid, as #1140 repros it.
fn stock_sheet_app() -> (tempfile::TempDir, std::path::PathBuf, App) {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("stock.csv");
    std::fs::write(&p, "item,qty\nbolt,4\nnut,9\nwasher,25\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&p).unwrap();
    assert!(app.editor.sheet.is_some());
    (tmp, p, app)
}

/// stock.csv from #1137: the widget row's unquoted `1,200` gives it the
/// only third field, so deleting it shrinks the sheet to two columns.
fn sheet_app_on_stock_csv() -> (tempfile::TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("stock.csv");
    std::fs::write(&p, "item,qty\nbolt,4\nwidget,1,200\nnut,9\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&p).unwrap();
    (tmp, app)
}

fn sheet_cursor(app: &App) -> (usize, usize) {
    let sheet = app.editor.sheet.as_ref().expect("a spreadsheet tab");
    let data = &sheet.sheets[sheet.current_sheet];
    (data.cur_row, data.cur_col)
}

fn sheet_scroll(app: &App) -> (usize, usize) {
    let sheet = app.editor.sheet.as_ref().expect("a spreadsheet tab");
    let data = &sheet.sheets[sheet.current_sheet];
    (data.scroll_row, data.scroll_col)
}

/// #177 / #963 / #1137 / #1375 / #1618: CSV grid editing (type-to-replace, F2
/// append, Esc cancel, non-ASCII first key, quoted-row preservation) and
/// SheetDeleteRow column clamping.
#[test]
fn csv_sheet_editing_f2_unicode_quoting_and_structure_ops() {
    use crate::widgets::command_palette::Command;

    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("data.csv");
    std::fs::write(&p, "a,b\n1,2\n3,4\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&p).unwrap();
    assert!(app.editor.sheet.is_some());

    // Type-to-replace, commit-and-advance, dirty mirroring, save.
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    app.handle_sheet_key(key(KeyCode::Char('9'), KeyModifiers::NONE));
    assert!(app.editor.sheet.as_ref().unwrap().editing.is_some());
    app.handle_sheet_key(key(KeyCode::Char('!'), KeyModifiers::NONE));
    app.handle_sheet_key(key(KeyCode::Enter, KeyModifiers::NONE));
    let view = app.editor.sheet.as_ref().unwrap();
    assert_eq!(view.sheets[0].cell(0, 1), "9!");
    assert_eq!(view.sheets[0].cur_row, 1, "Enter advances down");
    assert!(view.dirty && app.editor.dirty);
    app.save();
    assert!(!app.editor.dirty);
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "a,b\n1,9!\n3,4\n");

    // #1618: F2 opens the cell editor through handle_editor_key with caret at end.
    app.handle_editor_key(key(KeyCode::F(2), KeyModifiers::NONE));
    let editing = app.editor.sheet.as_ref().unwrap().editing.as_ref();
    assert_eq!(
        editing.map(|e| (e.value.as_str(), e.cursor)),
        Some(("4", 1))
    );
    app.handle_editor_key(key(KeyCode::Char('2'), KeyModifiers::NONE));
    app.handle_editor_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        app.editor.sheet.as_ref().unwrap().sheets[0].cell(1, 1),
        "42"
    );
    app.save();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "a,b\n1,9!\n3,42\n");

    // Structure op on row 1, then Esc cancels an edit without committing.
    app.sheet_structure_op(Command::SheetDeleteRow);
    assert!(app.editor.dirty);
    app.save();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "a,b\n1,9!\n");
    app.handle_sheet_key(key(KeyCode::Char('x'), KeyModifiers::NONE));
    app.handle_sheet_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.editor.sheet.as_ref().unwrap().editing.is_none());
    assert_eq!(
        app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 1),
        "9!"
    );

    // #963 + #1375: non-ASCII first keys (diacritic + CJK) and fully quoted CSV
    // preservation (only edited lines change, still quoted).
    let quoted = tmp.path().join("scores.csv");
    let src = "\"id\",\"name\",\"city\"\n\"1\",\"Ada\",\"Oslo\"\n\"2\",\"Grace\",\"New York\"\n\"3\",\"Linus\",\"Helsinki\"\n";
    std::fs::write(&quoted, src).unwrap();
    app.editor.open(&quoted).unwrap();
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    type_into_sheet(&mut app, "Ölberg");
    app.handle_sheet_key(key(KeyCode::Enter, KeyModifiers::NONE));
    type_into_sheet(&mut app, "東京");
    app.handle_sheet_key(key(KeyCode::Enter, KeyModifiers::NONE));
    app.save();
    assert!(!app.editor.dirty);
    assert_eq!(
        std::fs::read_to_string(&quoted).unwrap(),
        src.replace("\"Oslo\"", "\"Ölberg\"")
            .replace("\"New York\"", "\"東京\"")
    );

    // #1137: deleting a non-widest row keeps the caret column, while deleting
    // the only row reaching the last column clamps the caret inside the sheet.
    let (_tmp1, mut app) = sheet_app_on_stock_csv();
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    app.sheet_structure_op(Command::SheetDeleteRow);
    let data = &app.editor.sheet.as_ref().unwrap().sheets[0];
    assert_eq!(data.col_count(), 3);
    assert_eq!((data.cur_row, data.cur_col), (0, 1));
    assert_eq!(data.cell(0, 0), "widget");

    let (_tmp2, mut app) = sheet_app_on_stock_csv();
    app.handle_sheet_key(key(KeyCode::Down, KeyModifiers::NONE));
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    let data = &app.editor.sheet.as_ref().unwrap().sheets[0];
    assert_eq!((data.cur_row, data.cur_col, data.col_count()), (1, 2, 3));
    app.sheet_structure_op(Command::SheetDeleteRow);
    let data = &app.editor.sheet.as_ref().unwrap().sheets[0];
    assert_eq!(data.col_count(), 2);
    assert_eq!(data.cur_col, 1, "caret moves onto the last column left");
    assert!(data.scroll_col <= data.cur_col);
    assert_eq!(data.cell(1, 0), "nut");
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    app.handle_sheet_key(key(KeyCode::Left, KeyModifiers::NONE));
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
}

/// #1037: Ctrl/Cmd+Z, Ctrl/Cmd+Shift+Z, Ctrl+Y, and Command Palette Undo/Redo
/// revert and reapply sheet cell edits, Delete clears, row/column structure
/// edits, and sorts, and clear the dirty mark when returning to saved state.
#[test]
fn sheet_undo_and_redo_cover_cell_edits_delete_structure_ops_and_palette() {
    use crate::widgets::command_palette::Command;

    let tmp = tempfile::tempdir().unwrap();
    let csv = tmp.path().join("sales.csv");
    std::fs::write(&csv, "region,q1,q2\nnorth,10,12\nsouth,7,9\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&csv).unwrap();

    // Move to "10" at (0, 1), type "x", commit with Enter.
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    type_into_sheet(&mut app, "x");
    app.handle_sheet_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 1), "x");
    assert!(app.editor.dirty);

    // Ctrl+Z restores "10", returns cursor to (0, 1), and clears dirty.
    app.handle_sheet_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert_eq!(app.status, "Undo");
    {
        let sheet = &app.editor.sheet.as_ref().unwrap().sheets[0];
        assert_eq!(sheet.cell(0, 1), "10");
        assert_eq!((sheet.cur_row, sheet.cur_col), (0, 1));
    }
    assert!(!app.editor.dirty);

    // Nothing left to undo.
    app.handle_sheet_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert_eq!(app.status, "Nothing to undo");

    // Ctrl+Y redoes "x".
    app.handle_sheet_key(key(KeyCode::Char('y'), KeyModifiers::CONTROL));
    assert_eq!(app.status, "Redo");
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 1), "x");
    assert!(app.editor.dirty);

    // Command Palette Undo / Redo route through the sheet stack too.
    app.run_command(Command::Undo);
    assert_eq!(app.status, "Undo");
    assert_eq!(
        app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 1),
        "10"
    );
    assert!(!app.editor.dirty);
    app.run_command(Command::Redo);
    assert_eq!(app.status, "Redo");
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 1), "x");
    assert!(app.editor.dirty);

    // Delete clears the cell and is undoable via Cmd+Z and redoable via Cmd+Shift+Z.
    app.handle_sheet_key(key(KeyCode::Delete, KeyModifiers::NONE));
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 1), "");
    app.handle_sheet_key(key(KeyCode::Char('z'), KeyModifiers::SUPER));
    assert_eq!(app.status, "Undo");
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 1), "x");
    app.handle_sheet_key(key(
        KeyCode::Char('Z'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ));
    assert_eq!(app.status, "Redo");
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 1), "");

    // Ctrl+Z while typing uncommitted text cancels the open cell editor first.
    type_into_sheet(&mut app, "mistake");
    assert!(app.editor.sheet.as_ref().unwrap().editing.is_some());
    app.handle_sheet_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert!(app.editor.sheet.as_ref().unwrap().editing.is_none());
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 1), "");

    // Revert both prior edits back to clean saved state before testing structure ops.
    app.run_command(Command::Undo);
    app.run_command(Command::Undo);
    assert!(!app.editor.dirty);
    assert_eq!(
        app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 1),
        "10"
    );

    // Row delete, row insert, col delete, col insert, and sort all undo cleanly.
    app.sheet_structure_op(Command::SheetDeleteRow);
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].row_count(), 1);
    app.run_command(Command::Undo);
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].row_count(), 2);
    assert_eq!(
        app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 0),
        "north"
    );
    assert!(!app.editor.dirty);

    app.sheet_structure_op(Command::SheetInsertRowBelow);
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].row_count(), 3);
    app.run_command(Command::Undo);
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].row_count(), 2);
    assert!(!app.editor.dirty);

    app.sheet_structure_op(Command::SheetDeleteCol);
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].col_count(), 2);
    app.run_command(Command::Undo);
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].col_count(), 3);
    assert_eq!(
        app.editor.sheet.as_ref().unwrap().sheets[0].headers[1],
        "q1"
    );
    assert_eq!(
        app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 1),
        "10"
    );
    assert!(!app.editor.dirty);

    app.sheet_structure_op(Command::SheetInsertColRight);
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].col_count(), 4);
    app.run_command(Command::Undo);
    assert_eq!(app.editor.sheet.as_ref().unwrap().sheets[0].col_count(), 3);
    assert!(!app.editor.dirty);

    app.run_command(Command::SheetSortByColumn);
    assert_eq!(
        app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 0),
        "south"
    );
    app.run_command(Command::Undo);
    assert_eq!(
        app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 0),
        "north"
    );
    assert!(!app.editor.dirty);
}

/// #1037: on xlsx workbooks, undoing a cell edit before saving drops it from
/// `cell_edits` (so untouched/formula cells are never rewritten), while
/// undoing past a save re-dirties the tab and re-queues the cell for saving.
#[test]
fn sheet_undo_across_save_and_xlsx_cell_edits_tracking() {
    let (_tmp, p, mut app) = prices_xlsx_app();
    let original = app.editor.sheet.as_ref().unwrap().sheets[0]
        .cell(0, 1)
        .to_string();

    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    type_into_sheet(&mut app, "55");
    app.handle_sheet_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        app.editor.sheet.as_ref().unwrap().cell_edits,
        vec![(0, 0, 1)]
    );
    assert!(app.editor.dirty);

    // Undo before saving clears both `dirty` and `cell_edits`.
    app.handle_sheet_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert!(!app.editor.dirty);
    assert!(app.editor.sheet.as_ref().unwrap().cell_edits.is_empty());
    assert_eq!(
        app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 1),
        original
    );

    // Redo re-queues the edit, then save writes "55" to disk.
    app.handle_sheet_key(key(KeyCode::Char('y'), KeyModifiers::CONTROL));
    assert_eq!(
        app.editor.sheet.as_ref().unwrap().cell_edits,
        vec![(0, 0, 1)]
    );
    app.save();
    assert!(!app.editor.dirty);
    assert_eq!(xlsx_value(&p, 2, 2), "55");

    // Undoing past the save marks the tab dirty and queues the cell so a
    // subsequent save writes the original value back to the workbook.
    app.handle_sheet_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert!(app.editor.dirty);
    assert_eq!(
        app.editor.sheet.as_ref().unwrap().cell_edits,
        vec![(0, 0, 1)]
    );
    assert_eq!(
        app.editor.sheet.as_ref().unwrap().sheets[0].cell(0, 1),
        original
    );
    app.save();
    assert!(!app.editor.dirty);
    assert_eq!(xlsx_value(&p, 2, 2), original);
}

/// #1140: saving an unedited sheet writes nothing, Esc discards an edit before
/// save, and saving with a cell still being typed commits it whether or not
/// prior cells were already edited.
#[test]
fn sheet_save_commits_in_progress_cell_and_handles_unedited_or_cancelled() {
    let (_tmp, p, mut app) = stock_sheet_app();

    // Unedited sheet writes nothing and says so.
    let before = std::fs::metadata(&p).unwrap().modified().unwrap();
    app.save();
    assert_eq!(app.status, "No changes to save");
    assert_eq!(std::fs::metadata(&p).unwrap().modified().unwrap(), before);

    // Esc cancels the typed value so save writes nothing.
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    type_into_sheet(&mut app, "40");
    app.handle_sheet_key(key(KeyCode::Esc, KeyModifiers::NONE));
    app.save();
    assert_eq!(
        std::fs::read_to_string(&p).unwrap(),
        "item,qty\nbolt,4\nnut,9\nwasher,25\n"
    );

    // With the typed cell the ONLY change, Cmd+S saves it.
    type_into_sheet(&mut app, "40");
    app.save();
    assert_eq!(
        std::fs::read_to_string(&p).unwrap(),
        "item,qty\nbolt,40\nnut,9\nwasher,25\n",
        "{}",
        app.status
    );
    assert!(app.status.starts_with("Saved"), "{}", app.status);
    assert!(!app.editor.dirty);
    assert!(app.editor.sheet.as_ref().unwrap().editing.is_none());

    // Committed cell + another cell still being typed both land on save.
    type_into_sheet(&mut app, "41");
    app.handle_sheet_key(key(KeyCode::Enter, KeyModifiers::NONE));
    type_into_sheet(&mut app, "90");
    app.save();
    assert_eq!(
        std::fs::read_to_string(&p).unwrap(),
        "item,qty\nbolt,41\nnut,90\nwasher,25\n"
    );
    assert!(!app.editor.dirty, "{}", app.status);
    assert!(app.editor.sheet.as_ref().unwrap().editing.is_none());
}

#[cfg(unix)]
#[test]
fn xlsx_write_protection_requires_direct_consent_for_the_current_edits() {
    use std::os::unix::fs::PermissionsExt as _;
    let (_tmp, path, mut app) = prices_xlsx_app();
    let original = std::fs::read(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    type_into_sheet(&mut app, "15");
    app.save();
    assert!(app.status.contains("write-protected"), "{}", app.status);
    assert!(app.status.contains(App::save_chord_label()));
    assert!(app.editor.write_protected && app.editor.dirty);
    assert_eq!(std::fs::read(&path).unwrap(), original);

    // Save All cannot grant or use consent, even on the active tab.
    for _ in 0..2 {
        app.save_all();
        assert!(app.status.contains("write-protected"), "{}", app.status);
        assert!(!app.editor.overwrite_protected_armed);
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }
    app.save();
    assert!(app.editor.overwrite_protected_armed);
    type_into_sheet(&mut app, "18");
    app.save();
    assert!(app.status.contains("write-protected"));
    assert_eq!(std::fs::read(&path).unwrap(), original);

    app.save();
    assert!(!app.editor.dirty && !app.editor.overwrite_protected_armed);
    assert_eq!(xlsx_value(&path, 2, 2), "18");
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o444
    );
    type_into_sheet(&mut app, "21");
    app.save();
    assert!(app.editor.dirty && app.status.contains("write-protected"));
    assert_eq!(xlsx_value(&path, 2, 2), "18");
    app.handle_sheet_key(key(KeyCode::Delete, KeyModifiers::NONE));
    app.save();
    assert!(app.editor.dirty && app.status.contains("write-protected"));
    assert_eq!(xlsx_value(&path, 2, 2), "18");
}

#[test]
fn xlsx_save_all_never_confirms_the_active_manual_workbook() {
    let dir = tempfile::tempdir().unwrap();
    let path = crate::sheet::tests::formatted_report_with_calc(
        dir.path(),
        "manual.xlsx",
        false,
        "",
        Some(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
        <row r="1"><c r="A1"><v>1</v></c></row>
        <row r="2"><c r="A2"><v>3</v></c><c r="B2"><f>A2*2</f><v>6</v></c></row>
        </sheetData></worksheet>"#,
        ),
        true,
    );
    let original = std::fs::read(&path).unwrap();
    let mut app = App::new(dir.path().to_path_buf()).unwrap();
    app.editor.open(&path).unwrap();
    app.handle_sheet_key(key(KeyCode::Char('4'), KeyModifiers::NONE));
    app.handle_sheet_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.editor.dirty);
    for _ in 0..2 {
        app.save_all();
        assert!(app.editor.dirty);
        assert!(!app.editor.sheet.as_ref().unwrap().confirm_manual);
        assert!(app.status.contains("Manual calculation"), "{}", app.status);
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }
    app.save();
    assert!(app.editor.dirty);
    assert_eq!(std::fs::read(&path).unwrap(), original);
    app.save();
    assert!(!app.editor.dirty);
    assert_eq!(
        crate::sheet::open_sheet(&path).unwrap().sheets[0].cell(0, 0),
        "4"
    );
}

/// #178 / #1141: XLSX grid editing writes plain cells on first Cmd+S while
/// holding formula overwrites until a second confirming Cmd+S, and clicking
/// another cell commits the active edit.
#[test]
fn xlsx_grid_editing_click_commit_and_formula_consent() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("book.xlsx");
    let mut book = crate::sheet::test_xlsx::new_file();
    let ws = book.sheet_mut(0).unwrap();
    ws.cell_mut((1u32, 1u32)).set_value("name");
    ws.cell_mut((2u32, 1u32)).set_value("qty");
    ws.cell_mut((1u32, 2u32)).set_value("apples");
    ws.cell_mut((2u32, 2u32)).set_value_number(3);
    ws.cell_mut((2u32, 3u32))
        .set_formula("SUM(B2)")
        .set_formula_result_default("3");
    crate::sheet::test_xlsx::write(&book, &p).unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&p).unwrap();
    assert!(app.editor.sheet.is_some());

    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    app.handle_sheet_key(key(KeyCode::Char('4'), KeyModifiers::NONE));
    app.handle_sheet_key(key(KeyCode::Char('2'), KeyModifiers::NONE));
    app.handle_sheet_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.editor.dirty);
    app.handle_sheet_key(key(KeyCode::Char('8'), KeyModifiers::NONE));
    app.handle_sheet_key(key(KeyCode::Enter, KeyModifiers::NONE));

    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.editor.dirty, "formula held back: {}", app.status);
    assert!(app.status.contains("formula"), "{}", app.status);
    let book2 = crate::sheet::test_xlsx::read(&p).unwrap();
    let ws2 = book2.sheet_by_name("Sheet1").unwrap();
    assert_eq!(ws2.cell((2u32, 2u32)).unwrap().value(), "42");
    assert!(ws2.cell((2u32, 3u32)).unwrap().is_formula());

    // Undo the skipped overwrite only. The other edit is on disk, so
    // the tab is clean again. Its save removed the obsolete cached total.
    app.handle_sheet_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert!(!app.editor.dirty);
    let view = app.editor.sheet.as_ref().unwrap();
    assert!(view.cell_edits.is_empty());
    assert_eq!(view.sheets[0].cell(1, 1), "=SUM(B2)");
    assert_eq!(view.sheets[0].cell(0, 1), "42");
    app.handle_sheet_key(key(KeyCode::Char('y'), KeyModifiers::CONTROL));
    assert!(app.editor.dirty);
    assert_eq!(app.editor.sheet.as_ref().unwrap().cell_edits, [(0, 1, 1)]);
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
        .unwrap();
    assert!(
        app.editor.dirty,
        "redo needs fresh confirmation: {}",
        app.status
    );
    assert!(app.status.contains("formula"), "{}", app.status);

    // Second Cmd+S consents to overwrite the formula.
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.editor.dirty, "everything saved: {}", app.status);
    let book3 = crate::sheet::test_xlsx::read(&p).unwrap();
    let ws3 = book3.sheet_by_name("Sheet1").unwrap();
    assert!(!ws3.cell((2u32, 3u32)).unwrap().is_formula());
    assert_eq!(ws3.cell((2u32, 3u32)).unwrap().value(), "8");

    // Undo across the confirmed save and save again: restores the real <f>
    // formula instead of writing the cached number or a plain "=SUM(B2)" string.
    app.handle_sheet_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert!(app.editor.dirty);
    assert_eq!(
        app.editor.sheet.as_ref().unwrap().sheets[0].cell(1, 1),
        "=SUM(B2)"
    );
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.editor.dirty, "restored formula saved: {}", app.status);
    let book4 = crate::sheet::test_xlsx::read(&p).unwrap();
    let ws4 = book4.sheet_by_name("Sheet1").unwrap();
    let restored = ws4.cell((2u32, 3u32)).unwrap();
    assert!(restored.is_formula(), "cell must be a formula again");
    assert_eq!(restored.formula(), "SUM(B2)");

    // Redoing back to 8 sees the restored formula on disk and requires fresh consent.
    app.handle_sheet_key(key(KeyCode::Char('y'), KeyModifiers::CONTROL));
    assert!(app.editor.dirty);
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
        .unwrap();
    assert!(
        app.editor.dirty,
        "overwriting restored formula must prompt again: {}",
        app.status
    );
    assert!(app.status.contains("formula"), "{}", app.status);
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.editor.dirty);
    let book5 = crate::sheet::test_xlsx::read(&p).unwrap();
    let ws5 = book5.sheet_by_name("Sheet1").unwrap();
    assert!(!ws5.cell((2u32, 3u32)).unwrap().is_formula());
    assert_eq!(ws5.cell((2u32, 3u32)).unwrap().value(), "8");

    // #1141: committing an xlsx cell by clicking another cell persists on save.
    let (_tmp2, p2, mut app) = prices_xlsx_app();
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    type_into_sheet(&mut app, "5");
    let (x, y) = sheet_cell_on_screen(&app, 2, 0);
    left_click(&mut app, x, y);
    assert!(app.editor.dirty, "click commits the edit");
    app.save();
    assert_eq!(xlsx_value(&p2, 2, 2), "5", "{}", app.status);
    assert!(app.status.ends_with("(1 cell)"), "{}", app.status);
    assert!(!app.editor.dirty);
}

#[test]
fn xlsx_undo_across_saved_overwrite_restores_uncached_and_shared_formulas() {
    let dir = tempfile::tempdir().unwrap();
    let path = crate::sheet::tests::formatted_report_with_grid(
        dir.path(),
        "formulas.xlsx",
        false,
        "",
        Some(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
        <row r="1"><c r="A1" t="inlineStr"><is><t>Val</t></is></c><c r="B1" t="inlineStr"><is><t>Calc</t></is></c></row>
        <row r="2"><c r="A2"><v>5</v></c><c r="B2"><f t="shared" ref="B2:B3" si="0">A2*2</f><v>10</v></c></row>
        <row r="3"><c r="A3"><v>7</v></c><c r="B3"><f t="shared" si="0"/><v>14</v></c></row>
        <row r="4"><c r="A4"><v>9</v></c><c r="B4"><f>SUM(A2:A4)</f></c></row>
        </sheetData></worksheet>"#,
        ),
    );
    let mut app = App::new(dir.path().to_path_buf()).unwrap();
    app.editor.open(&path).unwrap();

    // Overwrite shared dependent B3 (body row 1, col 1) and uncached formula B4 (body row 2, col 1).
    {
        let data = &mut app.editor.sheet.as_mut().unwrap().sheets[0];
        (data.cur_row, data.cur_col) = (1, 1);
    }
    type_into_sheet(&mut app, "99");
    app.handle_sheet_key(key(KeyCode::Enter, KeyModifiers::NONE));
    {
        let data = &mut app.editor.sheet.as_mut().unwrap().sheets[0];
        (data.cur_row, data.cur_col) = (2, 1);
    }
    type_into_sheet(&mut app, "123");
    app.handle_sheet_key(key(KeyCode::Enter, KeyModifiers::NONE));

    // Confirm overwrite with two direct saves.
    app.save();
    assert!(app.editor.dirty && app.status.contains("formula"));
    app.save();
    assert!(!app.editor.dirty, "{}", app.status);

    let overwritten = crate::sheet::test_xlsx::read(&path).unwrap();
    let ws = overwritten.sheet_by_name("Report").unwrap();
    assert!(!ws.cell((2u32, 3u32)).unwrap().is_formula());
    assert_eq!(ws.cell((2u32, 3u32)).unwrap().value(), "99");
    assert!(!ws.cell((2u32, 4u32)).unwrap().is_formula());
    assert_eq!(ws.cell((2u32, 4u32)).unwrap().value(), "123");

    // Undo both overwrites and save: both cells become real formulas again.
    app.handle_sheet_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL));
    app.handle_sheet_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert!(app.editor.dirty);
    app.save();
    assert!(!app.editor.dirty, "{}", app.status);

    let restored = crate::sheet::test_xlsx::read(&path).unwrap();
    let ws = restored.sheet_by_name("Report").unwrap();
    let b3 = ws.cell((2u32, 3u32)).unwrap();
    assert!(b3.is_formula(), "shared dependent must be restored as <f>");
    assert_eq!(b3.formula(), "A3*2");
    let b4 = ws.cell((2u32, 4u32)).unwrap();
    assert!(b4.is_formula(), "uncached formula must be restored as <f>");
    assert_eq!(b4.formula(), "SUM(A2:A4)");
}

/// #177 / #578: opening CSV/TSV sheets from Explorer (Enter or single-click)
/// hands keys and wheel scrolling to the grid, Cmd+W closes the tab, and the
/// palette sorts CSV rows ascending then descending.
#[test]
fn sheet_explorer_open_navigation_wheel_sort_and_close() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("data.csv"), csv_body(40)).unwrap();
    let tsv = tmp.path().join("data.tsv");
    std::fs::write(&tsv, csv_body(40).replace(',', "\t")).unwrap();
    let results = tmp.path().join("results.csv");
    std::fs::write(&results, "name,count\nb,10\nA,9\nc,100\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.run_command(Command::SheetSortByColumn);
    assert_eq!(app.status, "Open a CSV or TSV file to sort it");

    // Explorer Enter open -> arrow keys, wheel, Cmd+W close.
    open_from_explorer(&mut app, "data.csv");
    assert!(app.editor.sheet.is_some());
    assert!(matches!(app.focus, Pane::Editor));
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(sheet_cursor(&app).0, 1);
    app.handle_key(key(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(sheet_cursor(&app).1, 1);

    let (col, row) = place_editor_pane(&mut app);
    wheel(&mut app, MouseEventKind::ScrollDown, col, row);
    assert_eq!(sheet_scroll(&app).0, 3);
    wheel(&mut app, MouseEventKind::ScrollUp, col, row);
    assert_eq!(sheet_scroll(&app).0, 0);

    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.editor.sheet.is_none(), "Cmd+W closes sheet tab");

    // Enter on a previewed sheet hands the keys to the grid.
    click_open_in_explorer(&mut app, "data.csv");
    assert!(app.is_explorer_focused());
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(sheet_cursor(&app).0, 1);

    // TSV opens and scrolls identically.
    app.tree.last_area = Rect::default();
    app.editor.open(&tsv).unwrap();
    assert!(app.editor.sheet.is_some());
    let (col, row) = place_editor_pane(&mut app);
    wheel(&mut app, MouseEventKind::ScrollDown, col, row);
    assert_eq!(sheet_scroll(&app).0, 3);

    // #578: sort by cursor column ascending, then descending.
    app.editor.open(&results).unwrap();
    app.editor.sheet.as_mut().unwrap().sheets[0].cur_col = 1;
    let col_vals = |app: &App| -> Vec<String> {
        app.editor.sheet.as_ref().unwrap().sheets[0]
            .rows
            .iter()
            .map(|r| r[1].clone())
            .collect()
    };
    app.run_command(Command::SheetSortByColumn);
    assert_eq!(app.status, "Sorted by count, ascending");
    assert_eq!(col_vals(&app), ["9", "10", "100"]);
    assert!(app.editor.dirty);
    app.run_command(Command::SheetSortByColumn);
    assert_eq!(app.status, "Sorted by count, descending");
    assert_eq!(col_vals(&app), ["100", "10", "9"]);
}

/// #2073: both a committed cell edit and a cell still being typed pin a
/// preview spreadsheet tab so the next single-click open goes beside it.
#[test]
fn sheet_preview_tab_pins_on_committed_or_in_progress_cell_edit() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("data.csv"), csv_body(5)).unwrap();
    std::fs::write(tmp.path().join("notes.txt"), "notes\n").unwrap();

    // Committed edit pins the tab.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    click_open_in_explorer(&mut app, "data.csv");
    assert_eq!(app.editor.preview_index(), Some(0));
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::Char('9'), KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.dirty);
    assert!(!app.editor.editors[0].preview, "committed cell pins tab");
    click_open_in_explorer(&mut app, "notes.txt");
    assert_eq!(app.editor.tab_count(), 2);
    assert!(app.editor.editors[0].dirty);

    // In-progress (uncommitted) cell edit also pins the tab and survives.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    click_open_in_explorer(&mut app, "data.csv");
    assert_eq!(app.editor.preview_index(), Some(0));
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::Char('9'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.sheet_pending_cell().is_some());
    click_open_in_explorer(&mut app, "notes.txt");
    assert_eq!(app.editor.tab_count(), 2);
    let sheet = &app.editor.editors[0];
    assert!(!sheet.preview, "in-progress sheet tab is pinned");
    assert!(sheet.sheet_pending_cell().is_some() || sheet.dirty);
}

/// #1438: a spreadsheet cell still being typed into is an unsaved edit:
/// Commit asks first, and Save All & Commit writes the typed value.
#[test]
fn a_sheet_cell_being_typed_into_holds_the_commit() {
    let (tmp, mut app) = scm_ready_to_commit();
    let csv = tmp.path().join("stock.csv");
    std::fs::write(&csv, "item,qty\nbolt,4\n").unwrap();
    app.editor.open(&csv).unwrap();
    assert!(app.editor.sheet.is_some());
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    type_into_sheet(&mut app, "40");
    assert!(!app.editor.dirty, "the typed cell is not committed yet");
    app.source_control.message = "bump seed".to_string();
    app.source_control.message_cursor = app.source_control.message.chars().count();
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    let pending = app.pending_unsaved_scm.as_ref().expect("the prompt opens");
    assert_eq!(pending.files, vec![csv.clone()]);
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
        .unwrap();
    wait_for_git_net(&mut app);
    assert!(app.pending_unsaved_scm.is_none());
    assert_eq!(
        std::fs::read_to_string(&csv).unwrap(),
        "item,qty\nbolt,40\n",
        "{}",
        app.status
    );
}

/// #173 / #191 / #1140 / #1142: hex nibble guard on save and cursor move,
/// hex & ASCII pane typing, undo/redo, and Cmd+S in-place byte write.
#[test]
fn hex_editing_nibble_guards_undo_and_in_place_save() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("blob.bin");
    let orig = b"\x00\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b\x0c\x0d\x0e\x0f";
    std::fs::write(&p, orig).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&p).unwrap();
    assert!(app.editor.hex.is_some());

    // #1140: half a byte typed is not called read-only on save and writes nothing.
    app.handle_hex_key(key(KeyCode::Char('f'), KeyModifiers::NONE));
    app.save();
    assert!(!app.status.contains("read-only"), "{}", app.status);
    assert_eq!(std::fs::read(&p).unwrap().as_slice(), orig.as_slice());

    // #1142: moving the cursor drops a half-typed nibble instead of carrying it.
    app.handle_hex_key(key(KeyCode::Right, KeyModifiers::NONE));
    app.handle_hex_key(key(KeyCode::Char('2'), KeyModifiers::NONE));
    let v = app.editor.hex.as_ref().unwrap();
    assert_eq!(v.effective_byte(0), Some(0x00));
    assert_eq!(v.effective_byte(1), Some(0x01));
    assert_eq!(v.pending_nibble, Some(2), "the 2 starts byte 1 afresh");
    assert!(!app.editor.dirty);

    // Return to offset 0, type 0x41 in hex pane, Tab to ASCII pane, type 'Z'.
    app.handle_hex_key(key(KeyCode::Left, KeyModifiers::NONE));
    app.handle_hex_key(key(KeyCode::Char('4'), KeyModifiers::NONE));
    assert_eq!(app.editor.hex.as_ref().unwrap().pending_nibble, Some(4));
    app.handle_hex_key(key(KeyCode::Char('1'), KeyModifiers::NONE));
    let v = app.editor.hex.as_ref().unwrap();
    assert_eq!(v.effective_byte(0), Some(0x41));
    assert_eq!(v.cursor, 1);
    assert!(app.editor.dirty);

    app.handle_hex_key(key(KeyCode::Tab, KeyModifiers::NONE));
    app.handle_hex_key(key(KeyCode::Char('Z'), KeyModifiers::NONE));
    let v = app.editor.hex.as_ref().unwrap();
    assert_eq!(v.effective_byte(1), Some(b'Z'));
    assert_eq!(v.cursor, 2);

    // Undo / redo and Cmd+S through real key dispatch.
    app.handle_hex_key(key(KeyCode::Char('z'), KeyModifiers::SUPER));
    assert_eq!(
        app.editor.hex.as_ref().unwrap().effective_byte(1),
        Some(0x01)
    );
    app.handle_hex_key(key(
        KeyCode::Char('z'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ));
    assert_eq!(
        app.editor.hex.as_ref().unwrap().effective_byte(1),
        Some(b'Z')
    );

    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.editor.dirty);
    let disk = std::fs::read(&p).unwrap();
    assert_eq!(disk[0], 0x41);
    assert_eq!(disk[1], b'Z');
    assert_eq!(disk.len(), 16, "in-place write, length untouched");
    assert!(app.status.starts_with("Wrote 2 bytes"), "{}", app.status);
}

/// The firmware image from #1644: the text "1234" at 0x115 and 0x137, and
/// the bytes 12 34 at 0x11A.
fn app_with_firmware_in_hex(tmp: &std::path::Path) -> App {
    let f = tmp.join("fw.bin");
    // 256 bytes of non-ASCII lead-in, so no digits come before the text.
    let mut bytes: Vec<u8> = (0x80..=0xff).chain(0x80..=0xff).collect();
    bytes.extend_from_slice(b"version 2024.1 build 1234\x00\x12\x34");
    bytes.extend_from_slice(&[0; 20]);
    bytes.extend_from_slice(b"serial 1234\x00");
    std::fs::write(&f, bytes).unwrap();
    let mut app = App::new(tmp.to_path_buf()).unwrap();
    app.editor.open_hex(&f).unwrap();
    app
}

fn hex_find(app: &mut App, query: &str) {
    app.open_hex_find_prompt();
    app.input_prompt.as_mut().unwrap().value = query.to_string();
    app.submit_input_prompt();
}

/// #1644: hex find treats quoted digits and queries from the text column as
/// text, treats hex pairs in the hex grid as bytes, matches non-hex words from
/// either column, and reports missing text cleanly.
#[test]
fn hex_find_handles_quoted_text_column_focus_and_hex_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_firmware_in_hex(tmp.path());

    // Quoted digits find text, and F3 steps to the next match.
    hex_find(&mut app, "\"1234\"");
    assert_eq!(app.editor.hex.as_ref().unwrap().cursor, 0x115);
    assert_eq!(app.status, "Found text \"1234\" at 0x115");
    app.hex_find_next();
    assert_eq!(app.editor.hex.as_ref().unwrap().cursor, 0x137);

    // Hex pairs in the hex grid still match raw bytes.
    let mut app = app_with_firmware_in_hex(tmp.path());
    hex_find(&mut app, "12 34");
    assert_eq!(app.editor.hex.as_ref().unwrap().cursor, 0x11A);
    assert_eq!(app.status, "Found bytes 12 34 at 0x11A");

    // From the ASCII column, a hex-shaped query is read as text.
    let mut app = app_with_firmware_in_hex(tmp.path());
    app.editor.hex.as_mut().unwrap().ascii_focus = true;
    app.open_hex_find_prompt();
    assert_eq!(
        app.input_prompt.as_ref().unwrap().title,
        "Find in Hex (text)"
    );
    app.input_prompt.as_mut().unwrap().value = String::from("2024");
    app.submit_input_prompt();
    assert_eq!(app.editor.hex.as_ref().unwrap().cursor, 0x108);
    assert_eq!(app.status, "Found text \"2024\" at 0x108");

    // Non-hex words work from either column; missing text reports clearly.
    for text_side in [false, true] {
        let mut app = app_with_firmware_in_hex(tmp.path());
        app.editor.hex.as_mut().unwrap().ascii_focus = text_side;
        hex_find(&mut app, "serial");
        assert_eq!(
            app.editor.hex.as_ref().unwrap().cursor,
            0x130,
            "{text_side}"
        );
    }
    hex_find(&mut app, "\"no such text\"");
    assert_eq!(app.status, "Not found: text \"no such text\"");
}

/// The editor's CSV grid fallback must reach the app status, including
/// at launch and when revisiting a tab with a different status (#1003).
#[test]
fn oversized_csv_explains_text_fallback_on_each_open_route() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("sales.csv");
    let line = "123,2026-06-01,export,12.30\n";
    std::fs::write(
        &path,
        line.repeat(crate::sheet::CSV_BYTES_CAP as usize / line.len() + 1),
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let why = "sales.csv as text: CSV over 25 MB grid limit";
    assert!(app.open_file_at_launch(&path));
    assert!(app.status.contains(why), "launch: {:?}", app.status);
    assert!(app.editor.sheet.is_none() && app.editor.hex.is_none());
    app.editor.status.clear();
    let _ = app.apply_view_request(&path);
    assert!(app.status.contains(why), "croft view: {:?}", app.status);
    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::SUPER))
        .unwrap();
    type_keys(&mut app, "sales.csv");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.status.contains(why), "Quick Open: {:?}", app.status);
}

/// A zip past the listing cap opens as hex, and the status says why (#2711),
/// whichever way it was opened: Quick Open and `croft <file>` from croft's
/// terminal wrote their own "Opened big.zip" over the reason the Explorer
/// shows.
#[test]
fn every_open_route_says_why_a_file_landed_in_hex() {
    let tmp = tempfile::tempdir().unwrap();
    let big = tmp.path().join("big.zip");
    std::fs::write(&big, b"").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&big)
        .unwrap()
        .set_len(crate::archive::ZIP_LIST_CAP + 1)
        .unwrap();
    let why = "in the hex viewer: Archive open failed: zip too large to list";

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let _ = app.apply_view_request(&big);
    assert!(app.editor.hex.is_some(), "staging: the zip opens as hex");
    assert!(app.status.contains(why), "croft <file>: {:?}", app.status);
    // Asking again only switches to the tab, whose status line has moved on
    // since (a hex save or undo writes there): the reason still comes back.
    app.editor.status = String::from("No pending byte edits");
    let _ = app.apply_view_request(&big);
    assert!(
        app.status.contains(why),
        "croft <file> again: {:?}",
        app.status
    );

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::SUPER))
        .unwrap();
    type_keys(&mut app, "big.zip");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.hex.is_some(), "staging: the zip opens as hex");
    assert!(app.status.contains(why), "Quick Open: {:?}", app.status);

    // A line hint is for text: the reason wins over it too.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::SUPER))
        .unwrap();
    type_keys(&mut app, "big.zip:1");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.hex.is_some(), "staging: the zip opens as hex");
    assert!(
        app.status.contains(why),
        "Quick Open big.zip:1: {:?}",
        app.status
    );
}

/// #349: swapping into a hex viewer drops provenance so placeholder lines are
/// never attributed (reopening as text restores it), while saving from a
/// Markdown preview preserves and records the provenance map.
#[test]
fn provenance_map_drops_on_hex_swap_but_survives_markdown_preview_save() {
    use crate::provenance::Seat;

    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let f = tmp.path().join("note.txt");
    std::fs::write(&f, "one\n").unwrap();
    let mut seats = crate::provenance::Provenance::new();
    seats.record(0..1, Seat::Navigator);
    crate::history::record_with_seats_in(
        hist.path(),
        &f,
        &std::fs::read(&f).unwrap(),
        1_000,
        &seats,
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.history_root = hist.path().to_path_buf();
    app.editor.open(&f).unwrap();
    app.sync_provenance();
    assert_eq!(app.editor.provenance, seats);

    app.editor.open_hex(&f).unwrap();
    assert!(app.editor.hex.is_some());
    assert_eq!(app.editor.provenance.attributed(), 0);
    app.sync_provenance();
    assert_eq!(app.editor.provenance.attributed(), 0);
    assert_eq!(app.editor.provenance_to_record().attributed(), 0);

    app.editor.open(&f).unwrap();
    app.sync_provenance();
    assert_eq!(app.editor.provenance, seats);

    // Markdown preview still holds saveable text and persists its seat map.
    let md = tmp.path().join("note.md");
    std::fs::write(&md, "# one\n").unwrap();
    app.editor.open(&md).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.provenance.record(0..1, Seat::Navigator);
    assert!(app.editor.toggle_markdown_preview());
    assert!(!app.editor.has_non_text_view());
    assert_eq!(
        app.editor.provenance_to_record().seat(0),
        Some(&Seat::Navigator)
    );
    app.editor.dirty = true;
    app.save();
    let snaps = wait_for_snapshots(&app.history_root, &md);
    assert_eq!(snaps.len(), 1);
    wait_for_seats(&app.history_root, &md, snaps[0].millis);
}

/// One click on a Markdown file, Cmd+Shift+V for its rendered preview, then
/// one click on `next`: the preview tab now shows `next`, and its keys must
/// reach it. The rendered preview used to survive the swap hidden under the
/// new view, so it took every key and Cmd+W did nothing (#2069).
fn markdown_preview_then_one_click(
    next: &str,
    write_next: impl FnOnce(&std::path::Path),
) -> (tempfile::TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("notes.md"), "# Notes\n\nSome text.\n").unwrap();
    write_next(&tmp.path().join(next));

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    click_open_in_explorer(&mut app, "notes.md");
    app.focus_pane(Pane::Editor);
    app.toggle_markdown_preview();
    assert!(
        app.editor.markdown_preview.is_some(),
        "setup: the rendered Markdown must be showing"
    );
    click_open_in_explorer(&mut app, next);
    assert!(app.is_explorer_focused());
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.tab_count(),
        1,
        "setup: {next} must reuse the preview tab"
    );
    assert!(
        app.editor.markdown_preview.is_none(),
        "opening {next} in the preview tab must drop the rendered Markdown it showed"
    );
    (tmp, app)
}

/// #176 / #2069: Markdown preview computes local-image anchor frame truth
/// without placeholders, scrolls on wheel, closes on Cmd+W, and cleanly hands
/// over a preview tab to a sheet or image opened with one click.
#[test]
fn markdown_preview_images_scroll_cmd_w_and_viewer_handoff() {
    // #176: local image anchor rows & blank reserved cells.
    let tmp = tempfile::tempdir().unwrap();
    image::RgbaImage::new(100, 50)
        .save(tmp.path().join("pic.png"))
        .unwrap();
    std::fs::write(
        tmp.path().join("doc.md"),
        "# Title\n\nintro text\n\n![p](pic.png)\n\ntail",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.editor.open(&tmp.path().join("doc.md")).unwrap();
    assert!(app.editor.toggle_markdown_preview());
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let md = app.editor.markdown_preview.as_ref().unwrap();
    assert_eq!(md.images.len(), 1);
    assert_eq!(md.anchor_rows.len(), 1);
    assert!(md.anchor_rows[0] >= 3, "{}", md.anchor_rows[0]);
    assert!(md.last_area.width > 0);
    let mut all = String::new();
    for y in 0..30 {
        for x in 0..100 {
            all.push_str(term.backend().buffer()[(x, y)].symbol());
        }
    }
    assert!(!all.contains("(pic.png)"), "no labelled placeholder");

    // #970: on a terminal without inline-image protocol (tmux, Alacritty,
    // etc.), local images must not reserve blank rows or hide alt text; they
    // render on one line as labelled placeholders like remote images.
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::None;
    term.draw(|f| app.render(f)).unwrap();
    let md = app.editor.markdown_preview.as_ref().unwrap();
    assert!(
        md.images.is_empty(),
        "no blank reserved image blocks without an inline protocol"
    );
    let mut plain = String::new();
    for y in 0..30 {
        for x in 0..100 {
            plain.push_str(term.backend().buffer()[(x, y)].symbol());
        }
    }
    assert!(
        plain.contains("(pic.png) p"),
        "alt text and path render on a single placeholder line: {plain}"
    );

    assert!(md.anchor_rows.is_empty());
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.editor.markdown_preview.as_ref().unwrap().images.len(),
        1
    );

    // Wheel scroll + #2069 Cmd+W closes rendered Markdown.
    let notes = tmp.path().join("notes.md");
    let body: String = (0..200).map(|i| format!("line {i}\n")).collect();
    std::fs::write(&notes, body).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&notes).unwrap();
    app.focus = Pane::Editor;
    let (col, row) = place_editor_pane(&mut app);
    app.toggle_markdown_preview();
    wheel(&mut app, MouseEventKind::ScrollDown, col, row);
    assert!(app.editor.markdown_preview.as_ref().unwrap().scroll > 0);
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert_ne!(app.editor.path.as_deref(), Some(notes.as_path()));
    assert!(app.editor.markdown_preview.is_none());

    // #2069: opening a sheet or image over a Markdown preview drops it.
    let (_tmp_s, mut app) =
        markdown_preview_then_one_click("data.csv", |p| std::fs::write(p, csv_body(40)).unwrap());
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(sheet_cursor(&app).0, 1);
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.editor.sheet.is_none());

    let (_tmp_i, mut app) = markdown_preview_then_one_click("pic.png", write_test_png);
    assert!(app.editor.image.is_some());
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.editor.image.is_none());
}

/// #215 / #2859: dragging in Markdown preview selects and tints rendered text,
/// Esc clears the selection, and a new press elsewhere after a lost release
/// ends the preview drag instead of letting a later drag extend it.
#[test]
fn markdown_preview_selection_drag_lost_release_and_esc() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let md = tmp.path().join("doc.md");
    std::fs::write(&md, "# Heading\n\nSome rendered body text here.\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&md).unwrap();
    app.focus_pane(Pane::Editor);
    app.handle_key(key(
        KeyCode::Char('v'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert!(app.editor.markdown_preview.is_some());
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();

    let (area, row_idx, text) = {
        let md = app.editor.markdown_preview.as_ref().unwrap();
        let (i, t) = md
            .rows
            .iter()
            .enumerate()
            .map(|(i, cells)| (i as u16, cells.concat()))
            .find(|(_, r)| r.contains("rendered body"))
            .expect("body text rendered");
        (md.last_area, i, t)
    };
    let start_col = text.find("rendered").unwrap() as u16;
    let end_col = start_col + "rendered".len() as u16 - 1;
    let y = area.y + row_idx;

    // Drag selects rendered text, paints selection background, Esc clears it.
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        area.x + start_col,
        y,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        area.x + end_col,
        y,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        area.x + end_col,
        y,
    ));
    assert_eq!(
        app.editor
            .markdown_preview
            .as_ref()
            .map(|md| md.selection_text())
            .unwrap_or_default(),
        "rendered"
    );
    term.draw(|frame| app.render(frame)).unwrap();
    assert_eq!(
        term.backend().buffer()[(area.x + start_col, y)].bg,
        app.theme.selection()
    );
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(
        !app.editor
            .markdown_preview
            .as_ref()
            .map(|md| md.has_selection())
            .unwrap_or(false)
    );

    // #2859: press without release followed by a press on status diagnostics
    // ends the drag so a subsequent drag over the preview does not extend it.
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        area.x + start_col,
        y,
    ));
    let begun = app.editor.markdown_preview.as_ref().unwrap().selection;
    assert!(begun.is_some());
    let diag = app.status_hits.diagnostics;
    assert!(!diag.is_empty(), "status bar shows problem counts");
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        diag.x,
        diag.y,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        area.x + start_col + 6,
        y,
    ));
    let md = app.editor.markdown_preview.as_ref().unwrap();
    assert!(!md.dragging, "the new press ended the lost selection drag");
    assert_eq!(md.selection, begun, "the later drag did not extend it");
}

/// #931 / #1848: preview links follow as in VS Code's preview. Pointing at
/// one names its target; a click on a relative `.md` opens it rendered, a
/// Ctrl+click on `file#L3` opens the file at the line, a click on
/// `#heading` scrolls to it, and a `?query` is no part of the file's name.
#[test]
fn preview_links_follow_on_click_and_ctrl_click() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("docs")).unwrap();
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    std::fs::write(tmp.path().join("docs/SETUP.md"), "# Setup\n").unwrap();
    std::fs::write(tmp.path().join("src/main.py"), "a\nb\nc\nd\n").unwrap();
    let readme = tmp.path().join("README.md");
    let filler: String = (0..40).map(|i| format!("Line {i}.\n\n")).collect();
    let text = "See the [setup guide](docs/SETUP.md), jump to [Usage](#usage-notes), \
                or open [the code](src/main.py#L3).";
    let raw = "Or read [its source](docs/SETUP.md?plain=1).";
    std::fs::write(
        &readme,
        format!("{text}\n\n{raw}\n\n{filler}## Usage notes\n"),
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let rendered = |app: &mut App| {
        draw(app, 160, 40);
        let md = app.editor.markdown_preview.as_ref();
        md.map(|md| md.rows.concat().concat()).unwrap_or_default()
    };
    let on_link = |app: &mut App, text: &str, kinds: &[MouseEventKind], modifiers| {
        app.editor.open_pinned(&readme).unwrap();
        app.focus_pane(Pane::Editor);
        if app.editor.markdown_preview.is_none() {
            app.toggle_markdown_preview();
        }
        rendered(app);
        let md = app.editor.markdown_preview.as_ref().unwrap();
        let (x, y) = (md.rows.iter().enumerate())
            .find_map(|(y, cells)| Some((cells.concat().find(text)?, y)))
            .expect("the link is on screen");
        let (column, row) = (md.last_area.x + x as u16, md.last_area.y + y as u16);
        for &kind in kinds {
            app.handle_mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers,
            });
        }
    };
    let click = [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ];
    let none = KeyModifiers::NONE;

    on_link(&mut app, "setup", &[MouseEventKind::Moved], none);
    assert_eq!(app.status, "docs/SETUP.md (click to follow)");
    on_link(&mut app, "setup", &click, none);
    assert_eq!(app.editor.path, Some(tmp.path().join("docs/SETUP.md")));
    assert!(
        rendered(&mut app).contains("Setup"),
        "a Markdown file opens rendered"
    );

    on_link(&mut app, "the code", &click, KeyModifiers::CONTROL);
    assert_eq!(app.editor.path, Some(tmp.path().join("src/main.py")));
    assert_eq!(app.editor.cursor_row, 2, "#L3 is the third line");

    on_link(&mut app, "its source", &click, none);
    assert_eq!(app.editor.path, Some(tmp.path().join("docs/SETUP.md")));

    on_link(&mut app, "Usage", &click, none);
    assert_eq!(app.status, "Went to #usage-notes");
    let shown = rendered(&mut app);
    assert!(
        shown.contains("Usage notes") && !shown.contains("See the"),
        "{shown}"
    );
}

/// Keyboard focus follows document order, including backwards wrap, and
/// Enter goes through the same file, anchor and scheme checks as a click.
#[test]
fn preview_links_tab_backtab_escape_and_enter() {
    let tmp = tempfile::tempdir().unwrap();
    let doc = tmp.path().join("README.md");
    let code = tmp.path().join("hello world.rs");
    std::fs::write(&code, "a\nb\nc\nd\n").unwrap();
    let filler = "Some text.\n\n".repeat(44);
    std::fs::write(&doc,format!(
        "[Open **code**](hello%20world.rs#L3) [Usage](#usage-notes) [Unsafe](file:///private)\n\n{filler}## Usage notes\n"
    )).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&doc).unwrap();
    app.focus_pane(Pane::Editor);
    app.toggle_markdown_preview();
    draw(&mut app, 120, 25);
    let press = |app: &mut App, code| app.handle_key(key(code, KeyModifiers::NONE)).unwrap();
    let focus = |app: &App| app.editor.markdown_preview.as_ref().unwrap().links.focused;
    press(&mut app, KeyCode::Tab);
    assert_eq!(focus(&app), Some(0));
    assert!(app.status.contains("hello%20world.rs#L3"));
    app.handle_key(key(KeyCode::BackTab, KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(focus(&app), Some(2));
    press(&mut app, KeyCode::Enter);
    assert!(app.status.contains("Refused"), "{}", app.status);
    assert_eq!(app.editor.path.as_ref(), Some(&doc));
    assert_eq!(focus(&app), None);
    app.handle_key(key(KeyCode::Tab, KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(focus(&app), Some(2));
    press(&mut app, KeyCode::Tab);
    assert_eq!(focus(&app), Some(0));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Enter);
    assert_eq!(focus(&app), None);
    assert_eq!(app.editor.path.as_ref(), Some(&doc));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    assert!(app.status.contains("#usage-notes"));
    press(&mut app, KeyCode::Enter);
    draw(&mut app, 120, 25);
    let md = app.editor.markdown_preview.as_ref().unwrap();
    assert!(md.scroll > 0 && md.rows.concat().concat().contains("Usage notes"));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.editor.path.as_ref(), Some(&code));
    assert_eq!(app.editor.cursor_row, 2);
}

/// A link low in a single wrapped paragraph is scrolled into view and
/// highlighted as a whole. A rebuild cannot give its index to a new URL.
#[test]
fn preview_link_keyboard_focus_reveals_wrapped_text_and_expires_on_rebuild() {
    let tmp = tempfile::tempdir().unwrap();
    let doc = tmp.path().join("README.md");
    let text = format!(
        "{}[guide](https://example.org/manual)\n\n{}",
        "long paragraph ".repeat(250),
        "more\n\n".repeat(50)
    );
    std::fs::write(&doc, &text).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&doc).unwrap();
    app.focus_pane(Pane::Editor);
    app.toggle_markdown_preview();
    draw(&mut app, 108, 26);
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.status.contains("https://example.org/manual"),
        "{}",
        app.status
    );
    for width in [108, 140] {
        let buf = draw_buffer(&mut app, width, 26);
        let md = app.editor.markdown_preview.as_ref().unwrap();
        let (x, y) = md
            .rows
            .iter()
            .enumerate()
            .find_map(|(y, cells)| Some((cells.concat().find("guide")?, y)))
            .expect("focused link on screen");
        let x = md.last_area.x + x as u16;
        let y = md.last_area.y + y as u16;
        assert_eq!(md.link_at(x, y), Some(0));
        let bg = crate::widgets::hover::hover_bg(app.theme);
        assert!((x..x + 5).all(|col| buf[(col, y)].bg == bg));
    }
    app.editor
        .rebuild_markdown_preview_from("[another](else.md)", None);
    assert!(
        app.editor
            .markdown_preview
            .as_ref()
            .unwrap()
            .links
            .focused
            .is_none()
    );
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.path.as_ref(), Some(&doc));
    app.editor.rebuild_markdown_preview_from("No links", None);
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert!(app.status.contains("No links"), "{}", app.status);
}

/// #1939: the preview link under the pointer lifts to the hover background,
/// the whole link and nothing else, and drops it once the pointer moves off.
/// The view is scrolled to start partway through a wrapped paragraph, where
/// the hovered frame paints only the lines on screen, so its text must match
/// the plain frame's cell for cell.
#[test]
fn preview_link_under_the_pointer_lifts_to_the_hover_background() {
    use crossterm::event::{MouseEvent, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let readme = tmp.path().join("README.md");
    let long: String = (0..80).map(|i| format!("word{i} ")).collect();
    let filler: String = (0..60).map(|i| format!("Line {i}.\n\n")).collect();
    std::fs::write(
        &readme,
        format!("{long}\n\nRead the [setup guide](docs/SETUP.md) first.\n\n{filler}"),
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&readme).unwrap();
    app.focus_pane(Pane::Editor);
    app.toggle_markdown_preview();
    draw_buffer(&mut app, 140, 50);
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    draw_buffer(&mut app, 140, 50);
    let md = app
        .editor
        .markdown_preview
        .as_ref()
        .expect("the preview is open");
    let top = md.rows[0].concat();
    assert!(
        md.scroll == 1 && !top.contains("word0 ") && top.contains("word"),
        "the view starts inside the wrapped paragraph: {top}"
    );
    let (x, y) = (md.rows.iter().enumerate())
        .find_map(|(y, cells)| Some((cells.concat().find("setup guide")?, y)))
        .expect("the link is on screen");
    let (left, row) = (md.last_area.x + x as u16, md.last_area.y + y as u16);
    let link = left..left + "setup guide".len() as u16;
    let lift = crate::widgets::hover::hover_bg(app.theme);
    let move_to = |app: &mut App, column: u16| {
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
        let buf = draw_buffer(app, 140, 50);
        let rows = app.editor.markdown_preview.as_ref().unwrap().rows.clone();
        (buf, rows)
    };
    let lifted = |buf: &ratatui::buffer::Buffer, cols: std::ops::Range<u16>| {
        cols.filter(|&c| buf[(c, row)].bg == lift).count()
    };

    let (plain, plain_rows) = move_to(&mut app, link.end + 2);
    assert_eq!(lifted(&plain, link.clone()), 0);

    let (buf, rows) = move_to(&mut app, left + 3);
    assert_eq!(lifted(&buf, link.clone()), link.len());
    assert_eq!(lifted(&buf, 0..left), 0);
    assert_eq!(lifted(&buf, link.end..buf.area.width), 0);
    assert_eq!(rows, plain_rows, "the hovered frame shows the same text");

    let (buf, _) = move_to(&mut app, link.end + 2);
    assert_eq!(lifted(&buf, link), 0);
}

/// The page the focused PDF preview shows once its work has landed.
fn current_pdf_page(app: &mut App) -> u32 {
    settle_pdf(app);
    app.editor
        .image
        .as_ref()
        .and_then(|i| i.pdf.as_ref())
        .expect("a PDF tab must carry page state")
        .current_page
}

/// Push `path`'s modified time `secs` into the future, so the next look at
/// it sees a new version whatever the clock's resolution.
fn bump_mtime(path: &std::path::Path, secs: u64) {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(secs))
        .unwrap();
}

/// #2069 / #2827: opening a PDF from Explorer (Enter or single-click) returns
/// immediately without waiting for page 1, hands keyboard focus to the editor,
/// turns pages with arrows/PageDown/Space/Home/End, rebakes the Kitty overlay
/// across page turns, and works when opened over a Markdown preview.
#[test]
fn pdf_keyboard_paging_explorer_open_overlay_rebake_and_handoff() {
    require_pdf_backend();
    let tmp = tempfile::tempdir().unwrap();
    write_three_page_pdf(&tmp.path().join("doc.pdf"));

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.cell_pixel = Some((8, 16));
    open_from_explorer(&mut app, "doc.pdf");
    assert!(app.editor.image.as_ref().is_some_and(|i| i.pdf.is_some()));
    assert!(
        !app.editor.pdf_page_shown(),
        "open must not wait for page 1"
    );
    assert!(app.editor.pdf_jobs.rendering());
    assert!(matches!(app.focus, Pane::Editor));

    settle_pdf(&mut app);
    assert!(app.editor.pdf_page_shown());
    assert_eq!(app.editor.pdf_page(), Some(1));

    // Turning a page rebakes the inline image overlay payload.
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 30,
    };
    app.update_editor_image_overlay(0, area);
    let page1 = app
        .editor_image_payload(0)
        .map(|(osc, _)| osc.to_string())
        .expect("page 1 must bake");

    app.handle_key(key(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(current_pdf_page(&mut app), 2, "Right goes to page 2");
    app.update_editor_image_overlay(0, area);
    let page2 = app
        .editor_image_payload(0)
        .map(|(osc, _)| osc.to_string())
        .expect("page 2 must bake");
    assert_ne!(page1, page2, "overlay must rebake across page turns");

    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(current_pdf_page(&mut app), 1);
    app.handle_key(key(KeyCode::PageDown, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(current_pdf_page(&mut app), 2);
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(current_pdf_page(&mut app), 3);
    app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(current_pdf_page(&mut app), 1);

    // After Enter on the preview, Right and Space turn PDF pages.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    click_open_in_explorer(&mut app, "doc.pdf");
    assert_eq!(current_pdf_page(&mut app), 1);
    assert!(app.is_explorer_focused());
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(matches!(app.focus, Pane::Editor));
    app.handle_key(key(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(current_pdf_page(&mut app), 2);
    app.handle_key(key(KeyCode::Char(' '), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(current_pdf_page(&mut app), 3);

    // #2069: opening a PDF over a Markdown preview drops the preview.
    let (_tmp2, mut app) = markdown_preview_then_one_click("doc.pdf", write_three_page_pdf);
    app.handle_key(key(KeyCode::PageDown, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(current_pdf_page(&mut app), 2);
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.editor.image.is_none(), "Cmd+W closes PDF tab");
}

/// #2824: PDF page turns return at once and render one page at a time while
/// coalescing repeats to the latest target, and early End / End-then-Home
/// before the page count arrives land on the last / first page respectively.
#[test]
fn pdf_async_page_turns_coalesce_and_honor_early_end_home() {
    require_pdf_backend();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("doc.pdf");
    write_three_page_pdf(&path);

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&path).unwrap();
    app.focus_pane(Pane::Editor);
    settle_pdf(&mut app);
    let page_one = app.editor.image.as_ref().unwrap().bytes.clone();

    app.handle_key(key(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.pdf_page(), Some(1), "does not block on render");
    assert_eq!(app.editor.image.as_ref().unwrap().bytes, page_one);
    assert_eq!(app.editor.pdf_target_page(), Some(2));
    app.handle_key(key(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.pdf_jobs.rendering_page(),
        Some(2),
        "only one page renders at a time"
    );
    assert_eq!(app.editor.pdf_target_page(), Some(3));
    assert_eq!(current_pdf_page(&mut app), 3);

    // End pressed before page_count arrives lands on page 3 once count is in.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&path).unwrap();
    app.focus_pane(Pane::Editor);
    let page_count = |app: &App| {
        app.editor
            .image
            .as_ref()
            .and_then(|i| i.pdf.as_ref())
            .and_then(|pdf| pdf.page_count)
    };
    assert_eq!(page_count(&app), None);
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(current_pdf_page(&mut app), 3);
    assert_eq!(page_count(&app), Some(3));

    // End then Home before page_count arrives honors the newer wish (page 1).
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&path).unwrap();
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(current_pdf_page(&mut app), 1);
}

/// PDF mouse wheel: coalesces same-direction bursts, reverses immediately,
/// never wraps at page 1 or the last page, and scopes cooldown per document.
#[test]
fn pdf_wheel_paging_coalescing_ends_and_per_document_cooldown() {
    require_pdf_backend();
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.pdf");
    let b = tmp.path().join("b.pdf");
    write_three_page_pdf(&a);
    write_three_page_pdf(&b);

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&a).unwrap();
    let (col, row) = place_editor_pane(&mut app);

    // No wrap at page 1.
    wheel(&mut app, MouseEventKind::ScrollUp, col, row);
    assert_eq!(current_pdf_page(&mut app), 1);

    // Same-direction burst coalesces to one step; immediate reversal returns.
    wheel(&mut app, MouseEventKind::ScrollDown, col, row);
    wheel(&mut app, MouseEventKind::ScrollDown, col, row);
    wheel(&mut app, MouseEventKind::ScrollDown, col, row);
    assert_eq!(current_pdf_page(&mut app), 2);
    wheel(&mut app, MouseEventKind::ScrollUp, col, row);
    assert_eq!(current_pdf_page(&mut app), 1);

    // No wrap at last page.
    app.jump_pdf_page(3);
    wheel(&mut app, MouseEventKind::ScrollDown, col, row);
    assert_eq!(current_pdf_page(&mut app), 3);

    // Cooldown is per document: switching to b.pdf does not swallow its first tick.
    app.editor.open(&b).unwrap();
    let (col, row) = place_editor_pane(&mut app);
    app.last_pdf_wheel = Some((std::time::Instant::now(), 1, Some(a)));
    wheel(&mut app, MouseEventKind::ScrollDown, col, row);
    assert_eq!(current_pdf_page(&mut app), 2);
}

/// A PDF whose first page fails in the background says so in the status
/// line, as the open that waited for it did: a `.pdf` names the failure, and
/// a file only sniffed as a PDF says why it went to the hex viewer (#2829
/// review). The open had said "Opened …" long before.
#[test]
fn a_pdf_whose_first_page_fails_says_why_once_it_lands() {
    require_pdf_backend();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("half.pdf"), b"%PDF-1.4\nnot really a pdf\n").unwrap();
    std::fs::write(tmp.path().join("broken"), b"%PDF-1.4\nnot really a pdf\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    open_from_explorer(&mut app, "half.pdf");
    settle_pdf(&mut app);
    assert!(
        app.status.contains("PDF page 1 failed"),
        "the failure is said: {}",
        app.status
    );
    open_from_explorer(&mut app, "broken");
    settle_pdf(&mut app);
    assert!(app.editor.hex.is_some(), "status: {}", app.status);
    assert!(
        app.status.contains("in the hex viewer") && app.status.contains("could not render"),
        "why it went to hex is said: {}",
        app.status
    );
}

/// #2827 / #2830: external PDF rebuilds render asynchronously and report once
/// landed, sibling files modified during a rebuild still reload, and a newer
/// PDF written while a failing rebuild renders is picked up once it lands.
#[test]
fn pdf_async_reload_handles_status_sibling_tabs_and_concurrent_rewrite() {
    require_pdf_backend();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("doc.pdf");
    let notes = tmp.path().join("notes.txt");
    write_three_page_pdf(&path);
    std::fs::write(&notes, "old\n").unwrap();

    // #2827: rebuild renders on a job and reports Reloaded only once landed.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&path).unwrap();
    settle_pdf(&mut app);
    write_three_page_pdf(&path);
    bump_mtime(&path, 2);
    app.status.clear();
    app.reload_open_file_after_external_change();
    assert!(app.editor.pdf_jobs.reloading());
    assert!(!app.status.contains("Reloaded"), "{}", app.status);
    settle_pdf(&mut app);
    assert!(
        app.status.contains("Reloaded") && app.status.contains("doc.pdf"),
        "{}",
        app.status
    );

    // #2830: another tab written while a PDF rebuild renders still reloads.
    app.editor.open_pinned(&notes).unwrap();
    app.editor.open_pinned(&path).unwrap();
    settle_pdf(&mut app);
    write_three_page_pdf(&path);
    bump_mtime(&path, 4);
    app.reload_open_file_after_external_change();
    assert!(app.editor.pdf_jobs.reloading());
    std::fs::write(&notes, "new\n").unwrap();
    bump_mtime(&notes, 4);
    settle_pdf(&mut app);
    let tab = app
        .editor
        .iter_tabs()
        .find(|t| t.path.as_deref() == Some(notes.as_path()))
        .expect("the notes tab");
    assert_eq!(tab.lines.first().map(String::as_str), Some("new"));

    // #2830: a PDF written again while its rebuild renders shows the newer file.
    let one_page = concat!(
        "%PDF-1.4\n",
        "1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n",
        "2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n",
        "3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]/Contents 4 0 R>>endobj\n",
        "4 0 obj<</Length 27>>stream\n0 0 1 rg 10 10 100 100 re f\nendstream endobj\n",
        "trailer<</Root 1 0 R/Size 5>>\n%%EOF\n",
    );
    let path2 = tmp.path().join("doc2.pdf");
    write_three_page_pdf(&path2);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&path2).unwrap();
    settle_pdf(&mut app);
    write_three_page_pdf(&path2);
    bump_mtime(&path2, 2);
    *crate::pdf::FAIL_RASTERIZE_ONCE_FOR_TEST.lock().unwrap() = Some((path2.clone(), 1));
    app.reload_open_file_after_external_change();
    assert!(app.editor.pdf_jobs.reloading());
    std::fs::write(&path2, one_page).unwrap();
    bump_mtime(&path2, 4);
    app.reload_open_file_after_external_change();
    settle_pdf(&mut app);
    let count = app
        .editor
        .image
        .as_ref()
        .and_then(|i| i.pdf.as_ref())
        .and_then(|pdf| pdf.page_count);
    assert_eq!(count, Some(1), "the newer file is shown: {}", app.status);
}

/// #1591: image tabs swallow navigation/editing keys and wheel, close on Cmd+W,
/// draw half blocks when no inline-image protocol is active, and place Kitty
/// previews below text so popups paint over them.
#[test]
fn image_tab_read_only_keys_half_blocks_z_layer_and_cmd_w() {
    use crate::iterm2_inline::InlineImageProtocol;

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("shot.png");
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(6, 6, image::Rgba([10, 200, 30, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("encode test png");
    std::fs::write(&path, &png).unwrap();

    // Read-only key/wheel guard and Cmd+W close.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    open_from_explorer(&mut app, "shot.png");
    assert!(app.editor.image.is_some());
    let (col, row) = place_editor_pane(&mut app);
    for code in [
        KeyCode::Right,
        KeyCode::Left,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::PageDown,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::Char('x'),
    ] {
        app.handle_key(key(code, KeyModifiers::NONE)).unwrap();
    }
    wheel(&mut app, MouseEventKind::ScrollDown, col, row);
    wheel(&mut app, MouseEventKind::ScrollUp, col, row);
    assert_eq!(app.editor.lines, [""], "image tab is read-only");
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.editor.image.is_none(), "Cmd+W closes image tab");

    // #1591: half-block fallback only when InlineImageProtocol::None.
    let half_blocks = |protocol| {
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.inline_protocol = protocol;
        app.editor.open(&path).unwrap();
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        term.backend()
            .buffer()
            .content()
            .iter()
            .filter(|c| c.symbol() == "\u{2580}" && c.fg == Color::Rgb(10, 200, 30))
            .count()
    };
    assert_eq!(half_blocks(InlineImageProtocol::None), 18);
    assert_eq!(half_blocks(InlineImageProtocol::Kitty), 0);
    assert_eq!(half_blocks(InlineImageProtocol::ITerm2), 0);

    // Kitty preview sits below text and non-default backgrounds.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.inline_protocol = InlineImageProtocol::Kitty;
    app.cell_pixel = Some((8, 16));
    app.editor.open(&path).unwrap();
    app.update_editor_image_overlay(
        0,
        Rect {
            x: 0,
            y: 0,
            width: 60,
            height: 30,
        },
    );
    let (osc, _) = app.editor_image_payload(0).expect("preview must bake");
    assert!(
        osc.contains(&format!(
            "z={}",
            crate::iterm2_inline::KITTY_Z_BELOW_TEXT_AND_BG
        )),
        "preview sits below text: {:?}",
        &osc[..osc.len().min(120)]
    );
}

/// #682: dual editor image overlay slots and ORed one-shot clearing, 3-way
/// split slot clamping, cells_fingerprint bounds, screen-wipe / underlay
/// protocol policies, and iTerm2-only activity icon keepalive.
#[test]
fn inline_image_overlay_slots_eviction_underlays_and_keepalive() {
    use crate::iterm2_inline::InlineImageProtocol;
    use ratatui::buffer::Buffer;

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let layout = |name: &str| EditorImageLayout {
        cell_x: 0,
        cell_y: 0,
        cell_w: 10,
        cell_h: 10,
        path: tmp.path().join(name),
        page: 1,
        generation: 0,
    };

    // Dual-slot payloads and one-shot clear latch across both columns.
    app.overlays.editor[0].set_test_state(Some("left-osc".into()), Some(layout("l.png")), true);
    app.overlays.editor[1].set_test_state(Some("right-osc".into()), Some(layout("r.png")), true);
    assert_eq!(
        app.editor_image_payload(0).map(|(o, _)| o),
        Some("left-osc")
    );
    assert_eq!(
        app.editor_image_payload(1).map(|(o, _)| o),
        Some("right-osc")
    );
    app.disable_editor_image(0);
    assert!(app.overlays.editor[0].image_is_none());
    assert!(app.overlays.editor[0].layout_is_none());
    assert!(app.consume_editor_image_clear(), "first call reports clear");
    assert!(!app.consume_editor_image_clear(), "second call is a no-op");
    app.disable_editor_image(1);
    assert!(app.consume_editor_image_clear(), "ORed latch catches col 1");
    assert!(!app.consume_editor_image_clear());

    // 3-way split clamps focused_image_side inside the two overlay slots.
    let mut split_app = app_with_open_file(tmp.path(), "a.txt", "hello");
    split_app.split_editor_dir(editor_layout::SplitDir::Horizontal, true);
    split_app.split_editor_dir(editor_layout::SplitDir::Vertical, true);
    assert_eq!(split_app.editor_layout.active_dfs_index(), 2);
    assert!(split_app.focused_image_side() < 2);

    // cells_fingerprint tracks writes inside the rect only and clamps edges.
    let mut buf = Buffer::empty(Rect::new(0, 0, 20, 10));
    let before = super::cells_fingerprint(&buf, 2, 2, 5, 3);
    buf[(15, 8)].set_symbol("x");
    assert_eq!(super::cells_fingerprint(&buf, 2, 2, 5, 3), before);
    buf[(3, 3)].set_symbol("x");
    assert_ne!(super::cells_fingerprint(&buf, 2, 2, 5, 3), before);
    let _ = super::cells_fingerprint(&buf, 18, 8, 10, 10);

    // Protocol policies: screen wipe, underlay resending, activity keepalive.
    for (p, wipe, keepalive) in [
        (InlineImageProtocol::Kitty, false, false),
        (InlineImageProtocol::ITerm2, true, true),
        (InlineImageProtocol::Sixel, true, false),
        (InlineImageProtocol::None, true, false),
    ] {
        app.inline_protocol = p;
        assert_eq!(app.image_eviction_needs_screen_wipe(), wipe, "{p:?}");
        if p != InlineImageProtocol::None {
            assert_eq!(app.activity_keepalive_allowed(), keepalive, "{p:?}");
        }
    }

    app.overlays.terminal_image.set(
        String::from("img"),
        super::TerminalImageLayout {
            cell_x: 1,
            cell_y: 1,
            cell_w: 4,
            cell_h: 2,
            seq: 0,
            pane: 0,
        },
    );
    let quiet = Buffer::empty(Rect::new(0, 0, 10, 5));
    let mut busy = quiet.clone();
    busy[(2, 1)].set_symbol("x");
    app.inline_protocol = InlineImageProtocol::ITerm2;
    assert_ne!(
        app.image_underlays(&quiet).terminal,
        app.image_underlays(&busy).terminal
    );
    app.inline_protocol = InlineImageProtocol::Kitty;
    assert_eq!(
        app.image_underlays(&quiet).terminal,
        app.image_underlays(&busy).terminal
    );
}

/// Output scrolling under an on-screen inline image moves only the
/// placement row; re-running the full decode + Lanczos resize + PNG encode
/// per scrolled row froze the render thread for the whole pane height on
/// any real photo.
#[test]
fn a_scrolled_inline_image_reuses_its_baked_payload() {
    let (_tmp, mut app) =
        app_with_baked_terminal_image(crate::iterm2_inline::InlineImageProtocol::Kitty);
    let y0 = app.overlays.terminal_image.layout().unwrap().cell_y;
    let bakes = crate::iterm2_inline::FIT_IMAGE_BAKES.with(|c| c.get());
    app.terminals[0].feed_bytes_for_test(b"\r\n\r\n");
    app.update_terminal_image_overlay();
    let l = app.overlays.terminal_image.layout().unwrap();
    assert_eq!(l.cell_y, y0 - 2, "the placement follows the anchor");
    assert_eq!(
        crate::iterm2_inline::FIT_IMAGE_BAKES.with(|c| c.get()),
        bakes,
        "a pure row move must not re-decode the image"
    );
}

/// iTerm2 OSC-1337 inline-image drag artefacts (`iTerm2.<rand>.png`) are
/// filtered out of dropped paths and never pasted as raw text into the editor.
#[test]
fn iterm2_image_drag_artefact_is_filtered_from_drop_and_paste() {
    let tmp = tempfile::tempdir().unwrap();
    let temp_dir = tmp.path().join("T").join("com.googlecode.iterm2");
    std::fs::create_dir_all(&temp_dir).unwrap();
    let fake = temp_dir.join("iTerm2.5AO7K5.png");
    std::fs::write(&fake, b"\x89PNG\r\n\x1a\n").unwrap();
    let payload = format!("{}\n", fake.display());

    assert!(
        parse_dropped_paths(&payload).is_empty(),
        "iTerm2 drag temp file must be filtered out"
    );
    let mut app = editor_app_with_lines(&[""]);
    app.focus_pane(Pane::Editor);
    app.handle_paste(&payload);
    assert_eq!(
        app.editor.lines,
        [""],
        "iTerm2 drag artefact path must not paste into the editor"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn iterm2_and_terminal_scripts_shell_quote_paths_with_spaces() {
    let exe = std::path::Path::new("/usr/local/bin/croft");
    let root = std::path::Path::new("/home/me/My Project");
    let file = std::path::Path::new("/home/me/My Project/a b.rs");

    let iterm = iterm2_new_window_script(exe, root, file);
    assert!(
        iterm
            .contains(r#"tell application "iTerm" to create window with default profile command "#),
        "{iterm}"
    );
    // Each path single-quoted so the space survives the shell.
    assert!(iterm.contains("'/home/me/My Project'"), "{iterm}");
    assert!(iterm.contains("'/home/me/My Project/a b.rs'"), "{iterm}");

    // The window opens focused on the file: --zen is part of the invocation.
    assert!(iterm.contains("--zen"), "{iterm}");

    let term = apple_terminal_new_window_script(exe, root, file);
    assert!(
        term.contains(r#"tell application "Terminal" to do script "#),
        "{term}"
    );
    assert!(
        term.contains("--open-file '/home/me/My Project/a b.rs' --zen"),
        "{term}"
    );
}

/// #2062: single and batched inline-image writers emit the exact caret guard
/// (hide/save, 1-based cursor positioning, payload, restore, optional show),
/// and a single image matches a batch of one.
#[test]
fn inline_image_writers_wrap_single_and_batched_pictures_in_caret_guard() {
    let mut shown = Vec::new();
    write_inline_image(&mut shown, 4, 2, b"PICTURE", true);
    assert_eq!(
        shown.as_slice(),
        b"\x1b[?25l\x1b[s\x1b[3;5HPICTURE\x1b[u\x1b[?25h".as_slice()
    );

    let mut hidden = Vec::new();
    write_inline_image(&mut hidden, 0, 0, b"PICTURE", false);
    assert_eq!(
        hidden.as_slice(),
        b"\x1b[?25l\x1b[s\x1b[1;1HPICTURE\x1b[u".as_slice()
    );

    let mut far = Vec::new();
    write_inline_image(&mut far, 239, 66, b"", true);
    assert_eq!(
        far.as_slice(),
        b"\x1b[?25l\x1b[s\x1b[67;240H\x1b[u\x1b[?25h".as_slice()
    );

    let mut icons = Vec::new();
    write_inline_images(
        &mut icons,
        [
            (0, 1, &b"FILES"[..]),
            (0, 3, &b"SEARCH"[..]),
            (2, 3, &b"7"[..]),
        ],
        false,
    );
    assert_eq!(
        icons.as_slice(),
        b"\x1b[?25l\x1b[s\x1b[2;1HFILES\x1b[4;1HSEARCH\x1b[4;3H7\x1b[u".as_slice()
    );

    let mut none = Vec::new();
    write_inline_images(&mut none, [], true);
    assert_eq!(
        none.as_slice(),
        b"\x1b[?25l\x1b[s\x1b[u\x1b[?25h".as_slice()
    );

    let mut one = Vec::new();
    write_inline_image(&mut one, 5, 9, b"PICTURE", true);
    let mut batch_of_one = Vec::new();
    write_inline_images(&mut batch_of_one, [(5, 9, &b"PICTURE"[..])], true);
    assert_eq!(one, batch_of_one);
}

/// #2062: every activity-bar icon's pictures come out of the icon table
/// exactly as the per-icon code baked them: its own picture and Kitty id,
/// the view icons centered, the gear and the heart lower, the heart in its
/// own ink and with no selected picture.
#[test]
fn every_activity_icon_bakes_as_it_did_before_the_table() {
    use crate::iterm2_inline as ki;
    let input = ChromeBakeInput {
        protocol: ki::InlineImageProtocol::Kitty,
        cell: (8, 16),
        is_tmux: false,
        icon_bg: ::image::Rgba([30, 30, 30, 255]),
        icon_ink: ki::IconInk::default(),
        sponsor_ink: ki::IconInk::new((200, 60, 120), (230, 90, 150), (0, 0, 0)),
    };
    let images = App::bake_chrome_images(&input)
        .activity
        .expect("the activity icons bake");
    let (w, h) = (ACTIVITY_BAR_WIDTH, ACTIVITY_ICON_HEIGHT);
    let canvas = (8 * u32::from(w), 16 * u32::from(h));
    let lower = i64::from(canvas.1);
    let picture = |src: &[u8], state: ki::IconState, ink: ki::IconInk, bias: i64, id: u32| {
        let png =
            ki::compose_icon_svg(src, canvas.0, canvas.1, state, ink, input.icon_bg, bias).unwrap();
        let raw = ki::build_inline_image(input.protocol, &png, w, h, false, id).unwrap();
        ki::maybe_tmux_wrap(input.protocol, false, raw)
    };
    let before = [
        (ki::EXPLORER_SRC_SVG, 0, ki::KITTY_ID_EXPLORER),
        (ki::SEARCH_SRC_SVG, 0, ki::KITTY_ID_SEARCH),
        (ki::SOURCE_CONTROL_SRC_SVG, 0, ki::KITTY_ID_SOURCE_CONTROL),
        (ki::REMOTE_SRC_SVG, 0, ki::KITTY_ID_REMOTE),
        (ki::RUN_DEBUG_SRC_SVG, 0, ki::KITTY_ID_RUN_DEBUG_BAR),
        (ki::EXTENSIONS_SRC_SVG, 0, ki::KITTY_ID_EXTENSIONS),
        (ki::TESTING_SRC_SVG, 0, ki::KITTY_ID_TESTING),
        (ki::CODEQL_SRC_SVG, 0, ki::KITTY_ID_CODEQL),
        (ki::SPONSOR_HEART_SRC_SVG, lower, ki::KITTY_ID_SPONSOR),
        (ki::SETTINGS_GEAR_SRC_SVG, lower, ki::KITTY_ID_SETTINGS),
    ];
    for (icon, (src, bias, id)) in ActivityIcon::ALL.into_iter().zip(before) {
        let ink = if icon == ActivityIcon::Sponsor {
            input.sponsor_ink
        } else {
            input.icon_ink
        };
        let baked = &images.icons[icon as usize];
        let active = (icon != ActivityIcon::Sponsor)
            .then(|| picture(src, ki::IconState::Active, ink, bias, id));
        assert_eq!(baked.active, active, "{icon:?} selected");
        assert_eq!(
            baked.inactive,
            picture(src, ki::IconState::Inactive, ink, bias, id),
            "{icon:?} at rest"
        );
        assert_eq!(
            baked.hovered,
            picture(src, ki::IconState::Hovered, ink, bias, id),
            "{icon:?} hovered"
        );
    }
}

/// A tab with two views filled fails the test-only check (#2062), even in a
/// group without focus, and the check runs on every key: the hex view and
/// the rendered log here sit on one tab of the group the split left behind.
#[test]
#[should_panic(expected = "shows 2 views at once: hex, log")]
fn two_views_on_one_tab_fail_the_check_in_any_group() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("notes.txt");
    std::fs::write(&f, "one\ntwo\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.split_editor();
    let left = app
        .editor_layout
        .inactive_groups_mut()
        .next()
        .expect("staging: the split leaves one group without focus");
    left.hex = Some(crate::hex::HexView::open(&f).unwrap());
    left.log = Some(crate::log_view::LogView::open(&f).unwrap());

    let _ = app.handle_key(key(KeyCode::Down, KeyModifiers::NONE));
}

/// A 300-line rendered log (an escape on line 1 makes it one), open in a
/// drawn 100x30 app with the editor focused (#1189).
fn open_rendered_log(tmp: &tempfile::TempDir) -> App {
    let p = tmp.path().join("build.log");
    let mut body = String::from("\u{1b}[32mINFO\u{1b}[0m line 1\n");
    for i in 2..=300 {
        body.push_str(&format!("line {i}\n"));
    }
    std::fs::write(&p, &body).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.open(&p).unwrap();
    assert!(app.editor.log.is_some(), "the fixture is a rendered log");
    draw(&mut app, 100, 30);
    app
}

/// #1189: keyboard scrolling, wheel-scroll continuation, and read-only editing
/// guard on a rendered log vs editable plain `.log` files.
#[test]
fn rendered_log_keyboard_scroll_wheel_handoff_and_read_only_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = open_rendered_log(&tmp);
    let press = |app: &mut App, code, mods| app.handle_key(key(code, mods)).unwrap();

    press(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
    let page = app.editor.scroll;
    assert!(page > 10, "PageDown moves a screen: {page}");
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.editor.scroll, page + 1);
    press(&mut app, KeyCode::Up, KeyModifiers::NONE);
    press(&mut app, KeyCode::PageUp, KeyModifiers::NONE);
    assert_eq!(app.editor.scroll, 0);
    press(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    let tail = app.editor.scroll;
    assert!(tail > 250, "Ctrl+End reaches the tail: {tail}");
    press(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    assert_eq!(app.editor.scroll, 0);
    press(&mut app, KeyCode::End, KeyModifiers::NONE);
    assert_eq!(app.editor.scroll, tail);
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.editor.scroll, tail, "stops at the tail");
    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    assert_eq!(app.editor.scroll, 0);

    // Keys after a wheel scroll continue from that position; unbound keys no-op.
    app.editor.scroll_down(25);
    assert_eq!(app.editor.scroll, 25);
    press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.editor.scroll, 26);
    press(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
    assert_eq!(app.editor.scroll, 26);

    // Typing / pasting changes nothing on a rendered log; a plain .log edits normally.
    for code in [
        KeyCode::Char('z'),
        KeyCode::Enter,
        KeyCode::Backspace,
        KeyCode::Tab,
    ] {
        press(&mut app, code, KeyModifiers::NONE);
    }
    app.clipboard_reader = || Some(String::from("pasted"));
    press(&mut app, KeyCode::Char('v'), KeyModifiers::SUPER);
    assert!(!app.editor.dirty);
    assert_eq!(app.editor.lines, [""]);

    let plain = tmp.path().join("plain.log");
    std::fs::write(&plain, "line 1\nline 2\n").unwrap();
    app.editor.open(&plain).unwrap();
    assert!(app.editor.log.is_none());
    press(&mut app, KeyCode::Char('z'), KeyModifiers::NONE);
    assert!(app.editor.dirty);
    assert_eq!(app.editor.lines[0], "zline 1");
}

/// #257: Enter and Shift+Enter step through a log's matches. The log has no
/// caret to carry the position, so the walk is anchored on the active match
/// alone; without that anchor every Enter would re-find the same line.
#[test]
fn enter_steps_through_matches_in_a_rendered_log() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("run.log");
    std::fs::write(
        &p,
        "\u{1b}[31mFAIL\u{1b}[0m one\nok\n\u{1b}[31mFAIL\u{1b}[0m two\nok\n",
    )
    .unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.open(&p).unwrap();
    assert!(app.editor.log.is_some());

    app.handle_key(key(KeyCode::Char('f'), KeyModifiers::SUPER))
        .unwrap();
    for ch in "FAIL".chars() {
        app.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(app.editor_find.as_ref().map(|s| s.match_count), Some(2));
    assert_eq!(app.editor.active_search_match.map(|(r, _, _)| r), Some(0));

    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.active_search_match.map(|(r, _, _)| r), Some(2));
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.active_search_match.map(|(r, _, _)| r), Some(0));
    app.handle_key(key(KeyCode::Enter, KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(app.editor.active_search_match.map(|(r, _, _)| r), Some(2));
}

/// #257 / #404: rendered ANSI log drag selection paints and copies visible text
/// (stripped of escapes), clamps drags past short lines, aligns double-width
/// CJK columns, and clears `last_body` when rendered into a zero-sized rect.
#[test]
fn rendered_log_selection_paint_copy_wide_chars_and_zero_area() {
    use crossterm::event::{MouseButton, MouseEventKind};
    use ratatui::widgets::Widget;

    let tmp = tempfile::tempdir().unwrap();
    let render_editor =
        |app: &mut App, term: &mut ratatui::Terminal<ratatui::backend::TestBackend>| {
            let mut buf = ratatui::buffer::Buffer::empty(Rect::new(0, 0, 100, 30));
            term.draw(|frame| app.render(frame)).unwrap();
            let area = app.editor.last_area;
            (&mut app.editor).render(area, &mut buf);
            let body = app.editor.log.as_ref().unwrap().last_body;
            (buf, body)
        };
    let selected_bg = crate::theme::Theme::BLACK.selection();

    // Multi-line ANSI selection + paint parity + Cmd+C.
    let run = tmp.path().join("run.log");
    std::fs::write(
        &run,
        "\u{1b}[32mINFO\u{1b}[0m starting up\n\u{1b}[31mERROR\u{1b}[0m disk full\nbye\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.open(&run).unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let body = app.editor.log.as_ref().unwrap().last_body;
    assert!(body.width > 0 && body.height > 0);
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        body.x,
        body.y,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        body.x + 10,
        body.y + 1,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        body.x + 10,
        body.y + 1,
    ));
    let log = app.editor.log.as_ref().unwrap();
    assert!(log.has_selection() && !log.dragging);
    let (text, clamped) = log.selection_text();
    assert!(!clamped);
    assert_eq!(text, "INFO starting up\nERROR disk");
    let (buf, body) = render_editor(&mut app, &mut term);
    for (r, expected) in text.split('\n').map(|l| l.chars().count()).enumerate() {
        let y = body.y + r as u16;
        let painted = (body.x..body.x + body.width)
            .filter(|x| buf[(*x, y)].style().bg == Some(selected_bg))
            .count();
        assert_eq!(painted, expected, "row {r} paint vs copy mismatch");
    }
    app.handle_key(key(KeyCode::Char('c'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.status.starts_with("Copied"), "{:?}", app.status);

    // Dragging far past a short line's end paints only what it copies.
    let short = tmp.path().join("short.log");
    std::fs::write(&short, "\u{1b}[31mabc\u{1b}[0m\nlonger second line here\n").unwrap();
    app.editor.open(&short).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let body = app.editor.log.as_ref().unwrap().last_body;
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        body.x,
        body.y,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        body.x + 60,
        body.y,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        body.x + 60,
        body.y,
    ));
    let (text, _) = app.editor.log.as_ref().unwrap().selection_text();
    assert_eq!(text, "abc");
    let (buf, body) = render_editor(&mut app, &mut term);
    let painted = (body.x..body.x + body.width)
        .filter(|x| buf[(*x, body.y)].style().bg == Some(selected_bg))
        .count();
    assert_eq!(painted, text.chars().count());

    // #404: double-width CJK characters keep columns and hit-testing aligned.
    let wide = tmp.path().join("wide.log");
    std::fs::write(
        &wide,
        "\u{1b}[31m\u{4e2d}\u{6587}\u{1b}[0m \u{1b}[32mX\u{1b}[0m\n",
    )
    .unwrap();
    app.editor.open(&wide).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let body = app.editor.log.as_ref().unwrap().last_body;
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        body.x + 5,
        body.y,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        body.x + 6,
        body.y,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        body.x + 6,
        body.y,
    ));
    let (text, _) = app.editor.log.as_ref().unwrap().selection_text();
    assert_eq!(text, "X", "cell 5 is X, two cells past the wide pair");
    let (buf, body) = render_editor(&mut app, &mut term);
    assert_eq!(buf[(body.x + 2, body.y)].symbol(), "\u{6587}");
    assert_eq!(buf[(body.x + 5, body.y)].symbol(), "X");
    let painted: Vec<u16> = (body.x..body.x + body.width)
        .filter(|x| buf[(*x, body.y)].style().bg == Some(selected_bg))
        .collect();
    assert_eq!(painted, [body.x + 5]);

    // Zero-sized render clears stale last_body.
    let mut e = crate::widgets::editor::Editor::new();
    e.open(&run).unwrap();
    let mut b = ratatui::buffer::Buffer::empty(Rect::new(0, 0, 40, 8));
    (&mut e).render(Rect::new(0, 0, 40, 8), &mut b);
    assert!(e.log.as_ref().unwrap().last_body.height > 0);
    (&mut e).render(Rect::new(0, 0, 0, 0), &mut b);
    assert_eq!(e.log.as_ref().unwrap().last_body, Rect::default());
}

/// #394 / #1538: a large log opens on a partial index (header & truncated find
/// flag reflect it), `poll_log_index` finishes it, and reloading while scrolled
/// to the end settles on the newly appended last line.
#[test]
fn large_log_background_indexing_find_and_tail_follow_on_reload() {
    use ratatui::widgets::Widget as _;
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("huge.log");
    let mut body = Vec::new();
    body.extend_from_slice(b"\x1b[32mINFO\x1b[0m head\n");
    let mut lines = 1usize;
    while (body.len() as u64) < crate::log_view::HEAD_INDEX_BYTES + 1024 * 1024 {
        body.extend_from_slice(format!("line{lines} some padding text\n").as_bytes());
        lines += 1;
    }
    body.extend_from_slice(b"\x1b[31mERROR\x1b[0m disk full\n");
    let total = lines + 1;
    std::fs::write(&p, &body).unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.open(&p).unwrap();
    let log = app.editor.log.as_ref().expect("opens as a rendered log");
    assert!(log.indexing());
    assert!(log.len() < total);

    let area = Rect::new(0, 0, 80, 12);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let read_header = |app: &mut App, buf: &mut ratatui::buffer::Buffer| -> String {
        (&mut *app.editor).render(area, buf);
        let b = app.editor.log.as_ref().unwrap().last_body;
        (b.x..b.x + b.width)
            .map(|x| buf[(x, b.y - 1)].symbol().to_string())
            .collect()
    };
    let header = read_header(&mut app, &mut buf);
    assert!(header.contains("so far, indexing"), "{header:?}");

    // Find typed against partial index is flagged truncated.
    app.handle_key(key(KeyCode::Char('f'), KeyModifiers::SUPER))
        .unwrap();
    for ch in "disk".chars() {
        app.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE))
            .unwrap();
    }
    assert!(app.editor_find.as_ref().unwrap().count_truncated());

    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the background log index",
        || {
            app.poll_log_index();
            !app.editor.log.as_ref().unwrap().indexing()
        },
    );
    assert_eq!(app.editor.log.as_ref().unwrap().len(), total);
    let header = read_header(&mut app, &mut buf);
    assert!(
        header.contains(&format!("{total} lines ")) && !header.contains("indexing"),
        "{header:?}"
    );
    assert!(!app.poll_log_index(), "finished index asks for no repaints");

    // #1538: scrolled to end, an appended reload settles on the new last line.
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    app.editor.scroll_down(usize::MAX / 2);
    let rows = (app.editor.last_inner.height as usize).saturating_sub(1);
    assert_eq!(app.editor.scroll + rows, total, "view is on the last line");
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        writeln!(f, "\x1b[31mERROR\x1b[0m appended").unwrap();
    }
    app.editor.reload_or_flag_conflict();
    assert!(app.editor.log.as_ref().unwrap().indexing());
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the reloaded background log index",
        || {
            app.poll_log_index();
            !app.editor.log.as_ref().unwrap().indexing()
        },
    );
    assert_eq!(
        app.editor.scroll + rows,
        total + 1,
        "view follows the log to its new last line"
    );
}

/// #466 / #1537: tailspin log highlighting toggles open rendered views and the
/// default, recolours open plain `.log` tabs, and seeds from workspace config
/// at startup.
#[test]
fn log_highlighting_toggle_plain_log_recolour_and_startup_seed() {
    let _exclusive = crate::log_view::DEFAULT_HIGHLIGHT_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let orig_default = crate::log_view::default_highlight();

    let tmp = tempfile::tempdir().unwrap();
    let rendered = tmp.path().join("build.log");
    std::fs::write(
        &rendered,
        b"\x1b[32mok\x1b[0m 2024-01-02 step 1\nplain step 2\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&rendered).unwrap();
    assert!(app.editor.log.is_some());
    let before = app.log_highlight;
    assert_eq!(app.editor.log.as_ref().unwrap().highlight(), before);

    app.toggle_log_highlight();
    assert_eq!(app.log_highlight, !before);
    assert_eq!(app.editor.log.as_ref().unwrap().highlight(), !before);
    assert_eq!(crate::log_view::default_highlight(), !before);
    assert!(app.status.starts_with("Log highlighting (tailspin):"));
    app.toggle_log_highlight();
    assert_eq!(app.log_highlight, before);
    assert_eq!(crate::log_view::default_highlight(), before);

    // #1537: toggling reaches an open plain .log text tab.
    let plain = tmp.path().join("app.log");
    std::fs::write(&plain, "ERROR boom\n").unwrap();
    app.set_log_highlight(true);
    app.editor.open_pinned(&plain).unwrap();
    assert!(app.editor.log.is_none());
    let coloured = |app: &App| !app.editor.highlights_for_test()[0].is_empty();
    assert!(coloured(&app), "ERROR is coloured");
    app.set_log_highlight(false);
    assert!(!coloured(&app), "plain when switched off");
    app.set_log_highlight(true);
    assert!(coloured(&app), "coloured again");

    // #466: App::new seeds the opening default from workspace config.
    let cfg_tmp = tempfile::tempdir().unwrap();
    let layer = crate::config_layers::workspace_config_path(cfg_tmp.path());
    std::fs::create_dir_all(layer.parent().unwrap()).unwrap();
    std::fs::write(&layer, r#"{"disable_log_highlight": true}"#).unwrap();
    STARTUP_LOG_HIGHLIGHT_SEED.with(|c| c.set(None));
    let app = App::new(cfg_tmp.path().to_path_buf()).unwrap();
    assert!(!app.log_highlight);
    assert_eq!(STARTUP_LOG_HIGHLIGHT_SEED.with(|c| c.get()), Some(false));
    std::fs::write(&layer, r#"{"disable_log_highlight": false}"#).unwrap();
    STARTUP_LOG_HIGHLIGHT_SEED.with(|c| c.set(None));
    let app = App::new(cfg_tmp.path().to_path_buf()).unwrap();
    assert!(app.log_highlight);
    assert_eq!(STARTUP_LOG_HIGHLIGHT_SEED.with(|c| c.get()), Some(true));

    crate::log_view::set_default_highlight(orig_default);
}

/// #1363 / #1537 / #1605: Reopen as Preview renders plain UTF-8 captures as a
/// log (preserved on reload, cleared on Reopen as Text, not leaked to other
/// files), toggles Markdown preview keeping unsaved edits, and refuses UTF-16
/// captures and grammar-backed source code.
#[test]
fn reopen_as_preview_dispatches_plain_log_markdown_utf16_and_source() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Plain UTF-8 capture opens as rendered log, keeps preview on reload, and
    // does not leak to the next file.
    let out = tmp.path().join("run.out");
    std::fs::write(&out, "2026-10-08 ERROR boom\nINFO ok\n").unwrap();
    app.editor.open_pinned(&out).unwrap();
    assert!(app.editor.log.is_none());
    app.run_command(Command::ReopenAsPreview);
    assert!(app.editor.log.is_some(), "{:?}", app.status);
    assert!(!app.status.contains("No preview"), "{:?}", app.status);
    std::fs::write(&out, "2026-10-08 ERROR boom\nINFO ok\nWARN late\n").unwrap();
    assert!(app.editor.reload_if_clean().is_some_and(|r| r.is_ok()));
    assert!(app.editor.log.is_some());
    app.run_command(Command::ReopenAsText);
    assert!(app.editor.log.is_none());
    assert_eq!(app.editor.lines[2], "WARN late");
    let other = tmp.path().join("other.out");
    std::fs::write(&other, "plain\n").unwrap();
    app.editor.open_pinned(&out).unwrap();
    app.run_command(Command::ReopenAsPreview);
    app.editor.open(&other).unwrap();
    assert!(app.editor.log.is_none(), "choice belongs to run.out only");

    // UTF-16 capture stays decoded text.
    let utf16 = tmp.path().join("utf16.out");
    let mut bytes = vec![0xFF, 0xFE];
    for u in "ERROR boom\nINFO ok\n".encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(&utf16, bytes).unwrap();
    app.editor.open_pinned(&utf16).unwrap();
    assert_eq!(app.editor.encoding, encoding_rs::UTF_16LE);
    app.run_command(Command::ReopenAsPreview);
    assert!(app.editor.log.is_none());
    assert_eq!(app.editor.lines[0], "ERROR boom");
    assert_eq!(
        app.status,
        "No preview for this file type; showing the text"
    );

    // Grammar-backed source code stays text.
    let src = tmp.path().join("main.rs");
    std::fs::write(&src, "fn main() {}\n").unwrap();
    app.editor.open_pinned(&src).unwrap();
    app.run_command(Command::ReopenAsPreview);
    assert!(app.editor.log.is_none());
    assert_eq!(
        app.status,
        "No preview for this file type; showing the text"
    );

    // #1363 / #1605: Markdown turns preview on (idempotently), preserves unsaved
    // edits, and ReopenAsText returns to source.
    let md = tmp.path().join("t.md");
    std::fs::write(&md, "# Title\n\nSome *text*.\n").unwrap();
    app.editor.open_pinned(&md).unwrap();
    app.editor.cursor_row = 2;
    app.editor.cursor_col = 5;
    app.editor.insert_char('!');
    assert!(app.editor.dirty);
    app.run_command(Command::ReopenAsPreview);
    assert!(app.editor.markdown_preview.is_some());
    assert_eq!(app.status, "Markdown Preview");
    assert!(app.editor.dirty);
    assert_eq!(app.editor.lines[2], "Some !*text*.");
    app.run_command(Command::ReopenAsPreview);
    assert!(app.editor.markdown_preview.is_some());
    app.editor.save_to_disk().unwrap();
    app.run_command(Command::ReopenAsText);
    assert!(app.editor.markdown_preview.is_none(), "{}", app.status);
}

/// #370: a `.http` file runs the request under the caret. The variables
/// substitute from `.http.env.json` on the WIRE only: the status line,
/// history entry, and response tab all carry the raw `{{name}}` form, so
/// the token never leaves the env file. A JSON response opens pretty-printed
/// as `.jsonc`; a PNG response opens through the image path.
#[test]
fn an_http_file_runs_requests_and_keeps_secrets_out_of_history_and_the_tab() {
    use std::io::{Read as _, Write as _};
    let tmp = tempfile::tempdir().unwrap();
    let _cache_lock = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _restore = override_cache_dir(tmp.path().join("cache"));

    let png_bytes = {
        let img: image::RgbaImage = image::ImageBuffer::from_pixel(1, 1, image::Rgba([0, 0, 0, 0]));
        let mut buf: Vec<u8> = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        buf
    };

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen2 = seen.clone();
    let png_served = png_bytes.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            let mut buf = vec![0u8; 8192];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let (body, ct): (Vec<u8>, &str) = if req.starts_with("GET /users") {
                (
                    b"{\"users\":[{\"id\":1,\"name\":\"ada\"}]}".to_vec(),
                    "application/json",
                )
            } else {
                (png_served.clone(), "image/png")
            };
            seen2.lock().unwrap().push(req);
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(head.as_bytes());
            let _ = s.write_all(&body);
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    });

    let http = tmp.path().join("api.http");
    std::fs::write(
        &http,
        "GET {{host}}/users\nAuthorization: Bearer {{token}}\n\n###\nGET {{host}}/logo.png\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join(crate::http_file::ENV_FILE),
        format!("{{\"host\": \"http://127.0.0.1:{port}\", \"token\": \"super-secret-token\"}}"),
    )
    .unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&http).unwrap();
    app.editor.cursor_row = 1;
    app.send_http_request_under_caret();
    assert!(
        app.status.starts_with("Sending GET {{host}}/users"),
        "the status carries the RAW line: {}",
        app.status
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the HTTP response",
        || {
            app.drain_http_responses();
            app.http_run.is_none()
        },
    );
    let opened = app.editor.path.clone().expect("a response tab opened");
    assert_eq!(opened.extension().and_then(|e| e.to_str()), Some("jsonc"));
    let doc = app.editor.lines.join("\n");
    assert!(
        doc.contains("// GET {{host}}/users \u{2192} HTTP/1.1 200 OK"),
        "{doc}"
    );
    assert!(doc.contains("\"users\": ["), "pretty-printed: {doc}");
    assert!(!doc.contains("super-secret-token"));
    assert!(seen.lock().unwrap()[0].contains("Bearer super-secret-token"));
    let hits = app.command_history.search(
        "http GET",
        crate::command_history::HistoryScope::All,
        "",
        "",
    );
    assert_eq!(hits[0].cmd, "http GET {{host}}/users");
    assert_eq!(hits[0].exit, Some(200));
    assert!(!hits[0].cmd.contains("super-secret-token"));

    // The PNG block renders through the image path.
    app.editor.open_pinned(&http).unwrap();
    app.editor.cursor_row = 4;
    app.send_http_request_under_caret();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the PNG response",
        || {
            app.drain_http_responses();
            app.http_run.is_none()
        },
    );
    assert!(app.editor.image.is_some(), "{:?}", app.editor.path);

    // Concurrent send refused; dead worker reported on drain.
    let (dummy_tx, dummy_rx) = std::sync::mpsc::channel();
    app.http_run = Some(HttpRun {
        rx: dummy_rx,
        raw_line: String::from("GET {{host}}/users"),
        started: std::time::Instant::now(),
        cancel: crate::net::RequestCancel::default(),
    });
    app.editor.open_pinned(&http).unwrap();
    app.editor.cursor_row = 0;
    app.send_http_request_under_caret();
    assert_eq!(app.status, "An HTTP request is already in flight");
    drop(dummy_tx);
    assert!(app.drain_http_responses());
    assert!(app.status.contains("worker died"), "{}", app.status);
    assert!(app.http_run.is_none());

    // Transport failure never leaks substituted secrets into status or history.
    let dead_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    std::fs::write(
        tmp.path().join(crate::http_file::ENV_FILE),
        format!(
            "{{\"host\": \"http://127.0.0.1:{dead_port}\", \"token\": \"super-secret-token\"}}"
        ),
    )
    .unwrap();
    let secret_url = tmp.path().join("leak.http");
    std::fs::write(&secret_url, "GET {{host}}/x?api_key={{token}}\n").unwrap();
    app.editor.open_pinned(&secret_url).unwrap();
    app.editor.cursor_row = 0;
    app.send_http_request_under_caret();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the refused connection",
        || {
            app.drain_http_responses();
            app.http_run.is_none()
        },
    );
    assert!(app.status.contains("failed"), "{}", app.status);
    assert!(!app.status.contains("super-secret-token"), "{}", app.status);
    let hits =
        app.command_history
            .search("api_key", crate::command_history::HistoryScope::All, "", "");
    assert_eq!(hits[0].exit, None);
    assert!(!hits[0].cmd.contains("super-secret-token"));

    // Unbound holes refuse to send.
    app.editor.open_pinned(&http).unwrap();
    std::fs::remove_file(tmp.path().join(crate::http_file::ENV_FILE)).unwrap();
    app.editor.cursor_row = 0;
    app.send_http_request_under_caret();
    assert!(
        app.status.contains("no value for {{host}}, {{token}}"),
        "{}",
        app.status
    );
    assert!(app.http_run.is_none());
}

/// #1186: `.http` file variables (`@base = ...`) fill requests, refuse sending
/// when the caret is on the declaration line, and still reject undefined holes.
#[test]
fn http_file_variables_resolve_and_guard_undefined_or_non_request_lines() {
    let tmp = tempfile::tempdir().unwrap();
    let http = tmp.path().join("api.http");
    std::fs::write(
        &http,
        "@base = http://127.0.0.1:8765\n\n### Fetch the hello document\nGET {{base}}/hello.json\nAccept: application/json\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&http).unwrap();
    app.editor.cursor_row = 3;
    let (_, resolved, _) = app.http_request_under_caret().expect("resolves");
    assert_eq!(resolved.url, "http://127.0.0.1:8765/hello.json");

    app.editor.cursor_row = 0;
    app.send_http_request_under_caret();
    assert_eq!(app.status, "No request under the caret");
    assert!(app.http_run.is_none());

    let missing = tmp.path().join("missing.http");
    std::fs::write(
        &missing,
        "@base = http://127.0.0.1:8765\nGET {{base}}/{{path}}\n",
    )
    .unwrap();
    app.editor.open_pinned(&missing).unwrap();
    app.editor.cursor_row = 1;
    app.send_http_request_under_caret();
    assert!(
        app.status.contains("no value for {{path}}"),
        "{}",
        app.status
    );
    assert!(!app.status.contains("{{base}}"), "{}", app.status);
    assert!(app.status.contains("@name"), "{}", app.status);
    assert!(app.http_run.is_none());
}

/// #924: HTTP environment switching handles REST Client `$shared` + named
/// environments, rejects switching when only flat values exist, and discovers
/// JetBrains `http-client.env.json` environments too.
#[test]
fn http_environment_picker_handles_named_flat_and_jetbrains_env_files() {
    use crate::widgets::command_palette::Command;

    // REST Client $shared + named environments.
    let tmp = tempfile::tempdir().unwrap();
    let http = tmp.path().join("api.http");
    std::fs::write(&http, "GET {{host}}/items?v={{version}}\n").unwrap();
    std::fs::write(
        tmp.path().join(crate::http_file::ENV_FILE),
        r#"{"$shared": {"version": "1"}, "dev": {"host": "http://dev.test"}, "prod": {"host": "http://prod.test"}}"#,
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&http).unwrap();
    app.send_http_request_under_caret();
    assert!(
        app.status.contains("no value for {{host}};")
            && app.status.contains("(dev, prod)")
            && app.status.contains("HTTP: Switch Environment"),
        "{}",
        app.status
    );
    assert!(app.http_run.is_none());

    app.run_command(Command::SwitchHttpEnvironment);
    let picker = app.list_picker.as_ref().expect("the environment picker");
    let labels: Vec<&str> = picker.rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(
        labels,
        ["No Environment ($shared only)  (current)", "dev", "prod"]
    );
    app.list_picker.as_mut().unwrap().selected = 2;
    app.confirm_list_picker();
    assert_eq!(app.status, "HTTP: environment prod");
    let (_, resolved, _) = app.http_request_under_caret().expect("resolves");
    assert_eq!(resolved.url, "http://prod.test/items?v=1");

    app.run_command(Command::SwitchHttpEnvironment);
    assert_eq!(
        app.list_picker
            .as_ref()
            .unwrap()
            .selected_row()
            .unwrap()
            .label,
        "prod  (current)"
    );
    app.list_picker.as_mut().unwrap().selected = 0;
    app.confirm_list_picker();
    assert!(app.http_request_under_caret().is_none());
    assert!(app.status.contains("pick an environment"), "{}", app.status);

    // Flat-only env file refuses picker while resolving flat keys; JetBrains
    // http-client.env.json supplies named environments.
    let tmp2 = tempfile::tempdir().unwrap();
    let http2 = tmp2.path().join("api.http");
    std::fs::write(&http2, "GET {{host}}/a\n").unwrap();
    std::fs::write(
        tmp2.path().join(crate::http_file::ENV_FILE),
        r#"{"host": "http://flat.test"}"#,
    )
    .unwrap();
    let mut app = App::new(tmp2.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&http2).unwrap();
    app.run_command(Command::SwitchHttpEnvironment);
    assert!(app.list_picker.is_none());
    assert!(
        app.status.starts_with("No named environments"),
        "{}",
        app.status
    );
    let (_, resolved, _) = app.http_request_under_caret().expect("flat still works");
    assert_eq!(resolved.url, "http://flat.test/a");

    std::fs::write(
        tmp2.path().join("http-client.env.json"),
        r#"{"local": {"host": "http://local.test"}}"#,
    )
    .unwrap();
    app.run_command(Command::SwitchHttpEnvironment);
    let picker = app.list_picker.as_ref().expect("JetBrains' file is read");
    assert_eq!(picker.rows[1].id, "local");
    app.list_picker.as_mut().unwrap().selected = 1;
    app.confirm_list_picker();
    let (_, resolved, _) = app.http_request_under_caret().expect("resolves");
    assert_eq!(resolved.url, "http://local.test/a");
}

/// #1086: an in-flight `.http` request shows a clickable status-bar chip and
/// can be cancelled via HTTP: Cancel Request, `Esc`, or clicking the chip,
/// without opening a late response tab; and a per-request `# @timeout 1`
/// reports a timeout rather than "Network Error".
#[test]
fn an_in_flight_http_request_can_be_cancelled_and_timeouts_say_so() {
    use crate::widgets::command_palette::Command;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let start = |app: &mut App| {
        app.send_http_request_under_caret();
        assert!(app.http_run.is_some());
        let mut peer = None;
        crate::test_budget::await_spawned(Duration::from_secs(2), "HTTP worker connected", || {
            peer = listener.accept().ok();
            peer.is_some()
        });
        let (stream, _) = peer.unwrap();
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        loop {
            let mut header = String::new();
            assert_ne!(reader.read_line(&mut header).unwrap(), 0);
            if header == "\r\n" {
                break;
            }
        }
        reader.into_inner()
    };
    let disconnected = |mut peer: std::net::TcpStream| {
        let result = peer.read(&mut [0]);
        assert!(
            matches!(result, Ok(0))
                || result.is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionReset),
            "cancellation must interrupt socket I/O even with no timeout"
        );
    };

    let http = tmp.path().join("slow.http");
    std::fs::write(
        &http,
        format!("### Slow\n# @timeout 0\nGET http://127.0.0.1:{port}/slow\n### Short\n# @timeout 1\nGET http://127.0.0.1:{port}/short\n"),
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&http).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 2;

    // Idle cancel says nothing is in flight.
    app.run_command(Command::CancelHttpRequest);
    assert_eq!(app.status, "No HTTP request is in flight");

    // 1. Cancel via palette command.
    let peer = start(&mut app);
    app.run_command(Command::CancelHttpRequest);
    assert!(app.http_run.is_none());
    assert!(app.status.contains("cancelled"), "{}", app.status);
    disconnected(peer);
    assert!(!app.drain_http_responses());

    // 2. Cancel via Esc in the editor.
    let mut peer = start(&mut app);
    peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\npart")
        .unwrap();
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.http_run.is_none(),
        "Esc must cancel the in-flight request"
    );
    assert!(app.status.contains("cancelled"), "{}", app.status);
    disconnected(peer);
    assert!(!app.drain_http_responses());

    // 3. Cancel by clicking the status-bar chip.
    let peer = start(&mut app);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let chip = app.status_hits.http;
    assert!(chip.width > 0, "the Sending chip must be clickable");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: chip.x + 1,
        row: chip.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(app.http_run.is_none(), "clicking the chip must cancel");
    assert!(app.status.contains("cancelled"), "{}", app.status);
    disconnected(peer);
    assert!(!app.drain_http_responses());
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.status_hits.http, ratatui::layout::Rect::default());

    // 4. Letting `# @timeout 1` expire reports "timed out after 1 s".
    app.editor.cursor_row = 5;
    app.http_request_timeout_secs = Some(0);
    let mut peer = start(&mut app);
    peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\npart")
        .unwrap();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "1 s HTTP timeout",
        || {
            app.drain_http_responses();
            app.http_run.is_none()
        },
    );
    assert!(
        app.status.contains("timed out after 1 s"),
        "expected explicit timeout error, got: {}",
        app.status
    );
    disconnected(peer);
    assert_eq!(app.editor.path.as_ref(), Some(&http));
}

/// #465: a viewer runs the declared program on the file in a pane of its own,
/// with `{file}` replaced by the file's path, and the pane takes focus. The
/// program here is `sh`, so nothing has to be installed for the test.
#[test]
fn opening_a_file_in_a_viewer_runs_the_tool_on_it_in_a_new_terminal_pane() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data.csv");
    std::fs::write(&data, "a,b\n1,2\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.consented_extensions.insert("csvlens".into());
    let before = app.terminals.len();
    let viewer = crate::mcp::registry::ContributedViewer {
        ext_id: "csvlens".into(),
        id: "csvlens".into(),
        label: "Open in csvlens".into(),
        command: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            "echo VIEWING \"$1\"; sleep 30".into(),
            "sh".into(),
            "{file}".into(),
        ],
        extensions: vec!["csv".into()],
        provision: None,
        program: None,
        manifest_sha256: String::new(),
    };
    app.open_in_viewer(&viewer, &data);
    assert_eq!(app.terminals.len(), before + 1);
    assert!(app.show_terminal);
    assert!(matches!(app.focus, Pane::Terminal));
    let want = format!("VIEWING {}", data.display());
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the viewer to print the file it was handed",
        || app.terminal().visible_text().contains(&want),
    );
}

/// A file name that is not valid UTF-8 must not be handed to the viewer
/// mangled (#485 review): the tool would open a different path and fail.
/// Until the pane spawn can carry OS-native arguments, such a file is
/// refused with a status line rather than opened wrong.
#[cfg(unix)]
#[test]
fn a_viewer_refuses_a_path_it_cannot_pass_faithfully() {
    use std::os::unix::ffi::OsStrExt;
    let tmp = tempfile::tempdir().unwrap();
    let odd = tmp
        .path()
        .join(std::ffi::OsStr::from_bytes(b"d\xffata.csv"));
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let viewer = crate::mcp::registry::ContributedViewer {
        ext_id: "csvlens".into(),
        id: "csvlens".into(),
        label: "Open in csvlens".into(),
        command: "/bin/sh".into(),
        args: vec!["-c".into(), "sleep 30".into(), "sh".into(), "{file}".into()],
        extensions: vec!["csv".into()],
        provision: None,
        program: None,
        manifest_sha256: String::new(),
    };
    let before = app.terminals.len();
    app.open_in_viewer(&viewer, &odd);
    assert_eq!(app.terminals.len(), before);
    assert!(app.status.contains("not valid UTF-8"), "{:?}", app.status);
}

/// #485: a viewer asks for consent naming its extension and exact command
/// before its first run; allowing records consent (in memory and on disk) and
/// resumes the open, while an unwritable prefs file reports the save failure
/// without losing the session grant.
#[test]
fn allowing_a_viewer_records_consent_and_resumes_the_open() {
    const EXT: &str = r#"
id = "tviewer"
name = "tviewer"
api_version = 1
[[viewers]]
id = "sh"
label = "Open in sh"
command = "/bin/sh"
args = ["-c", "sleep 30", "sh", "{file}"]
extensions = ["csv"]
"#;
    let (_scratch, croft) = scratch_config(&[("tviewer", EXT)]);
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data.csv");
    std::fs::write(&data, "a,b\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.config_dir = croft.clone();
    app.consented_extensions = consent_on_disk(&croft);
    let viewer =
        crate::mcp::registry::viewer_by_id_in_dir(&croft, &app.disabled_extensions, "tviewer/sh")
            .expect("the scratch viewer");
    let before = app.terminals.len();
    app.open_in_viewer(&viewer, &data);
    assert_eq!(app.terminals.len(), before, "nothing spawns before consent");
    let prompt = app.input_prompt.as_ref().expect("consent prompt is open");
    assert!(
        prompt.title.contains("tviewer") && prompt.title.contains("/bin/sh"),
        "prompt names extension and command: {:?}",
        prompt.title
    );

    app.submit_input_prompt();
    assert_eq!(app.terminals.len(), before + 1, "allowing resumes the open");
    assert!(app.consented_extensions.contains("tviewer"));
    assert!(consent_on_disk(&croft).contains("tviewer"));
    assert!(
        !app.status.contains("could not be saved"),
        "{:?}",
        app.status
    );

    // Unwritable prefs file still grants session consent and reports the save error.
    app.consented_extensions.remove("tviewer");
    let _ = std::fs::remove_file(croft.join("config.json"));
    std::fs::create_dir_all(croft.join("config.json")).unwrap();
    app.open_in_viewer(&viewer, &data);
    app.submit_input_prompt();
    assert!(
        app.status.contains("could not be saved"),
        "{:?}",
        app.status
    );
    assert!(app.consented_extensions.contains("tviewer"));
}

/// #465: Explorer and palette rows resolve viewers through the app's config
/// dir, vanished viewers report from both menu and consent prompts without
/// spawning or recording consent, and the palette route guards on active file.
#[test]
fn viewer_menu_palette_resolution_guards_and_vanished_reporting() {
    use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
    const EXT: &str = r#"
id = "tviewer"
name = "tviewer"
api_version = 1
[[viewers]]
id = "sh"
label = "Open in sh"
command = "/bin/sh"
args = ["-c", "sleep 30", "sh", "{file}"]
extensions = ["csv"]
"#;
    let (_scratch, croft) = scratch_config(&[("tviewer", EXT)]);
    let tmp = tempfile::tempdir().unwrap();
    let csv = tmp.path().join("data.csv");
    let notes = tmp.path().join("notes.md");
    std::fs::write(&csv, "a,b\n").unwrap();
    std::fs::write(&notes, "# hi\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.config_dir = croft.clone();
    app.consented_extensions = consent_on_disk(&croft);
    app.consented_extensions.insert("tviewer".into());
    app.consented_extensions.insert("csvlens".into());

    // Explorer context menu & palette share the app's config_dir.
    let n = file_node(&csv);
    let items = app.tree_context_menu_items(Some(&n), std::slice::from_ref(&csv), tmp.path());
    let row = items
        .iter()
        .find_map(|(label, a)| match a {
            MenuAction::OpenInViewer(id, p) if p == &csv => Some((label.clone(), id.clone())),
            _ => None,
        })
        .expect("viewer gets an Explorer row");
    assert_eq!(row, ("Open in sh".to_string(), "tviewer/sh".to_string()));
    let before = app.terminals.len();
    app.dispatch_menu_action(
        MenuAction::OpenInViewer(row.1, csv.clone()),
        tmp.path().to_path_buf(),
    );
    assert_eq!(app.terminals.len(), before + 1);
    let palette_ids: Vec<String> =
        crate::mcp::registry::contributed_viewer_commands_in_dir(&croft, &app.disabled_extensions)
            .into_iter()
            .map(|c| c.id)
            .collect();
    assert!(
        palette_ids.iter().any(|id| id == "viewer:tviewer/sh"),
        "{palette_ids:?}"
    );

    // Vanished viewer reported from menu click and consent prompt.
    let before = app.terminals.len();
    let vanished = format!("vanished-ext-{}/csvlens", std::process::id());
    app.status.clear();
    app.dispatch_menu_action(
        MenuAction::OpenInViewer(vanished.clone(), csv.clone()),
        tmp.path().to_path_buf(),
    );
    assert_eq!(app.terminals.len(), before);
    assert!(app.status.contains("no longer"), "{:?}", app.status);
    app.status.clear();
    app.open_input_prompt(
        InputPrompt::new(
            InputPurpose::ViewerConsent {
                key: vanished.clone(),
                path: csv.clone(),
            },
            "Allow",
            "",
        )
        .with_value("allow"),
    );
    app.submit_input_prompt();
    assert!(app.input_prompt.is_none());
    assert_eq!(app.terminals.len(), before);
    assert!(app.status.contains("no longer"), "{:?}", app.status);
    assert!(
        !app.consented_extensions
            .iter()
            .any(|e| vanished.starts_with(e.as_str()))
    );

    // Palette prefix & active-file extension guards.
    app.run_extension_command("viewer:nope");
    assert_eq!(app.status, "Viewer 'nope' is unavailable");
    let viewer = crate::mcp::registry::ContributedViewer {
        ext_id: "csvlens".into(),
        id: "csvlens".into(),
        label: "Open in csvlens".into(),
        command: "/bin/sh".into(),
        args: vec!["-c".into(), "sleep 30".into()],
        extensions: vec!["csv".into(), "tsv".into()],
        provision: None,
        program: None,
        manifest_sha256: String::new(),
    };
    let before = app.terminals.len();
    app.editor.path = None;
    app.open_active_file_in_viewer(&viewer);
    assert_eq!(app.status, "Open in csvlens: open a file first");
    app.editor.open(&notes).unwrap();
    app.open_active_file_in_viewer(&viewer);
    assert_eq!(
        app.status,
        "Open in csvlens: the active file is not one of .csv / .tsv"
    );
    assert_eq!(app.terminals.len(), before);
    app.editor.open(&csv).unwrap();
    app.open_active_file_in_viewer(&viewer);
    assert_eq!(app.terminals.len(), before + 1);
}

/// #2076: with a profile active, an extension is on or off as the
/// Extensions panel shows it, which is the app's own set, saved to the
/// profile's settings. The Explorer's viewer row, opening a viewer, the
/// palette's rows and running a command all follow that set. They read the
/// Default profile's config.json instead, so a viewer turned off in a
/// profile was still offered, and a command the palette listed would not run.
#[test]
fn an_extension_is_on_or_off_as_the_app_s_own_set_says_everywhere() {
    const VIEWER: &str = r#"
id = "tviewer"
name = "tviewer"
api_version = 1
[[viewers]]
id = "sh"
label = "Open in sh"
command = "/bin/sh"
args = ["-c", "sleep 30", "sh", "{file}"]
extensions = ["csv"]
"#;
    const COMMAND: &str = r#"
id = "tcmd"
name = "tcmd"
api_version = 1
[[mcp_servers]]
id = "srv"
command = "/bin/true"
[[commands]]
id = "tcmd.now"
title = "TCmd: Now"
server = "srv"
tool = "now"
"#;
    let (_scratch, croft) = scratch_config(&[("tviewer", VIEWER), ("tcmd", COMMAND)]);
    std::fs::write(
        croft.join("config.json"),
        r#"{"disabled_extensions": ["tcmd"]}"#,
    )
    .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let csv = tmp.path().join("data.csv");
    std::fs::write(&csv, "a,b\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.config_dir = croft.clone();
    app.disabled_extensions = std::collections::BTreeSet::from([String::from("tviewer")]);

    let n = file_node(&csv);
    let items = app.tree_context_menu_items(Some(&n), std::slice::from_ref(&csv), tmp.path());
    assert!(
        !items
            .iter()
            .any(|(_, a)| matches!(a, MenuAction::OpenInViewer(..))),
        "the turned-off viewer gets no Explorer row: {items:?}"
    );

    app.open_command_palette();
    let listed: Vec<String> = app
        .command_palette
        .as_ref()
        .expect("the palette opens")
        .extensions
        .iter()
        .map(|c| c.id.clone())
        .collect();
    app.command_palette = None;
    assert!(listed.iter().any(|id| id == "tcmd.now"), "{listed:?}");
    assert!(
        !listed.iter().any(|id| id.contains("tviewer")),
        "{listed:?}"
    );

    let before = app.terminals.len();
    app.dispatch_menu_action(
        MenuAction::OpenInViewer(String::from("tviewer/sh"), csv.clone()),
        tmp.path().to_path_buf(),
    );
    assert_eq!(app.terminals.len(), before);

    app.status.clear();
    app.run_extension_command("tcmd.now");
    assert!(!app.status.contains("unavailable"), "{}", app.status);
}

/// #1125 (review): after a save, every formula whose cached total was
/// cleared shows its formula in the open grid, the header row's included
/// (a total above its inputs), and the columns widen for it.
#[test]
fn an_xlsx_save_shows_formulas_in_place_of_stale_totals_header_row_included() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("totals.xlsx");
    let mut book = crate::sheet::test_xlsx::new_file();
    let ws = book.sheet_mut(0).unwrap();
    ws.cell_mut((1u32, 1u32)).set_value("Total");
    ws.cell_mut((2u32, 1u32))
        .set_formula("SUM(B2:B3)")
        .set_formula_result_default("5");
    ws.cell_mut((1u32, 2u32)).set_value("a");
    ws.cell_mut((2u32, 2u32)).set_value_number(2);
    ws.cell_mut((1u32, 3u32)).set_value("b");
    ws.cell_mut((2u32, 3u32)).set_value_number(3);
    ws.cell_mut((1u32, 4u32)).set_value("double");
    ws.cell_mut((2u32, 4u32))
        .set_formula("B2*2")
        .set_formula_result_default("4");
    crate::sheet::test_xlsx::write(&book, &p).unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&p).unwrap();
    {
        let s = &app.editor.sheet.as_ref().unwrap().sheets[0];
        assert_eq!(s.headers, ["Total", "5"]);
        assert_eq!(s.cell(2, 1), "4");
    }
    // a's amount (0,1) becomes 7.
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    app.handle_sheet_key(key(KeyCode::Char('7'), KeyModifiers::NONE));
    app.handle_sheet_key(key(KeyCode::Enter, KeyModifiers::NONE));
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.editor.dirty, "saved: {}", app.status);

    let s = &app.editor.sheet.as_ref().unwrap().sheets[0];
    assert_eq!(
        s.headers,
        ["Total", "=SUM(B2:B3)"],
        "the header row's total"
    );
    assert_eq!(s.cell(0, 1), "7");
    assert_eq!(s.cell(2, 1), "=B2*2");
    assert!(s.col_widths[1] as usize >= "=SUM(B2:B3)".len());
}
